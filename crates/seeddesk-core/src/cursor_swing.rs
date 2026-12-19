//! A swinging pointer: the physics that swings it, and the drawing it swings.
//!
//! The pointer's drawing hangs from its hotspot as a chain of rigid pieces
//! ([`CursorSwing`]). [`SwingMotion`] simulates that chain as point weights on
//! rods: each piece's weight sits where it declares, at its far end unless it
//! says otherwise, the first rod is fixed to the hotspot, which the hand
//! carries, and every further rod hangs from the point of the piece before it
//! where its joint was declared, turning with that piece. Gravity, the air
//! and a spring towards each piece's declared slant act on the weights, and
//! friction in the joints rubs out how fast neighbouring pieces turn against
//! each other. Rods are kept their length by position-based constraints, so
//! a whirl of the mouse winds the chain into full turns, and a chain of two
//! or more pieces tumbles the way a double pendulum does, without any of
//! that being written down as a special case.
//!
//! [`swung_spans`] then draws the declared spans as those pieces stand: every
//! piece turned about its joint, the joints carried by the pieces before them,
//! sampled back into device-pixel spans the broker composes exactly as it
//! composes any cursor.
//!
//! Time advances in fixed steps, so the same pointer path at the same moments
//! always swings the same way, whatever rate the frames that ask come at. A
//! swing may run its own time slower or faster than the clock; the hand that
//! carries the pointer keeps real time. A slower swing takes shorter steps of
//! its own time rather than fewer, so it still moves at every refresh. A swing may likewise be larger or
//! smaller in its physics than it is drawn: its rods are that much longer,
//! while the hotspot keeps its real path and the drawing its size.

use crate::desktop_protocol::{
    device_pixel_scene_units, scene_device_pixel, CursorSpan, CursorSwing,
    MAX_CURSOR_SWING_LENGTH_SCALE_PERMILLE, MAX_CURSOR_SWING_TIME_SCALE_PERMILLE,
    MIN_CURSOR_SWING_LENGTH_SCALE_PERMILLE, MIN_CURSOR_SWING_TIME_SCALE_PERMILLE,
    SCENE_UNITS_PER_PIXEL,
};
use crate::model::{Point, Rect};
use std::f64::consts::{PI, TAU};
use std::time::{Duration, Instant};

/// Max real time per simulation step; slower swings take shorter steps so they keep stepping at
/// 1000 Hz along the hand's path instead of jumping between rare steps.
const STEP: f64 = 0.001;
/// The most time one frame catches up on. A pointer that has been still and
/// unswung for a while has nothing to catch up on, and a broker that stalled
/// should not have to simulate the whole stall before it can draw.
const MOST_CATCH_UP: Duration = Duration::from_millis(50);
const CONSTRAINT_PASSES: usize = 12;
/// A pointer that moved further than this between two frames was put there —
/// warped by a program, or carried to another display — rather than flung, and
/// takes its chain with it unswung.
const TELEPORT_PIXELS: f64 = 600.0;
/// Slower than this, in logical pixels per second, a weight stands still.
const REST_SPEED: f64 = 2.0;
/// How long, in seconds, every weight must have stood still before the chain
/// is at rest: a swing passes through standing still at each end of its arc.
const REST_SECONDS: f64 = 0.25;
/// A spring-held chain bent less than this, in radians, at every joint once
/// it has come to rest stands exactly as it was declared.
const SETTLE_RADIANS: f64 = 0.03;
/// The least the air holds back a chain drawn into its lean, per second: a
/// swing of the hanging pointer dies down within a second or two.
const LEANING_DRAG: f64 = 8.0;
/// Max angular turn rate per second of swing time (1000 rad/s, faster than any display); caps fast
/// swings so position constraints stay resolvable in one step.
const MOST_TURN_RATE: f64 = 1_000.0;
/// How much of its speed a weight keeps when it bounces off a display's edge.
const RESTITUTION: f64 = 0.6;
/// How finely a piece's turn is drawn: this many steps make a whole turn.
pub const SWING_TURN_STEPS: i32 = 4096;

#[derive(Clone, Debug, Default)]
pub struct SwingMotion {
    /// Each piece's resting reach from its joint to its weight, in logical
    /// pixels of the physics: the shape the chain was declared in, as large
    /// as the swing's length scale makes it.
    rest: Vec<[f64; 2]>,
    /// How many times larger the chain is in the physics than drawn.
    size: f64,
    /// Complex factor mapping each piece's joint-to-weight reach to the next piece's joint ([1, 0]
    /// = at the weight; last piece unused).
    carry: Vec<[f64; 2]>,
    /// Each weight where it stands, in logical desktop pixels of the
    /// physics: the hotspot is where the pointer really is, and every reach
    /// from it is the swing's length scale times what is drawn.
    points: Vec<[f64; 2]>,
    /// Each weight where it stood one step ago, which is its velocity.
    previous: Vec<[f64; 2]>,
    /// The hotspot where the chain last stood.
    pivot: [f64; 2],
    clock: Option<Instant>,
    /// Time left over below one step.
    residual: f64,
    /// How long, in seconds of the swing's own time, the steps are that
    /// `previous` was taken over: [`STEP`], or shorter for a slow swing.
    /// Nothing before the first step.
    step_length: f64,
    /// Turn waiting to be given to the chain, in radians per second.
    spin: f64,
    /// How long every weight has stood still, in seconds.
    still: f64,
    /// Whether the hotspot moved in the last time the chain was advanced.
    carried: bool,
    /// How far the first piece is drawn round from its declared slant, in
    /// radians clockwise, and how firmly: as a pendulum hangs under gravity
    /// of this many logical pixels per second squared.
    lean: f64,
    lean_pull: f64,
}

impl SwingMotion {
    /// Whether the chain still swings, or has a turn waiting: a display
    /// showing it owes the next frame.
    #[must_use]
    pub fn moving(&self) -> bool {
        !self.points.is_empty() && (self.carried || self.still < REST_SECONDS || self.spin != 0.0)
    }

    pub fn clear(&mut self) {
        *self = Self::default();
    }

    /// Pulls piece 0 `radians` clockwise from its declared slant with gravity-equivalent pull
    /// `pull` (logical px/s²) for a sleeping pointer, keeping lower pieces' shape; 0 leaves it to
    /// its declared spring.
    pub fn lean(&mut self, radians: f64, pull: f64) {
        let finite = |value: f64| if value.is_finite() { value } else { 0.0 };
        self.lean = finite(radians);
        self.lean_pull = finite(pull).max(0.0);
    }

    /// Gives the chain a turn of `radians_per_second`, positive clockwise on
    /// the screen, at its next step.
    pub fn spin(&mut self, radians_per_second: f64) {
        if !self.points.is_empty() && radians_per_second.is_finite() {
            self.spin += radians_per_second;
        }
    }

    /// Each piece's turn from its declared slant, in [`SWING_TURN_STEPS`] of a
    /// whole turn, measured on the screen rather than against the piece
    /// before it.
    #[must_use]
    pub fn turns(&self) -> Vec<i32> {
        let joints = self.joints(&self.points, self.pivot);
        (0..self.points.len())
            .map(|index| {
                let reach = sub(self.points[index], joints[index]);
                let turn = wrap(heading(reach) - heading(self.rest[index]));
                (turn / TAU * f64::from(SWING_TURN_STEPS)).round() as i32 % SWING_TURN_STEPS
            })
            .collect()
    }

    fn joints(&self, points: &[[f64; 2]], pivot: [f64; 2]) -> Vec<[f64; 2]> {
        let mut joint = pivot;
        points
            .iter()
            .zip(&self.carry)
            .map(|(point, carry)| {
                let this = joint;
                joint = add(joint, mul(*carry, sub(*point, joint)));
                this
            })
            .collect()
    }

    #[cfg(test)]
    fn joint(&self, index: usize) -> [f64; 2] {
        (0..index).fold(self.pivot, |joint, before| {
            add(
                joint,
                mul(self.carry[before], sub(self.points[before], joint)),
            )
        })
    }

    /// Brings the chain to the moment `at`, with the hotspot carried in a
    /// straight line from where it last stood to `pivot` meanwhile, and
    /// bouncing off the edges of `displays` when the swing asks for that.
    pub fn advance(&mut self, swing: &CursorSwing, pivot: Point, at: Instant, displays: &[Rect]) {
        let pivot = [pivot.x, pivot.y];
        self.adopt(swing, pivot);
        let Some(clock) = self.clock else {
            self.clock = Some(at);
            return;
        };
        let Some(elapsed) = at.checked_duration_since(clock) else {
            return;
        };
        self.clock = Some(at);
        let from = self.pivot;
        if distance(from, pivot) > TELEPORT_PIXELS {
            let shift = [pivot[0] - from[0], pivot[1] - from[1]];
            for point in self.points.iter_mut().chain(self.previous.iter_mut()) {
                point[0] += shift[0];
                point[1] += shift[1];
            }
            self.pivot = pivot;
            return;
        }
        // The swing's own time runs at its declared pace, the hand's in real
        // time: the hotspot is carried along the same path either way.
        let pace = f64::from(swing.physics.time_scale_permille.clamp(
            MIN_CURSOR_SWING_TIME_SCALE_PERMILLE,
            MAX_CURSOR_SWING_TIME_SCALE_PERMILLE,
        )) / 1000.0;
        let step = STEP * pace.min(1.0);
        self.restep(step);
        let total = self.residual + elapsed.min(MOST_CATCH_UP).as_secs_f64() * pace;
        let steps = (total / step).floor() as usize;
        self.residual = total - steps as f64 * step;
        if steps == 0 {
            return;
        }
        if self.spin != 0.0 {
            let mass = f64::from(swing.physics.mass_permille) / 1000.0;
            let spin = (self.spin / mass).clamp(-MOST_TURN_RATE, MOST_TURN_RATE);
            self.spin = 0.0;
            for (point, previous) in self.points.iter().zip(self.previous.iter_mut()) {
                let reach = [point[0] - from[0], point[1] - from[1]];
                previous[0] += step * spin * reach[1];
                previous[1] -= step * spin * reach[0];
            }
        }
        for taken in 1..=steps {
            let share = taken as f64 / steps as f64;
            let was = self.pivot;
            self.pivot = [
                from[0] + (pivot[0] - from[0]) * share,
                from[1] + (pivot[1] - from[1]) * share,
            ];
            if self.step(swing, displays, was, step) > REST_SPEED {
                self.still = 0.0;
            } else {
                self.still += step;
            }
        }
        self.carried = distance(from, pivot) > 0.0;
        // A spring with nothing else pulling comes to rest at the declared
        // drawing, and a pointer at rest draws exactly that drawing rather
        // than one turned by the last fraction of a degree.
        if !self.moving()
            && self.lean == 0.0
            && swing.physics.gravity == 0
            && (0..swing.links.len()).all(|index| link_stiffness(swing, index) > 0)
            && self.bends().all(|bend| bend.abs() < SETTLE_RADIANS)
        {
            self.straighten();
        }
    }

    /// Each piece's turn against the piece it hangs from, in radians.
    fn bends(&self) -> impl Iterator<Item = f64> + '_ {
        let turns = self
            .joints(&self.points, self.pivot)
            .into_iter()
            .enumerate()
            .map(|(index, joint)| {
                heading(sub(self.points[index], joint)) - heading(self.rest[index])
            })
            .collect::<Vec<_>>();
        let mut parent = 0.0;
        turns.into_iter().map(move |turn| {
            let bend = wrap(turn - parent);
            parent = turn;
            bend
        })
    }

    fn straighten(&mut self) {
        let mut joint = self.pivot;
        for (index, reach) in self.rest.iter().enumerate() {
            let point = add(joint, *reach);
            self.points[index] = point;
            self.previous[index] = point;
            joint = add(joint, mul(self.carry[index], *reach));
        }
    }

    /// Takes on the shape `swing` declares, keeping each piece's turn and
    /// speed when only the drawing changed and starting at rest otherwise.
    fn adopt(&mut self, swing: &CursorSwing, pivot: [f64; 2]) {
        let (rest, carry) = shape(swing);
        if rest == self.rest && carry == self.carry {
            return;
        }
        self.size = length_scale(swing);
        let kept = (self.rest.len() == rest.len()).then(|| {
            let joints = self.joints(&self.points, self.pivot);
            let joints_before = self.joints(&self.previous, self.pivot);
            (0..self.points.len())
                .map(|index| {
                    let declared = heading(self.rest[index]);
                    let now = wrap(heading(sub(self.points[index], joints[index])) - declared);
                    let then =
                        wrap(heading(sub(self.previous[index], joints_before[index])) - declared);
                    (now, then)
                })
                .collect::<Vec<_>>()
        });
        if self.points.is_empty() {
            // A chain that was not swinging starts hanging still.
            self.pivot = pivot;
            self.still = REST_SECONDS;
        }
        self.rest = rest;
        self.carry = carry;
        self.points.clear();
        self.previous.clear();
        let mut joint = self.pivot;
        let mut joint_before = self.pivot;
        for (index, reach) in self.rest.iter().enumerate() {
            let (now, then) = kept.as_ref().map_or((0.0, 0.0), |kept| kept[index]);
            let point = add(joint, turned(*reach, now));
            let previous = add(joint_before, turned(*reach, then));
            self.points.push(point);
            self.previous.push(previous);
            joint = add(joint, mul(self.carry[index], sub(point, joint)));
            joint_before = add(
                joint_before,
                mul(self.carry[index], sub(previous, joint_before)),
            );
        }
    }

    /// Takes steps of `step` seconds of the swing's own time from now on.
    /// Each weight's motion over one step is its velocity, so a change of
    /// step length rescales it: the chain swings on as fast as it did.
    fn restep(&mut self, step: f64) {
        if self.step_length > 0.0 && self.step_length != step {
            let rescale = step / self.step_length;
            for (point, previous) in self.points.iter().zip(self.previous.iter_mut()) {
                *previous = sub(*point, scale(sub(*point, *previous), rescale));
            }
        }
        self.step_length = step;
    }

    /// One step of `step` seconds, with the hotspot carried from `was` to
    /// where it stands now, answering how fast the fastest weight moves after
    /// it as drawn, in logical pixels per second.
    fn step(&mut self, swing: &CursorSwing, displays: &[Rect], was: [f64; 2], step: f64) -> f64 {
        let physics = swing.physics;
        let count = self.points.len();
        let masses = (0..count)
            .map(|index| link_mass(swing, index))
            .collect::<Vec<_>>();
        let air = f64::from(physics.drag_permille) / 1000.0;
        // Gravity pulls a weight at most one piece's length in one step: any
        // stronger, the chain hangs straight down all the same.
        let shortest = self
            .rest
            .iter()
            .map(|reach| reach[0].hypot(reach[1]))
            .fold(f64::MAX, f64::min);
        let gravity = f64::from(physics.gravity).min(shortest / (step * step));
        let before = self.points.clone();
        let joints = self.joints(&before, self.pivot);
        let mut velocities = (0..count)
            .map(|index| {
                let mut drag = air / masses[index];
                if self.lean_pull > 0.0 {
                    // A chain drawn into its lean is dozing off: whatever it
                    // was swinging dies away rather than rocking it on and on.
                    drag = drag.max(LEANING_DRAG);
                }
                let keep = (1.0 - drag * step).max(0.0);
                scale(sub(before[index], self.previous[index]), keep)
            })
            .collect::<Vec<_>>();
        let friction = f64::from(physics.joint_friction_permille) / 1000.0;
        if friction > 0.0 {
            self.rub(
                &mut velocities,
                &before,
                &joints,
                &masses,
                sub(self.pivot, was),
                (1.0 - friction * step).max(0.0),
            );
        }
        let mut parent_turn = 0.0;
        for index in 0..count {
            let reach = sub(before[index], joints[index]);
            let turn = heading(reach) - heading(self.rest[index]);
            let stiffness = f64::from(link_stiffness(swing, index)) / masses[index];
            // Springs hold child pieces at their declared slant relative to their parent; piece 0
            // is pulled toward `self.lean` with at least `lean_pull / rest` pendulum stiffness.
            let (bent, stiffness) = if index == 0 {
                let rest = self.rest[0][0].hypot(self.rest[0][1]).max(1.0);
                (wrap(turn - self.lean), stiffness.max(self.lean_pull / rest))
            } else {
                (wrap(turn - parent_turn), stiffness)
            };
            parent_turn = turn;
            let point = before[index];
            let velocity = velocities[index];
            self.previous[index] = point;
            let moved = [
                point[0] + velocity[0],
                point[1] + velocity[1] + gravity * step * step,
            ];
            // Implicit step `pull / (1 + pull)` caps correction at the full bend, holding
            // arbitrarily stiff springs rigid instead of overshooting.
            let pull = stiffness * step * step;
            let closed = if pull.is_finite() {
                pull / (1.0 + pull)
            } else {
                1.0
            };
            let push = scale(across(reach), -closed * bent);
            self.points[index] = add(moved, push);
        }
        let lengths = self
            .rest
            .iter()
            .map(|reach| reach[0].hypot(reach[1]))
            .collect::<Vec<_>>();
        for _ in 0..CONSTRAINT_PASSES {
            // Where the piece before the current one hangs from, kept up to
            // date as the sweep moves its weight, so every joint is found
            // from the one before it rather than from the hotspot again.
            let mut joint_before = self.pivot;
            for index in 0..count {
                let joint = if index == 0 {
                    self.pivot
                } else {
                    add(
                        joint_before,
                        mul(
                            self.carry[index - 1],
                            sub(self.points[index - 1], joint_before),
                        ),
                    )
                };
                let reach = sub(self.points[index], joint);
                let length = reach[0].hypot(reach[1]);
                if length > f64::EPSILON {
                    self.pull(index, reach, length - lengths[index], &masses);
                }
                if index > 0 {
                    joint_before = add(
                        joint_before,
                        mul(
                            self.carry[index - 1],
                            sub(self.points[index - 1], joint_before),
                        ),
                    );
                }
            }
        }
        // Final outward sweep from the hotspot enforces exact piece lengths regardless of mass
        // ratios (a no-op when the constraint passes already converged).
        let mut joint = self.pivot;
        for index in 0..count {
            let reach = sub(self.points[index], joint);
            let length = reach[0].hypot(reach[1]);
            if length > f64::EPSILON && length.is_finite() {
                self.points[index] = add(joint, scale(reach, lengths[index] / length));
            }
            joint = add(
                joint,
                mul(self.carry[index], sub(self.points[index], joint)),
            );
        }
        self.hold_turning(was, &lengths, step);
        let pivot = self.pivot;
        let size = self.size.max(f64::EPSILON);
        let drawn = |point: [f64; 2]| add(pivot, scale(sub(point, pivot), 1.0 / size));
        if physics.bounce && !displays.is_empty() {
            let inside = |point: [f64; 2]| {
                let point = drawn(point);
                displays.iter().any(|display| {
                    point[0] >= f64::from(display.x)
                        && point[1] >= f64::from(display.y)
                        && point[0] < f64::from(display.x) + f64::from(display.width)
                        && point[1] < f64::from(display.y) + f64::from(display.height)
                })
            };
            for ((point, previous), was) in self
                .points
                .iter_mut()
                .zip(self.previous.iter_mut())
                .zip(&before)
            {
                if inside(*was) && !inside(*point) {
                    let velocity = [point[0] - was[0], point[1] - was[1]];
                    *point = *was;
                    *previous = [
                        was[0] + velocity[0] * RESTITUTION,
                        was[1] + velocity[1] * RESTITUTION,
                    ];
                }
            }
        }
        self.points
            .iter()
            .zip(&self.previous)
            .map(|(point, previous)| distance(*point, *previous) / step / size)
            .fold(0.0, f64::max)
    }

    /// Damps relative angular velocity at joints >= 1 by `keep`, splitting the impulse by
    /// rotational inertia so overall chain swing is conserved; `velocities` are per-step weight
    /// displacements.
    fn rub(
        &self,
        velocities: &mut [[f64; 2]],
        points: &[[f64; 2]],
        joints: &[[f64; 2]],
        masses: &[f64],
        carried: [f64; 2],
        keep: f64,
    ) {
        // How fast the parent's joint moves: as the piece before it carries
        // it, kept up to date as the parent's own motion changes.
        let mut parent_joint_velocity = carried;
        for child in 1..points.len() {
            let parent = child - 1;
            let carried_on = |velocities: &[[f64; 2]], joint_velocity: [f64; 2]| {
                add(
                    joint_velocity,
                    mul(self.carry[parent], sub(velocities[parent], joint_velocity)),
                )
            };
            let joint_velocity = carried_on(velocities, parent_joint_velocity);
            let turning = |index: usize, joint_velocity: [f64; 2]| {
                let reach = sub(points[index], joints[index]);
                let square = dot(reach, reach);
                (square > f64::EPSILON).then(|| {
                    let relative = sub(velocities[index], joint_velocity);
                    (
                        cross(reach, relative) / square,
                        masses[index] * square,
                        reach,
                    )
                })
            };
            if let (
                Some((parent_rate, parent_inertia, parent_reach)),
                Some((rate, inertia, reach)),
            ) = (
                turning(parent, parent_joint_velocity),
                turning(child, joint_velocity),
            ) {
                let shared =
                    (parent_inertia * parent_rate + inertia * rate) / (parent_inertia + inertia);
                let parent_change = (parent_rate - shared) * (keep - 1.0);
                let change = (rate - shared) * (keep - 1.0);
                velocities[parent] = add(
                    velocities[parent],
                    scale(across(parent_reach), parent_change),
                );
                // The child's joint is carried along by its parent's change.
                let lever = sub(joints[child], joints[parent]);
                velocities[child] = add(
                    velocities[child],
                    add(
                        scale(across(reach), change),
                        scale(across(lever), parent_change),
                    ),
                );
            }
            parent_joint_velocity = carried_on(velocities, parent_joint_velocity);
        }
    }

    /// Caps each piece's turn rate to [`MOST_TURN_RATE`] over `step` seconds by adjusting
    /// `self.previous` (its stored velocity) rather than moving `self.points`.
    fn hold_turning(&mut self, was: [f64; 2], lengths: &[f64], step: f64) {
        let joints = self.joints(&self.points, self.pivot);
        let joints_before = self.joints(&self.previous, was);
        for index in 0..self.points.len() {
            let carried = sub(joints[index], joints_before[index]);
            let turning = sub(sub(self.points[index], self.previous[index]), carried);
            let speed = turning[0].hypot(turning[1]);
            let most = MOST_TURN_RATE * step * lengths[index];
            if speed > most && speed.is_finite() {
                let held = scale(turning, most / speed);
                self.previous[index] = sub(sub(self.points[index], carried), held);
            }
        }
    }

    /// Brings piece `index`, reaching `reach` from its joint, back to its
    /// length from `stretch` too long.
    fn pull(&mut self, index: usize, reach: [f64; 2], stretch: f64, masses: &[f64]) {
        let length = reach[0].hypot(reach[1]);
        let normal = scale(reach, 1.0 / length);
        if index == 0 {
            // The hotspot is held by the hand and does not give.
            self.points[0] = sub(self.points[0], scale(normal, stretch));
        } else {
            // The joint is carried by the piece before, so that piece gives
            // by turning; each side gives as much as it is light.
            let carry = self.carry[index - 1];
            let (own, parent) = (1.0 / masses[index], 1.0 / masses[index - 1]);
            let share = stretch / (own + parent * dot(carry, carry));
            self.points[index] = sub(self.points[index], scale(normal, own * share));
            self.points[index - 1] = add(
                self.points[index - 1],
                scale(mul(conjugate(carry), normal), parent * share),
            );
        }
    }
}

fn link_mass(swing: &CursorSwing, index: usize) -> f64 {
    let permille = swing.links[index]
        .mass_permille
        .unwrap_or(swing.physics.mass_permille);
    f64::from(permille.max(1)) / 1000.0
}

fn link_stiffness(swing: &CursorSwing, index: usize) -> u32 {
    swing.links[index]
        .stiffness
        .unwrap_or(swing.physics.stiffness)
}

fn length_scale(swing: &CursorSwing) -> f64 {
    f64::from(swing.physics.length_scale_permille.clamp(
        MIN_CURSOR_SWING_LENGTH_SCALE_PERMILLE,
        MAX_CURSOR_SWING_LENGTH_SCALE_PERMILLE,
    )) / 1000.0
}

fn shape(swing: &CursorSwing) -> (Vec<[f64; 2]>, Vec<[f64; 2]>) {
    let unit = f64::from(SCENE_UNITS_PER_PIXEL) / length_scale(swing);
    let logical = |[x, y]: [i32; 2]| [f64::from(x) / unit, f64::from(y) / unit];
    (0..swing.links.len())
        .map(|index| {
            let [joint, weight] = swing.reach(index).map(logical);
            let rest = sub(weight, joint);
            let carry = swing.links.get(index + 1).map_or([1.0, 0.0], |next| {
                divide(sub(logical(next.joint), joint), rest)
            });
            (rest, carry)
        })
        .unzip()
}

fn heading(reach: [f64; 2]) -> f64 {
    reach[1].atan2(reach[0])
}

fn wrap(angle: f64) -> f64 {
    let wrapped = (angle + PI).rem_euclid(TAU) - PI;
    if wrapped.is_finite() {
        wrapped
    } else {
        0.0
    }
}

fn turned(reach: [f64; 2], angle: f64) -> [f64; 2] {
    let (sin, cos) = angle.sin_cos();
    [
        reach[0] * cos - reach[1] * sin,
        reach[0] * sin + reach[1] * cos,
    ]
}

fn add(a: [f64; 2], b: [f64; 2]) -> [f64; 2] {
    [a[0] + b[0], a[1] + b[1]]
}

fn sub(a: [f64; 2], b: [f64; 2]) -> [f64; 2] {
    [a[0] - b[0], a[1] - b[1]]
}

fn scale(a: [f64; 2], factor: f64) -> [f64; 2] {
    [a[0] * factor, a[1] * factor]
}

fn dot(a: [f64; 2], b: [f64; 2]) -> f64 {
    a[0] * b[0] + a[1] * b[1]
}

fn cross(a: [f64; 2], b: [f64; 2]) -> f64 {
    a[0] * b[1] - a[1] * b[0]
}

fn across(reach: [f64; 2]) -> [f64; 2] {
    [-reach[1], reach[0]]
}

fn mul(a: [f64; 2], b: [f64; 2]) -> [f64; 2] {
    [a[0] * b[0] - a[1] * b[1], a[0] * b[1] + a[1] * b[0]]
}

fn conjugate(a: [f64; 2]) -> [f64; 2] {
    [a[0], -a[1]]
}

/// What `a` is as a turn and stretch of `b`, as a complex number; a `b` with
/// no length carries everything at its start.
fn divide(a: [f64; 2], b: [f64; 2]) -> [f64; 2] {
    let square = dot(b, b);
    if square <= f64::EPSILON {
        return [0.0, 0.0];
    }
    scale(mul(a, conjugate(b)), 1.0 / square)
}

fn distance(a: [f64; 2], b: [f64; 2]) -> f64 {
    (a[0] - b[0]).hypot(a[1] - b[1])
}

/// One piece's spans blended into premultiplied pixels of a display's device
/// grid, measured from the hotspot.
struct PieceImage {
    left: i64,
    top: i64,
    width: usize,
    height: usize,
    pixels: Vec<[f32; 4]>,
}

impl PieceImage {
    fn of(spans: &[CursorSpan], scale_percent: u32) -> Option<Self> {
        let edges = |span: &CursorSpan| {
            let left = scene_device_pixel(i64::from(span.dx), scale_percent);
            let top = scene_device_pixel(i64::from(span.dy), scale_percent);
            let right =
                scene_device_pixel(i64::from(span.dx) + i64::from(span.width), scale_percent);
            let bottom =
                scene_device_pixel(i64::from(span.dy) + i64::from(span.height), scale_percent);
            (left < right && top < bottom).then_some((left, top, right, bottom))
        };
        let (left, top, right, bottom) = spans.iter().filter_map(edges).reduce(|held, span| {
            (
                held.0.min(span.0),
                held.1.min(span.1),
                held.2.max(span.2),
                held.3.max(span.3),
            )
        })?;
        let width = usize::try_from(right - left).ok()?;
        let height = usize::try_from(bottom - top).ok()?;
        let mut pixels = vec![[0.0_f32; 4]; width * height];
        // Front to back as declared, so blended back to front.
        for span in spans.iter().rev() {
            let Some((span_left, span_top, span_right, span_bottom)) = edges(span) else {
                continue;
            };
            let source = span.rgba.map(|channel| f32::from(channel) / 255.0);
            for row in (span_top - top)..(span_bottom - top) {
                for column in (span_left - left)..(span_right - left) {
                    let pixel = &mut pixels[row as usize * width + column as usize];
                    *pixel = over(source, *pixel);
                }
            }
        }
        Some(Self {
            left,
            top,
            width,
            height,
            pixels,
        })
    }

    /// The piece's colour at `(x, y)` device pixels from the hotspot,
    /// interpolated between the four nearest pixel centres.
    fn sample(&self, x: f64, y: f64) -> [f32; 4] {
        let fx = x - self.left as f64 - 0.5;
        let fy = y - self.top as f64 - 0.5;
        let (ix, iy) = (fx.floor(), fy.floor());
        let (tx, ty) = ((fx - ix) as f32, (fy - iy) as f32);
        let texel = |column: f64, row: f64| {
            if column < 0.0 || row < 0.0 {
                return [0.0; 4];
            }
            let (column, row) = (column as usize, row as usize);
            if column >= self.width || row >= self.height {
                return [0.0; 4];
            }
            self.pixels[row * self.width + column]
        };
        let a = texel(ix, iy);
        let b = texel(ix + 1.0, iy);
        let c = texel(ix, iy + 1.0);
        let d = texel(ix + 1.0, iy + 1.0);
        std::array::from_fn(|channel| {
            let top = a[channel] + (b[channel] - a[channel]) * tx;
            let bottom = c[channel] + (d[channel] - c[channel]) * tx;
            top + (bottom - top) * ty
        })
    }

    fn corners(&self) -> [[f64; 2]; 4] {
        let (left, top) = (self.left as f64, self.top as f64);
        let (right, bottom) = (left + self.width as f64, top + self.height as f64);
        [[left, top], [right, top], [left, bottom], [right, bottom]]
    }
}

fn over(source: [f32; 4], under: [f32; 4]) -> [f32; 4] {
    let keep = 1.0 - source[3];
    std::array::from_fn(|channel| source[channel] + under[channel] * keep)
}

/// Renders `spans` rotated by `turns` onto device pixels at `scale_percent`; returns `None` when no
/// piece is turned and the declared spans apply unchanged.
#[must_use]
pub fn swung_spans(
    spans: &[CursorSpan],
    swing: &CursorSwing,
    turns: &[i32],
    scale_percent: u32,
) -> Option<Vec<CursorSpan>> {
    if turns.len() != swing.links.len() || turns.iter().all(|turn| *turn == 0) {
        return None;
    }
    let device = f64::from(scale_percent) / 100.0 / f64::from(SCENE_UNITS_PER_PIXEL);
    let mut first = 0_usize;
    let mut pieces = Vec::with_capacity(swing.links.len());
    let mut placed = [0.0_f64, 0.0];
    for (index, link) in swing.links.iter().enumerate() {
        let last = first.checked_add(usize::try_from(link.spans).ok()?)?;
        let joint = link.joint.map(|value| f64::from(value) * device);
        if index > 0 {
            let previous = swing.links[index - 1]
                .joint
                .map(|value| f64::from(value) * device);
            let angle = f64::from(turns[index - 1]) / f64::from(SWING_TURN_STEPS) * TAU;
            let reach = turned([joint[0] - previous[0], joint[1] - previous[1]], angle);
            placed = add(placed, reach);
        }
        let angle = f64::from(turns[index]) / f64::from(SWING_TURN_STEPS) * TAU;
        let image = PieceImage::of(spans.get(first..last)?, scale_percent);
        pieces.push((image, joint, placed, angle));
        first = last;
    }
    let placed_corners = pieces
        .iter()
        .map(|(image, joint, placed, angle)| {
            let image = image.as_ref()?;
            Some(image.corners().map(|corner| {
                add(
                    *placed,
                    turned([corner[0] - joint[0], corner[1] - joint[1]], *angle),
                )
            }))
        })
        .collect::<Vec<_>>();
    // Each piece's reach on the display, a pixel wider for its sampling, so
    // a pixel asks only the pieces that can colour it: a long tail of small
    // segments costs little more than a short one.
    let reaches = placed_corners
        .iter()
        .map(|corners| {
            corners.map(|corners| {
                let xs = corners.map(|corner| corner[0]);
                let ys = corners.map(|corner| corner[1]);
                let low = |values: [f64; 4]| values.into_iter().fold(f64::MAX, f64::min) - 1.0;
                let high = |values: [f64; 4]| values.into_iter().fold(f64::MIN, f64::max) + 1.0;
                (low(xs), low(ys), high(xs), high(ys))
            })
        })
        .collect::<Vec<_>>();
    let corners = placed_corners
        .iter()
        .flatten()
        .flatten()
        .copied()
        .collect::<Vec<_>>();
    let left = corners
        .iter()
        .map(|corner| corner[0])
        .fold(f64::MAX, f64::min)
        .floor() as i64
        - 1;
    let top = corners
        .iter()
        .map(|corner| corner[1])
        .fold(f64::MAX, f64::min)
        .floor() as i64
        - 1;
    let right = corners
        .iter()
        .map(|corner| corner[0])
        .fold(f64::MIN, f64::max)
        .ceil() as i64
        + 1;
    let bottom = corners
        .iter()
        .map(|corner| corner[1])
        .fold(f64::MIN, f64::max)
        .ceil() as i64
        + 1;
    if left >= right || top >= bottom {
        return Some(Vec::new());
    }
    let units = |device: i64| device_pixel_scene_units(device as i32, scale_percent);
    let mut swung = Vec::new();
    for row in top..bottom {
        let middle = row as f64 + 0.5;
        let crossing = (0..pieces.len())
            .rev()
            .filter(|index| {
                reaches[*index].is_some_and(|(_, low, _, high)| low <= middle && middle <= high)
            })
            .collect::<Vec<_>>();
        let mut run: Option<(i64, [u8; 4])> = None;
        for column in left..=right {
            let rgba = if column == right {
                [0; 4]
            } else {
                let centre = [column as f64 + 0.5, row as f64 + 0.5];
                let mut colour = [0.0_f32; 4];
                for index in &crossing {
                    let (image, joint, placed, angle) = &pieces[*index];
                    let Some(image) = image else {
                        continue;
                    };
                    if reaches[*index]
                        .is_some_and(|(left, _, right, _)| centre[0] < left || centre[0] > right)
                    {
                        continue;
                    }
                    let source = add(
                        *joint,
                        turned([centre[0] - placed[0], centre[1] - placed[1]], -angle),
                    );
                    colour = over(image.sample(source[0], source[1]), colour);
                }
                let alpha = (colour[3].clamp(0.0, 1.0) * 255.0).round() as u8;
                let channel =
                    |value: f32| ((value.clamp(0.0, 1.0) * 255.0).round() as u8).min(alpha);
                [
                    channel(colour[0]),
                    channel(colour[1]),
                    channel(colour[2]),
                    alpha,
                ]
            };
            match run {
                Some((_, held)) if held == rgba => {}
                _ => {
                    if let Some((start, held)) = run.take() {
                        if held[3] > 0 {
                            swung.push(CursorSpan {
                                dx: units(start),
                                dy: units(row),
                                width: units(column) - units(start),
                                height: units(row + 1) - units(row),
                                rgba: held,
                            });
                        }
                    }
                    run = Some((column, rgba));
                }
            }
        }
    }
    Some(swung)
}

/// Transforms `point` (scene units from hotspot) by `turns` into logical pixels from hotspot,
/// rotating with the piece whose span band holds or is nearest to it.
#[must_use]
pub fn swung_point(
    spans: &[CursorSpan],
    swing: &CursorSwing,
    turns: &[i32],
    point: [i32; 2],
) -> [f64; 2] {
    let unit = f64::from(SCENE_UNITS_PER_PIXEL);
    let logical = |value: [i32; 2]| [f64::from(value[0]) / unit, f64::from(value[1]) / unit];
    let declared = logical(point);
    if turns.len() != swing.links.len() {
        return declared;
    }
    let mut first = 0_usize;
    let mut holder = 0;
    let mut nearest = i64::MAX;
    for (index, link) in swing.links.iter().enumerate() {
        let last = (first + link.spans as usize).min(spans.len());
        let piece = &spans[first.min(last)..last];
        first = last;
        let Some(top) = piece.iter().map(|span| i64::from(span.dy)).min() else {
            continue;
        };
        let bottom = piece
            .iter()
            .map(|span| i64::from(span.dy) + i64::from(span.height))
            .max()
            .unwrap_or(top);
        let y = i64::from(point[1]);
        let away = if y < top {
            top - y
        } else if y >= bottom {
            y - bottom + 1
        } else {
            0
        };
        if away < nearest {
            nearest = away;
            holder = index;
        }
    }
    let angle = |index: usize| f64::from(turns[index]) / f64::from(SWING_TURN_STEPS) * TAU;
    let mut placed = [0.0, 0.0];
    for index in 1..=holder {
        let from = logical(swing.links[index - 1].joint);
        let to = logical(swing.links[index].joint);
        placed = add(
            placed,
            turned([to[0] - from[0], to[1] - from[1]], angle(index - 1)),
        );
    }
    let joint = logical(swing.links[holder].joint);
    add(
        placed,
        turned(
            [declared[0] - joint[0], declared[1] - joint[1]],
            angle(holder),
        ),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::desktop_protocol::{CursorSwingLink, CursorSwingPhysics};

    const PIXEL: i32 = SCENE_UNITS_PER_PIXEL;

    fn bar() -> Vec<CursorSpan> {
        (0..10)
            .map(|row| CursorSpan {
                dx: 0,
                dy: row * PIXEL,
                width: 2 * PIXEL,
                height: PIXEL,
                rgba: [255, 255, 255, 255],
            })
            .collect()
    }

    fn physics() -> CursorSwingPhysics {
        CursorSwingPhysics {
            mass_permille: 1000,
            stiffness: 150,
            drag_permille: 4000,
            gravity: 0,
            press_spin: 12_000,
            wheel_spin: 6_000,
            bounce: false,
            joint_friction_permille: 0,
            time_scale_permille: 1000,
            length_scale_permille: 1_000,
        }
    }

    fn pendulum(physics: CursorSwingPhysics) -> CursorSwing {
        CursorSwing {
            links: vec![CursorSwingLink::new(10, [0, 0])],
            end: [PIXEL, 10 * PIXEL],
            physics,
        }
    }

    fn chain(links: u32, physics: CursorSwingPhysics) -> CursorSwing {
        CursorSwing {
            links: (0..links)
                .map(|index| {
                    CursorSwingLink::new(10 / links, [PIXEL, (index * 10 / links) as i32 * PIXEL])
                })
                .enumerate()
                .map(|(index, mut link)| {
                    if index == 0 {
                        link.joint = [0, 0];
                    }
                    link
                })
                .collect(),
            end: [PIXEL, 10 * PIXEL],
            physics,
        }
    }

    fn at(start: Instant, millis: u64) -> Instant {
        start + Duration::from_millis(millis)
    }

    fn carry(motion: &mut SwingMotion, swing: &CursorSwing, start: Instant) -> u64 {
        let mut millis = 0;
        for frame in 0..=30 {
            millis = frame * 8;
            motion.advance(
                swing,
                Point {
                    x: 100.0 + frame as f64 * 12.0,
                    y: 100.0,
                },
                at(start, millis),
                &[],
            );
        }
        millis
    }

    #[test]
    fn a_point_of_the_drawing_turns_with_its_piece() {
        let swing = pendulum(physics());
        let point = [0, 10 * SCENE_UNITS_PER_PIXEL];
        assert_eq!(swung_point(&bar(), &swing, &[0], point), [0.0, 10.0]);
        let turned = swung_point(&bar(), &swing, &[SWING_TURN_STEPS / 4], point);
        assert!((turned[0] + 10.0).abs() < 1e-9 && turned[1].abs() < 1e-9);
    }

    #[test]
    fn a_still_pointer_never_swings_and_draws_its_declared_spans() {
        let start = crate::clock::behaviour();
        let swing = pendulum(physics());
        let mut motion = SwingMotion::default();
        for frame in 0..20 {
            motion.advance(
                &swing,
                Point { x: 50.0, y: 50.0 },
                at(start, frame * 7),
                &[],
            );
        }
        assert_eq!(motion.turns(), vec![0]);
        assert!(!motion.moving());
        assert_eq!(swung_spans(&bar(), &swing, &motion.turns(), 100), None);
    }

    #[test]
    fn carrying_the_pointer_swings_it_back_and_the_spring_settles_it() {
        let start = crate::clock::behaviour();
        let swing = pendulum(physics());
        let mut motion = SwingMotion::default();
        let mut millis = carry(&mut motion, &swing, start);
        // Carried to the right, the weight trails to the left: the drawing
        // turns clockwise from below the hotspot towards the left.
        let trailing = motion.turns()[0];
        assert!(trailing > 0, "turned {trailing}");
        assert!(motion.moving());
        while motion.moving() && millis < 10_000 {
            millis += 8;
            motion.advance(&swing, Point { x: 460.0, y: 100.0 }, at(start, millis), &[]);
        }
        assert!(!motion.moving(), "still swinging after ten seconds");
        assert_eq!(motion.turns(), vec![0]);
        assert_eq!(swung_spans(&bar(), &swing, &motion.turns(), 100), None);
    }

    #[test]
    fn the_same_path_swings_the_same_way_at_any_frame_rate() {
        let start = crate::clock::behaviour();
        let swing = pendulum(physics());
        let run = |frame_millis: u64| {
            let mut motion = SwingMotion::default();
            let mut millis = 0;
            while millis <= 240 {
                let x = 100.0 + (millis as f64 / 240.0 * 360.0);
                motion.advance(&swing, Point { x, y: 100.0 }, at(start, millis), &[]);
                millis += frame_millis;
            }
            motion.turns()[0]
        };
        let (sixty, one_twenty) = (run(16), run(8));
        assert!(
            (sixty - one_twenty).abs() < 40,
            "{sixty} against {one_twenty}"
        );
    }

    #[test]
    fn gravity_without_a_spring_hangs_the_weight_below_the_hotspot() {
        let start = crate::clock::behaviour();
        let swing = pendulum(CursorSwingPhysics {
            stiffness: 0,
            gravity: 1500,
            ..physics()
        });
        let mut motion = SwingMotion::default();
        let mut millis = 0;
        while millis < 8_000 {
            motion.advance(&swing, Point { x: 50.0, y: 50.0 }, at(start, millis), &[]);
            millis += 10;
        }
        // The weight was declared a pixel right of straight down: hanging,
        // it turns clockwise by that slant.
        let expected = (1.0_f64.atan2(10.0) / TAU * f64::from(SWING_TURN_STEPS)).round() as i32;
        assert!(
            (motion.turns()[0] - expected).abs() <= 3,
            "{:?}",
            motion.turns()
        );
    }

    #[test]
    fn a_leaning_chain_settles_at_its_lean_in_its_own_shape_and_stands_up_when_let_go() {
        let start = crate::clock::behaviour();
        let lean = 0.4_f64;
        let steps = |radians: f64| (radians / TAU * f64::from(SWING_TURN_STEPS)).round() as i32;
        for (what, swing) in [
            ("a pendulum", pendulum(physics())),
            ("a chain of three", chain(3, physics())),
            (
                "a free pendulum in still air",
                pendulum(CursorSwingPhysics {
                    stiffness: 0,
                    drag_permille: 0,
                    ..physics()
                }),
            ),
            (
                "a free chain in still air",
                chain(
                    2,
                    CursorSwingPhysics {
                        stiffness: 0,
                        drag_permille: 0,
                        ..physics()
                    },
                ),
            ),
        ] {
            let mut motion = SwingMotion::default();
            let pointer = Point { x: 300.0, y: 200.0 };
            motion.advance(&swing, pointer, at(start, 0), &[]);
            let mut millis = 0;
            while millis < 6_000 {
                millis += 10;
                let share = (millis as f64 / 1_000.0).min(1.0);
                motion.lean(lean * share, 1_500.0 * share);
                motion.advance(&swing, pointer, at(start, millis), &[]);
            }
            assert!(!motion.moving(), "{what} still rocks");
            let turns = motion.turns();
            assert!(
                (turns[0] - steps(lean)).abs() <= 2,
                "{what} does not hang at its lean: {turns:?}"
            );
            if swing.physics.stiffness > 0 {
                assert!(
                    turns.iter().all(|turn| (turn - turns[0]).abs() <= 2),
                    "{what} lost its shape: {turns:?}"
                );
                motion.lean(0.0, 0.0);
                while millis < 12_000 {
                    millis += 10;
                    motion.advance(&swing, pointer, at(start, millis), &[]);
                }
                assert!(
                    motion.turns().iter().all(|turn| turn.abs() <= 2),
                    "{what} did not stand up again: {:?}",
                    motion.turns()
                );
            }
        }
    }

    #[test]
    fn a_whirled_free_pointer_turns_full_circles() {
        let start = crate::clock::behaviour();
        let swing = pendulum(CursorSwingPhysics {
            stiffness: 0,
            drag_permille: 0,
            ..physics()
        });
        let mut motion = SwingMotion::default();
        let mut previous = 0;
        let mut travelled = 0;
        for frame in 0..400 {
            let angle = frame as f64 * 0.12;
            let pointer = Point {
                x: 200.0 + 20.0 * angle.cos(),
                y: 200.0 + 20.0 * angle.sin(),
            };
            motion.advance(&swing, pointer, at(start, frame * 4), &[]);
            let turn = motion.turns()[0];
            let step = (turn - previous).rem_euclid(SWING_TURN_STEPS);
            travelled += if step > SWING_TURN_STEPS / 2 {
                step - SWING_TURN_STEPS
            } else {
                step
            };
            previous = turn;
        }
        assert!(
            travelled.abs() > 2 * SWING_TURN_STEPS,
            "only {travelled} steps of turn"
        );
    }

    #[test]
    fn a_press_spins_a_resting_chain_and_a_heavier_one_less() {
        let start = crate::clock::behaviour();
        let spun = |mass_permille| {
            let swing = pendulum(CursorSwingPhysics {
                mass_permille,
                ..physics()
            });
            let mut motion = SwingMotion::default();
            motion.advance(&swing, Point { x: 50.0, y: 50.0 }, at(start, 0), &[]);
            motion.spin(f64::from(swing.physics.press_spin) / 1000.0);
            assert!(motion.moving());
            motion.advance(&swing, Point { x: 50.0, y: 50.0 }, at(start, 30), &[]);
            motion.turns()[0]
        };
        let (light, heavy) = (spun(1000), spun(4000));
        assert!(light > heavy && heavy > 0, "{light} against {heavy}");
    }

    #[test]
    fn a_warped_pointer_takes_its_chain_along_unswung() {
        let start = crate::clock::behaviour();
        let swing = pendulum(physics());
        let mut motion = SwingMotion::default();
        motion.advance(&swing, Point { x: 50.0, y: 50.0 }, at(start, 0), &[]);
        motion.advance(
            &swing,
            Point {
                x: 1500.0,
                y: 900.0,
            },
            at(start, 8),
            &[],
        );
        assert_eq!(motion.turns(), vec![0]);
    }

    #[test]
    fn the_next_piece_hangs_from_its_joint_not_from_the_weight_before_it() {
        let start = crate::clock::behaviour();
        let mut swing = chain(
            2,
            CursorSwingPhysics {
                stiffness: 20,
                drag_permille: 300,
                ..physics()
            },
        );
        swing.links[0].weight = Some([PIXEL, 2 * PIXEL]);
        swing.validate(10).unwrap();
        let mut motion = SwingMotion::default();
        carry(&mut motion, &swing, start);
        let joint = motion.joint(1);
        let weight = motion.points[0];
        let pivot = motion.pivot;
        let unit = f64::from(PIXEL);
        let declared = |[x, y]: [i32; 2]| f64::from(x).hypot(f64::from(y)) / unit;
        assert!(
            (distance(joint, pivot) - declared(swing.links[1].joint)).abs() < 0.05,
            "the joint stays where it was declared on the first piece"
        );
        assert!(
            (distance(weight, pivot) - declared([PIXEL, 2 * PIXEL])).abs() < 0.05,
            "the weight stays where it was declared"
        );
        let turn = motion.turns()[0];
        assert!(turn != 0, "the first piece swung");
        let joint_turn = wrap(heading(sub(joint, pivot)) - heading([1.0, 5.0]));
        assert!(
            (joint_turn / TAU * f64::from(SWING_TURN_STEPS) - f64::from(turn)).abs() < 4.0,
            "the joint turns with the piece: {joint_turn} against {turn}"
        );
    }

    #[test]
    fn a_swing_at_another_pace_runs_the_same_motion_faster_or_slower() {
        let start = crate::clock::behaviour();
        let spun = |time_scale_permille: u32, millis: u64| {
            let swing = pendulum(CursorSwingPhysics {
                time_scale_permille,
                ..physics()
            });
            let mut motion = SwingMotion::default();
            let pointer = Point { x: 50.0, y: 50.0 };
            motion.advance(&swing, pointer, at(start, 0), &[]);
            motion.spin(20.0);
            let mut now = 0;
            while now < millis {
                now += 8;
                motion.advance(&swing, pointer, at(start, now), &[]);
            }
            motion.turns()[0]
        };
        let ordinary = spun(1000, 160);
        assert!(ordinary.abs() > 20, "{ordinary}");
        for (pace, millis) in [(2000, 80), (500, 320)] {
            let other = spun(pace, millis);
            assert!(
                (other - ordinary).abs() <= 8,
                "at {pace}: {other} against {ordinary}"
            );
        }
        assert!((spun(500, 160) - ordinary).abs() > 8, "half the pace lags");
    }

    #[test]
    fn a_slow_swing_turns_at_every_frame_rather_than_in_jumps() {
        let start = crate::clock::behaviour();
        let swing = pendulum(CursorSwingPhysics {
            time_scale_permille: MIN_CURSOR_SWING_TIME_SCALE_PERMILLE,
            ..physics()
        });
        let mut motion = SwingMotion::default();
        let pointer = Point { x: 50.0, y: 50.0 };
        motion.advance(&swing, pointer, at(start, 0), &[]);
        motion.spin(200.0);
        let mut turns = Vec::new();
        for frame in 1..=60 {
            motion.advance(&swing, pointer, at(start, frame * 8), &[]);
            turns.push(motion.turns()[0]);
        }
        let changes = turns
            .windows(2)
            .map(|pair| (pair[1] - pair[0]).abs())
            .collect::<Vec<_>>();
        let least = *changes.iter().min().unwrap();
        let most = *changes.iter().max().unwrap();
        assert!(least > 0, "a frame stood still: {turns:?}");
        assert!(most <= 2 * least + 2, "a frame jumped: {turns:?}");
    }

    /// Joint friction transfers a child piece's relative spin into the chain rather than
    /// dissipating it, and leaves a single-piece pendulum unaffected.
    #[test]
    fn joint_friction_rubs_out_turning_against_a_neighbour_and_leaves_a_pendulum_alone() {
        let start = crate::clock::behaviour();
        let free = CursorSwingPhysics {
            stiffness: 0,
            drag_permille: 0,
            ..physics()
        };
        let rubbed = CursorSwingPhysics {
            joint_friction_permille: 100_000,
            ..free
        };
        let carried = |swing: &CursorSwing| {
            let mut motion = SwingMotion::default();
            carry(&mut motion, swing, start);
            motion.turns()
        };
        assert_eq!(carried(&pendulum(free)), carried(&pendulum(rubbed)));
        let flicked = |physics: CursorSwingPhysics| {
            let swing = chain(2, physics);
            let mut motion = SwingMotion::default();
            let pointer = Point { x: 300.0, y: 200.0 };
            motion.advance(&swing, pointer, at(start, 0), &[]);
            motion.previous[1][0] += 0.02;
            let before = motion.bends().nth(1).unwrap();
            let mut millis = 0;
            let mut bend = before;
            let mut turned = 0.0;
            while millis < 200 {
                millis += 8;
                motion.advance(&swing, pointer, at(start, millis), &[]);
                let now = motion.bends().nth(1).unwrap();
                turned = wrap(now - bend).abs();
                bend = now;
            }
            (turned, motion.turns()[0])
        };
        let (loose, _) = flicked(free);
        let (stiff, first) = flicked(rubbed);
        assert!(loose > 0.01, "the flicked piece swings on its own: {loose}");
        assert!(
            stiff * 10.0 < loose,
            "friction stops it turning against its neighbour: {stiff} against {loose}"
        );
        assert!(first != 0, "its swing went to the piece above it");
    }

    #[test]
    fn a_light_tail_hardly_pulls_at_the_piece_it_hangs_from() {
        let start = crate::clock::behaviour();
        let unheld = CursorSwingPhysics {
            stiffness: 0,
            drag_permille: 0,
            ..physics()
        };
        let with_tail = |mass_permille: u32| {
            let mut swing = chain(2, unheld);
            swing.links[0].weight = Some(swing.links[1].joint);
            swing.links[1].mass_permille = Some(mass_permille);
            swing
        };
        let first = |swing: &CursorSwing| {
            let mut motion = SwingMotion::default();
            carry(&mut motion, swing, start);
            motion.turns()[0]
        };
        // The heavy piece alone: its weight where the tail's joint is.
        let mut alone = pendulum(unheld);
        alone.end = with_tail(1000).links[1].joint;
        let reference = first(&alone);
        let light = first(&with_tail(50));
        let heavy = first(&with_tail(1000));
        assert!(
            (light - reference).abs() < (heavy - reference).abs(),
            "light {light}, heavy {heavy}, alone {reference}"
        );
    }

    /// Verifies scaling laws: a 4x physics chain matches a 1x chain at 1/4 gravity (half
    /// frequency), turns less for the same hand path, and bounces at its drawn bounds.
    #[test]
    fn a_pointer_larger_in_its_physics_swings_slower_and_heavier() {
        let start = crate::clock::behaviour();
        let free = CursorSwingPhysics {
            stiffness: 0,
            drag_permille: 0,
            gravity: 1600,
            ..physics()
        };
        let large = CursorSwingPhysics {
            length_scale_permille: 4000,
            ..free
        };
        let spun = |physics: CursorSwingPhysics| {
            let swing = pendulum(physics);
            let mut motion = SwingMotion::default();
            let pointer = Point { x: 300.0, y: 200.0 };
            motion.advance(&swing, pointer, at(start, 0), &[]);
            motion.spin(6.0);
            let mut millis = 0;
            let mut turns = Vec::new();
            while millis < 400 {
                millis += 8;
                motion.advance(&swing, pointer, at(start, millis), &[]);
                turns.push(motion.turns()[0]);
            }
            turns
        };
        let weaker = spun(CursorSwingPhysics {
            gravity: 400,
            ..free
        });
        let sized = spun(large);
        assert!(
            sized
                .iter()
                .zip(&weaker)
                .all(|(sized, weaker)| (sized - weaker).abs() <= 4),
            "{sized:?} against {weaker:?}"
        );
        assert_ne!(spun(free), sized, "a drawn-size pointer swings faster");
        let carried = |physics: CursorSwingPhysics| {
            let mut motion = SwingMotion::default();
            carry(&mut motion, &pendulum(physics), start);
            motion.turns()[0]
        };
        let (small, big) = (
            carried(physics()),
            carried(CursorSwingPhysics {
                length_scale_permille: 4000,
                ..physics()
            }),
        );
        assert!(big > 0 && big < small, "{big} against {small}");
        let display = Rect {
            x: 0,
            y: 0,
            width: 105,
            height: 200,
        };
        let swing = pendulum(CursorSwingPhysics {
            bounce: true,
            ..large
        });
        let mut motion = SwingMotion::default();
        let pointer = Point { x: 100.0, y: 100.0 };
        motion.advance(&swing, pointer, at(start, 0), &[display]);
        motion.spin(-30.0);
        for frame in 1..200 {
            motion.advance(&swing, pointer, at(start, frame * 5), &[display]);
            let drawn = 100.0 + (motion.points[0][0] - 100.0) / 4.0;
            assert!(
                drawn < 105.0,
                "the drawn weight left the display at {frame}"
            );
        }
    }

    /// Guards extreme parameter stability: an over-stiff spring stays rigid, and a featherweight
    /// chain under max gravity and spin stays finite.
    #[test]
    fn extreme_physics_stays_a_chain() {
        let start = crate::clock::behaviour();
        let rigid = pendulum(CursorSwingPhysics {
            mass_permille: 1,
            stiffness: u32::MAX,
            ..physics()
        });
        let mut motion = SwingMotion::default();
        carry(&mut motion, &rigid, start);
        let turn = motion.turns()[0];
        assert!(turn.abs() <= 2, "a rigid spring barely gives: {turn}");
        let mut wild = chain(
            5,
            CursorSwingPhysics {
                mass_permille: 1,
                stiffness: 0,
                drag_permille: 0,
                gravity: u32::MAX,
                press_spin: u32::MAX,
                joint_friction_permille: u32::MAX,
                ..physics()
            },
        );
        wild.links[3].mass_permille = Some(u32::MAX);
        let mut motion = SwingMotion::default();
        let mut millis = carry(&mut motion, &wild, start);
        motion.spin(f64::from(u32::MAX) / 1000.0);
        while millis < 600 {
            millis += 8;
            motion.advance(&wild, Point { x: 460.0, y: 100.0 }, at(start, millis), &[]);
            assert!(
                motion
                    .points
                    .iter()
                    .flatten()
                    .all(|value| value.is_finite()),
                "{:?}",
                motion.points
            );
        }
        let pivot = motion.pivot;
        assert!(
            motion
                .points
                .iter()
                .all(|point| distance(*point, pivot) < 20.0),
            "the chain kept its length: {:?}",
            motion.points
        );
    }

    #[test]
    fn a_chain_tumbles_and_every_piece_turns() {
        let start = crate::clock::behaviour();
        for links in [2, 5] {
            let swing = chain(
                links,
                CursorSwingPhysics {
                    stiffness: 20,
                    drag_permille: 300,
                    ..physics()
                },
            );
            swing.validate(10).unwrap();
            let mut motion = SwingMotion::default();
            carry(&mut motion, &swing, start);
            let turns = motion.turns();
            assert_eq!(turns.len(), links as usize);
            assert!(turns.iter().all(|turn| *turn != 0), "{turns:?}");
            let drawn = swung_spans(&bar(), &swing, &turns, 150).unwrap();
            assert!(!drawn.is_empty());
        }
    }

    #[test]
    fn bouncing_keeps_a_swinging_weight_on_the_display() {
        let start = crate::clock::behaviour();
        let swing = pendulum(CursorSwingPhysics {
            stiffness: 0,
            drag_permille: 0,
            bounce: true,
            ..physics()
        });
        let display = Rect {
            x: 0,
            y: 0,
            width: 105,
            height: 200,
        };
        let mut motion = SwingMotion::default();
        motion.advance(
            &swing,
            Point { x: 100.0, y: 100.0 },
            at(start, 0),
            &[display],
        );
        motion.spin(-30.0);
        for frame in 1..200 {
            motion.advance(
                &swing,
                Point { x: 100.0, y: 100.0 },
                at(start, frame * 5),
                &[display],
            );
            assert!(
                motion.points[0][0] < 105.0,
                "the weight left the display at frame {frame}"
            );
        }
    }

    #[test]
    fn a_quarter_turn_draws_the_bar_lying_left_of_the_hotspot() {
        let swing = pendulum(physics());
        let drawn = swung_spans(&bar(), &swing, &[SWING_TURN_STEPS / 4], 100).unwrap();
        let covered = |x: i32, y: i32| {
            drawn.iter().any(|span| {
                span.rgba[3] > 200
                    && span.dx <= x * PIXEL
                    && x * PIXEL < span.dx + span.width
                    && span.dy <= y * PIXEL
                    && y * PIXEL < span.dy + span.height
            })
        };
        assert!(covered(-5, 0));
        assert!(covered(-8, 1));
        assert!(!covered(0, 5));
        assert!(drawn.iter().all(|span| span.rgba[..3]
            .iter()
            .all(|channel| *channel <= span.rgba[3])));
    }
}
