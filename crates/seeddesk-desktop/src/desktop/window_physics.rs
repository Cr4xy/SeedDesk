//! Simulates window swing and throw via 2x2 rigid lattices on [`pointer_now`] (clock readings
//! cannot cross reloads, so new generations start upright); [`Deformation::keeps_input`] leaves
//! real position and input put while [`WindowVisualTransform::catch`] catches flying windows.
//! Disabled under Reduce motion, Screen effects off (Ctrl+Alt+Shift+E), high contrast, lock screen,
//! or credential prompts; slow releases, snaps, tiles, and camera insets never throw.

use super::window_bend::BentPresentation;
use super::*;
use seeddesk_core::cursor_swing::{SwingMotion, SWING_TURN_STEPS};
#[cfg(doc)]
use seeddesk_core::desktop_protocol::WindowVisualTransform;
use seeddesk_core::desktop_protocol::{
    CursorSwing, CursorSwingLink, CursorSwingPhysics, Deformation, DeformationFrame,
    PresentationSample, PresentationTrack, MAX_DEFORMATION_FRAMES, MAX_TRACK_SAMPLES,
    MAX_TRACK_STEP_MICROS,
};
use seeddesk_ui::appearance::WindowFun;
use std::collections::VecDeque;
use std::f64::consts::TAU;
use std::time::{Duration, Instant};

/// Lattice interval (20 ms) for settling swings; turns are slow enough that broker linear
/// interpolation between lattices draws smoothly.
const SWING_STEP_MICROS: u64 = 20_000;
/// The longest one track lets a swing settle before the desktop looks at it
/// again, and hands it another if it still swings.
const SWING_SETTLE_MICROS: u64 = SWING_STEP_MICROS * (MAX_DEFORMATION_FRAMES as u64 - 1);
/// The most time one look at a swinging window moves it on by: a desktop that
/// was not asked for a while finds it as the last track left it.
const SWING_LONGEST_PASS: Duration = Duration::from_secs(4);
/// How far around the window, in logical pixels, its turned picture is laid
/// out, so its shadow turns with it rather than being stretched.
const SWING_MARGIN: i32 = 64;
/// A grab closer than this to the window's middle, in logical pixels, has no
/// lever to swing it by.
const LEAST_LEVER: f64 = 8.0;
/// Baseline swing stiffness (rad/s² per rad) and air damping (permille/s) scaled by
/// [`WindowFun::swing_strength`] percent.
const SWING_STIFFNESS: u32 = 50;
const SWING_DRAG_PERMILLE: u32 = 3_000;

/// How far back a drag's motions are looked at to tell how fast the window
/// was moving when it was let go of.
const THROW_LOOK_BACK: Duration = Duration::from_millis(80);
/// A drag whose last motion is older than this when it is let go of had
/// come to a stop.
const THROW_STALE: Duration = Duration::from_millis(50);
/// Slower than this, in logical pixels per second, a window stays where it
/// is let go of.
const THROW_LEAST_SPEED: f64 = 800.0;
/// The fastest a window is thrown, in logical pixels per second.
const THROW_MOST_SPEED: f64 = 6_000.0;
/// Baseline air drag (rate/s) and rolling deceleration (logical px/s²) scaled by
/// [`WindowFun::glide`] percent.
const THROW_AIR: f64 = 1.6;
const THROW_FRICTION: f64 = 900.0;
const THROW_RESTITUTION: f64 = 0.6;
/// The step the flight is worked out in, in seconds.
const THROW_SIMULATION_STEP: f64 = 0.001;
const THROW_PATH_MICROS: u64 = 10_000;
/// The longest a flight, with the swing it carries, is played: as long as a
/// deformation can last.
const THROW_LONGEST_MICROS: u64 =
    MAX_TRACK_STEP_MICROS as u64 * (MAX_DEFORMATION_FRAMES as u64 - 1);

#[derive(Clone, Debug)]
struct Swinging {
    window: u64,
    /// Which drag hung it up: the button and where on the window it was
    /// taken. A new drag of the same window hangs it up afresh.
    held_by: (u32, [i64; 2]),
    motion: SwingMotion,
    /// The rod from the grab point to the window's middle.
    rod: CursorSwing,
    /// The grab point, in logical pixels from the extent's top left.
    grab: [f64; 2],
    extent: Rect,
    now: Instant,
    handed: Option<(Instant, BentPresentation)>,
}

#[derive(Clone, Debug)]
struct Flight {
    window: u64,
    since: Instant,
    /// Where it really stands: where it comes to rest.
    landed: Rect,
    /// Its extent's top left at every [`THROW_PATH_MICROS`] of the flight, in
    /// logical pixels, from where it was let go of to where it comes to rest.
    path: Vec<[f64; 2]>,
    extent: Rect,
    presentation: BentPresentation,
}

impl Flight {
    /// How far from where it comes to rest the window is drawn `elapsed`
    /// into the flight, in logical pixels.
    fn offset(&self, elapsed: Duration) -> [f64; 2] {
        let along = elapsed.as_secs_f64() * 1e6 / THROW_PATH_MICROS as f64;
        let index = along.floor() as usize;
        let at = match (self.path.get(index), self.path.get(index + 1)) {
            (Some(from), Some(to)) => {
                let share = along - index as f64;
                [
                    from[0] + (to[0] - from[0]) * share,
                    from[1] + (to[1] - from[1]) * share,
                ]
            }
            _ => self
                .path
                .last()
                .copied()
                .unwrap_or([f64::from(self.extent.x), f64::from(self.extent.y)]),
        };
        [
            at[0] - f64::from(self.extent.x),
            at[1] - f64::from(self.extent.y),
        ]
    }
}

/// The window being carried and where its top left stood at each of the
/// drag's latest motions, with the moment.
type Trail = (u64, VecDeque<([f64; 2], Instant)>);

#[derive(Default)]
struct Physics {
    swinging: Vec<Swinging>,
    flights: Vec<Flight>,
    trail: Option<Trail>,
    next_track: u64,
}

thread_local! {
    static PHYSICS: RefCell<Physics> = RefCell::new(Physics {
        // Apart from the tracks `shell_motion` gives out, the bends'
        // (`0x8000_0000` up), the particle emitters' (`0xC000_0000` up) and a
        // predecessor generation's.
        next_track: (u64::from(std::process::id()) << 32) | 0xA000_0000,
        ..Physics::default()
    });
}

impl Physics {
    fn track_id(&mut self) -> u64 {
        self.next_track = self.next_track.wrapping_add(1).max(1);
        self.next_track
    }
}

/// Whether windows may move by themselves at all: never under Reduce motion,
/// with Screen effects off, under high contrast, or over the lock screen or a
/// credential prompt.
fn physics_allowed(state: &DesktopState) -> bool {
    let generation = generation_state(state);
    seeddesk_ui::appearance::screen_effects()
        && !seeddesk_ui::appearance::high_contrast()
        && !seeddesk_ui::appearance::reduced_motion()
        && !generation.locked()
        && generation.authentication.is_none()
}

fn chosen(state: &DesktopState) -> Option<WindowFun> {
    physics_allowed(state).then(seeddesk_ui::appearance::window_fun)
}

/// The physics a swing of `strength` percent obeys: a looser spring for a
/// larger share, so the window tilts further and swings slower.
fn swing_physics(strength: u32) -> CursorSwingPhysics {
    CursorSwingPhysics {
        mass_permille: 1_000,
        stiffness: (SWING_STIFFNESS * 100 / strength.max(1)).max(1),
        drag_permille: SWING_DRAG_PERMILLE,
        gravity: 0,
        press_spin: 0,
        wheel_spin: 0,
        bounce: false,
        joint_friction_permille: 0,
        time_scale_permille: 1_000,
        length_scale_permille: 1_000,
    }
}

/// Advances swinging and flying windows before composition and returns each presentation plus the
/// next wake delay in µs; windows in `moving` are animated elsewhere and left alone.
pub(super) fn begin_window_physics(
    state: &DesktopState,
    moving: &BTreeSet<u64>,
) -> (Vec<(u64, BentPresentation)>, Option<u64>) {
    let now = pointer_now();
    let fun = chosen(state);
    let drag = drag_state(state).filter(|drag| !moving.contains(&drag.window));
    let windows = state
        .windows
        .iter()
        .filter(|window| window.mapped && window.presentation.shown)
        .map(|window| (window.id, (window.rectangle, window_extent(window))))
        .collect::<BTreeMap<_, _>>();
    PHYSICS.with(|physics| {
        let physics = &mut *physics.borrow_mut();
        let mut presented = Vec::new();
        let mut wake: Option<u64> = None;
        let Some(fun) = fun else {
            physics.swinging.clear();
            physics.flights.clear();
            return (presented, wake);
        };
        // Windows in flight, each on the track handed over when it was let
        // go of; a window moved meanwhile by anything else stands there.
        physics.flights.retain(|flight| {
            let elapsed = now.saturating_duration_since(flight.since);
            let duration = flight.presentation.track.duration_micros();
            let left = duration.saturating_sub(micros(elapsed));
            let standing = windows
                .get(&flight.window)
                .is_some_and(|(rectangle, _)| *rectangle == flight.landed)
                && !moving.contains(&flight.window)
                && drag.is_none_or(|drag| drag.window != flight.window);
            if left == 0 || !standing {
                return false;
            }
            let mut handed = flight.presentation.clone();
            let elapsed = micros(elapsed);
            handed.now = handed.track.at(elapsed);
            handed.standing = handed.deform.as_ref().map(|deform| deform.at(elapsed));
            presented.push((flight.window, handed));
            let left = left.max(MIN_DESKTOP_WAKE_MICROS);
            wake = Some(wake.map_or(left, |wake| wake.min(left)));
            true
        });
        if !fun.swing {
            physics.swinging.clear();
            return (presented, wake);
        }
        let rod_physics = swing_physics(fun.swing_strength);
        if let Some(drag) = drag {
            if let Some((rectangle, extent)) = windows.get(&drag.window).copied() {
                let held_by = (
                    drag.button,
                    [drag.offset_x, drag.offset_y].map(|offset| (offset * 64.0).round() as i64),
                );
                let current = physics
                    .swinging
                    .iter()
                    .any(|swinging| swinging.window == drag.window && swinging.held_by == held_by);
                if !current {
                    physics
                        .swinging
                        .retain(|swinging| swinging.window != drag.window);
                    // The grab is measured from the window, which stands below
                    // its title bar in the extent.
                    let grab = [
                        drag.offset_x + f64::from(rectangle.x - extent.x),
                        drag.offset_y + f64::from(rectangle.y - extent.y),
                    ];
                    if let Some(rod) = rod_of(extent, grab, rod_physics) {
                        physics.swinging.push(Swinging {
                            window: drag.window,
                            held_by,
                            motion: SwingMotion::default(),
                            rod,
                            grab,
                            extent,
                            now,
                            handed: None,
                        });
                    }
                }
            }
        }
        for mut swinging in std::mem::take(&mut physics.swinging) {
            if physics
                .flights
                .iter()
                .any(|flight| flight.window == swinging.window)
            {
                // A flight carries its window's swing with it.
                continue;
            }
            let Some((_, extent)) = windows
                .get(&swinging.window)
                .copied()
                .filter(|_| !moving.contains(&swinging.window))
            else {
                continue;
            };
            let held = drag.is_some_and(|drag| drag.window == swinging.window);
            swinging.rod.physics = rod_physics;
            let changed = swinging.advance(extent, now);
            let left = |swinging: &Swinging| {
                swinging.handed.as_ref().map_or(0, |(since, handed)| {
                    let age = micros(now.saturating_duration_since(*since));
                    handed.track.duration_micros().saturating_sub(age)
                })
            };
            if swinging.handed.is_none()
                || changed
                || (left(&swinging) == 0 && swinging.motion.moving())
            {
                let id = physics.track_id();
                swinging.handed = Some((now, swinging.settle(id)));
            }
            let remaining = left(&swinging);
            if remaining == 0 && !held {
                continue;
            }
            if remaining > 0 {
                let remaining = remaining.max(MIN_DESKTOP_WAKE_MICROS);
                wake = Some(wake.map_or(remaining, |wake| wake.min(remaining)));
            }
            // Only a window actually turned is presented: a track turning
            // nothing would only cost the broker a mesh.
            if let Some((since, handed)) = swinging
                .handed
                .as_ref()
                .filter(|(_, handed)| handed.deform.is_some() && remaining > 0)
            {
                // Chrome drawn as solids stands as the swing does now.
                let mut handed = handed.clone();
                let age = micros(now.saturating_duration_since(*since));
                handed.standing = handed.deform.as_ref().map(|deform| deform.at(age));
                presented.push((swinging.window, handed));
            }
            physics.swinging.push(swinging);
        }
        (presented, wake)
    })
}

fn micros(duration: Duration) -> u64 {
    u64::try_from(duration.as_micros()).unwrap_or(u64::MAX)
}

/// The rod a window standing over `extent` hangs from when held at `grab`,
/// in logical pixels from the extent's top left: from there to its middle.
/// Nothing when it is held too near its middle to swing.
fn rod_of(extent: Rect, grab: [f64; 2], physics: CursorSwingPhysics) -> Option<CursorSwing> {
    let reach = [
        f64::from(extent.width) / 2.0 - grab[0],
        f64::from(extent.height) / 2.0 - grab[1],
    ];
    if reach[0].hypot(reach[1]) < LEAST_LEVER {
        return None;
    }
    let unit = f64::from(SCENE_UNITS_PER_PIXEL);
    Some(CursorSwing {
        links: vec![CursorSwingLink::new(1, [0, 0])],
        end: reach.map(|value| (value * unit).round() as i32),
        physics,
    })
}

impl Swinging {
    fn pivot(&self, extent: Rect) -> Point {
        Point {
            x: f64::from(extent.x) + self.grab[0],
            y: f64::from(extent.y) + self.grab[1],
        }
    }

    /// Brings the swing to `now`, the grab point carried meanwhile from
    /// where it stood to where `extent` holds it now: whether that changed
    /// the way it settles.
    fn advance(&mut self, extent: Rect, now: Instant) -> bool {
        let passed = micros(
            now.saturating_duration_since(self.now)
                .min(SWING_LONGEST_PASS),
        );
        let moved = (extent.x, extent.y) != (self.extent.x, self.extent.y);
        let resized = (extent.width, extent.height) != (self.extent.width, self.extent.height);
        if resized {
            // A window that changed size hangs from the same share of itself.
            let share = [
                self.grab[0] / f64::from(self.extent.width.max(1)),
                self.grab[1] / f64::from(self.extent.height.max(1)),
            ];
            self.grab = [
                share[0] * f64::from(extent.width),
                share[1] * f64::from(extent.height),
            ];
            if let Some(rod) = rod_of(extent, self.grab, self.rod.physics) {
                self.rod = rod;
            }
        }
        let first = self.handed.is_none();
        let pivot = self.pivot(extent);
        if first {
            // A swing starts hanging still where the window stands.
            self.motion.advance(&self.rod, pivot, self.now, &[]);
        }
        if passed > 0 || moved {
            // The simulation catches up on a frame's worth of time at most
            // per call, so a long pass is taken in steps; the grab point is
            // carried along them in a straight line.
            let from = self.pivot(self.extent);
            let steps = passed.div_ceil(SWING_STEP_MICROS).max(1);
            for step in 1..=steps {
                let share = step as f64 / steps as f64;
                let along = Point {
                    x: from.x + (pivot.x - from.x) * share,
                    y: from.y + (pivot.y - from.y) * share,
                };
                let at = self.now + Duration::from_micros(passed * step / steps);
                self.motion.advance(&self.rod, along, at, &[]);
            }
        }
        self.now = now;
        self.extent = extent;
        moved || resized
    }

    fn settle(&self, id: u64) -> BentPresentation {
        let mut ahead = self.motion.clone();
        let pivot = self.pivot(self.extent);
        let mut turns = Vec::new();
        let mut elapsed = 0;
        loop {
            turns.push(turn_of(&ahead));
            if !ahead.moving() || elapsed >= SWING_SETTLE_MICROS {
                break;
            }
            elapsed += SWING_STEP_MICROS;
            let at = self.now + Duration::from_micros(elapsed);
            ahead.advance(&self.rod, pivot, at, &[]);
        }
        if !ahead.moving() {
            if let Some(last) = turns.last_mut() {
                *last = 0.0;
            }
        }
        let still = PresentationSample {
            opacity: 1000,
            scale: [1000, 1000],
            translation: [0, 0],
            progress: 0,
        };
        let deform = turned(self.extent, [pivot.x, pivot.y], &turns, SWING_STEP_MICROS);
        let unit = SCENE_UNITS_PER_PIXEL;
        BentPresentation {
            opacity: 1000,
            scale: [1000, 1000],
            pivot: [
                self.extent.x.saturating_mul(unit),
                self.extent.y.saturating_mul(unit),
            ],
            translation: [0, 0],
            track: PresentationTrack {
                id,
                step_micros: u32::try_from(SWING_STEP_MICROS).unwrap_or(MAX_TRACK_STEP_MICROS),
                samples: vec![still; turns.len()],
            },
            standing: deform.as_ref().map(|deform| deform.at(0)),
            deform,
            now: still,
            catch: None,
        }
    }
}

/// How far the window hangs turned from upright, in radians, clockwise on
/// the screen.
fn turn_of(motion: &SwingMotion) -> f64 {
    motion.turns().first().map_or(0.0, |turn| {
        f64::from(*turn) / f64::from(SWING_TURN_STEPS) * TAU
    })
}

/// Builds a 2x2 rigid-rotation lattice padded by `SWING_MARGIN` around `extent`, turning about
/// `pivot` by `turns` spaced `step` µs apart (or `None` if unrotated).
fn turned(extent: Rect, pivot: [f64; 2], turns: &[f64], step: u64) -> Option<Deformation> {
    let unit = f64::from(SCENE_UNITS_PER_PIXEL);
    let frame = Rect {
        x: extent.x.saturating_sub(SWING_MARGIN),
        y: extent.y.saturating_sub(SWING_MARGIN),
        width: extent.width.saturating_add(2 * SWING_MARGIN),
        height: extent.height.saturating_add(2 * SWING_MARGIN),
    };
    let corners = [
        [frame.x, frame.y],
        [frame.right(), frame.y],
        [frame.x, frame.bottom()],
        [frame.right(), frame.bottom()],
    ]
    .map(|[x, y]| [f64::from(x), f64::from(y)]);
    let frames = turns
        .iter()
        .map(|angle| {
            let (sin, cos) = angle.sin_cos();
            DeformationFrame {
                offsets: corners
                    .iter()
                    .map(|corner| {
                        let from = [corner[0] - pivot[0], corner[1] - pivot[1]];
                        let to = [
                            pivot[0] + from[0] * cos - from[1] * sin,
                            pivot[1] + from[0] * sin + from[1] * cos,
                        ];
                        [
                            ((to[0] - corner[0]) * unit).round() as i32,
                            ((to[1] - corner[1]) * unit).round() as i32,
                        ]
                    })
                    .collect(),
                shade: Vec::new(),
            }
        })
        .collect::<Vec<_>>();
    let deform = Deformation {
        lattice: [2, 2],
        frame: [frame.x, frame.y, frame.width, frame.height]
            .map(|length| length.saturating_mul(SCENE_UNITS_PER_PIXEL)),
        smooth: false,
        keeps_input: true,
        step_micros: u32::try_from(step).unwrap_or(MAX_TRACK_STEP_MICROS),
        frames,
    };
    (!deform.is_flat()).then_some(deform)
}

/// Records `window`'s top-left `at` with `pointer_now()` during a drag to compute release throw
/// velocity.
pub(super) fn note_carried(window: u64, at: Point) {
    let now = pointer_now();
    PHYSICS.with(|physics| {
        let physics = &mut *physics.borrow_mut();
        let trail = physics
            .trail
            .get_or_insert_with(|| (window, VecDeque::new()));
        if trail.0 != window {
            *trail = (window, VecDeque::new());
        }
        let samples = &mut trail.1;
        if samples
            .back()
            .is_some_and(|(place, _)| *place == [at.x, at.y])
        {
            return;
        }
        samples.push_back(([at.x, at.y], now));
        while samples
            .front()
            .is_some_and(|(_, then)| now.saturating_duration_since(*then) > THROW_LOOK_BACK * 2)
        {
            samples.pop_front();
        }
    });
}

/// How fast `window` was moving when it was let go of at `now`, in logical
/// pixels per second: over the drag's last moments, and nothing when they
/// are too few or it had stopped.
fn release_velocity(physics: &Physics, window: u64, now: Instant) -> Option<[f64; 2]> {
    let (carried, samples) = physics.trail.as_ref()?;
    if *carried != window {
        return None;
    }
    let (last, last_at) = *samples.back()?;
    if now.saturating_duration_since(last_at) > THROW_STALE {
        return None;
    }
    let (first, first_at) = *samples
        .iter()
        .find(|(_, then)| last_at.saturating_duration_since(*then) <= THROW_LOOK_BACK)?;
    let seconds = last_at.saturating_duration_since(first_at).as_secs_f64();
    if seconds < 0.008 {
        return None;
    }
    Some([
        (last[0] - first[0]) / seconds,
        (last[1] - first[1]) / seconds,
    ])
}

/// How many corners of a rectangle at `origin` of `size` stand outside every
/// one of `areas`.
fn corners_outside(origin: [f64; 2], size: [f64; 2], areas: &[Rect]) -> usize {
    let right = origin[0] + (size[0] - 1.0).max(0.0);
    let bottom = origin[1] + (size[1] - 1.0).max(0.0);
    [
        [origin[0], origin[1]],
        [right, origin[1]],
        [origin[0], bottom],
        [right, bottom],
    ]
    .into_iter()
    .filter(|[x, y]| {
        !areas
            .iter()
            .any(|area| area.contains(Point { x: *x, y: *y }))
    })
    .count()
}

/// Samples the throw trajectory every [`THROW_PATH_MICROS`] with `glide`% drag/friction; bounces
/// off `areas` only when advancing would increase `corners_outside`, allowing free multi-display
/// crossing without yanking overhanging windows back.
fn flight_path(extent: Rect, velocity: [f64; 2], glide: u32, areas: &[Rect]) -> Vec<[f64; 2]> {
    let share = 100.0 / f64::from(glide.max(1));
    let air = THROW_AIR * share;
    let friction = THROW_FRICTION * share;
    let size = [f64::from(extent.width), f64::from(extent.height)];
    let mut place = [f64::from(extent.x), f64::from(extent.y)];
    let mut velocity = velocity;
    let mut path = vec![place];
    let per_point = (THROW_PATH_MICROS as f64 / 1e6 / THROW_SIMULATION_STEP).round() as usize;
    let most_steps = (THROW_LONGEST_MICROS as f64 / 1e6 / THROW_SIMULATION_STEP) as usize;
    let keep = (-air * THROW_SIMULATION_STEP).exp();
    for step in 1..=most_steps {
        velocity = velocity.map(|value| value * keep);
        let speed = velocity[0].hypot(velocity[1]);
        let slowed = friction * THROW_SIMULATION_STEP;
        if speed <= slowed {
            break;
        }
        velocity = velocity.map(|value| value * (speed - slowed) / speed);
        for axis in 0..2 {
            let mut next = place;
            next[axis] += velocity[axis] * THROW_SIMULATION_STEP;
            if corners_outside(next, size, areas) > corners_outside(place, size, areas) {
                velocity[axis] = -velocity[axis] * THROW_RESTITUTION;
            } else {
                place = next;
            }
        }
        if step % per_point == 0 {
            path.push(place);
        }
    }
    if path.last() != Some(&place) {
        path.push(place);
    }
    path
}

/// Launches a glide to the resting position (immediately committed as the window's real position)
/// if throwing is enabled and speed suffices; caller must already have handled edge snaps, tiling,
/// and camera-inset drops.
pub(super) fn throw_window(state: &mut DesktopState, drag: WindowDrag) {
    let now = pointer_now();
    let velocity = PHYSICS.with(|physics| {
        let physics = &mut *physics.borrow_mut();
        let velocity = release_velocity(physics, drag.window, now);
        physics.trail = None;
        velocity
    });
    let Some(fun) = chosen(state).filter(|fun| fun.throw) else {
        return;
    };
    let Some(velocity) = velocity else {
        return;
    };
    let speed = velocity[0].hypot(velocity[1]);
    if !(THROW_LEAST_SPEED..).contains(&speed)
        || window_is_tiled(state, drag.window)
        || is_camera_inset(state, drag.window)
    {
        return;
    }
    let velocity = velocity.map(|value| value * speed.min(THROW_MOST_SPEED) / speed);
    let Some(window) = state.windows.iter().find(|window| {
        window.id == drag.window
            && window.mapped
            && window.presentation.shown
            && !window.presentation.maximized
            && !window.presentation.fullscreen
    }) else {
        return;
    };
    let rectangle = window.rectangle;
    let extent = window_extent(window);
    let areas = shell_outputs(state)
        .into_iter()
        .map(work_area)
        .collect::<Vec<_>>();
    if areas.is_empty() {
        return;
    }
    let path = flight_path(extent, velocity, fun.glide, &areas);
    let Some(rest) = path.last() else {
        return;
    };
    let moved = [
        rest[0].round() as i32 - extent.x,
        rest[1].round() as i32 - extent.y,
    ];
    let landed = placed_within_reach(
        Rect {
            x: rectangle.x.saturating_add(moved[0]),
            y: rectangle.y.saturating_add(moved[1]),
            ..rectangle
        },
        &areas,
    );
    if landed == rectangle {
        return;
    }
    let landed_extent = Rect {
        x: extent.x + landed.x - rectangle.x,
        y: extent.y + landed.y - rectangle.y,
        ..extent
    };
    // The flight ends exactly where the window really stands: on whole
    // pixels, and held within reach.
    let mut path = path;
    if let Some(last) = path.last_mut() {
        *last = [f64::from(landed_extent.x), f64::from(landed_extent.y)];
    }
    if let Some(window) = state
        .windows
        .iter_mut()
        .find(|window| window.id == drag.window)
    {
        window.rectangle = landed;
    }
    PHYSICS.with(|physics| {
        let physics = &mut *physics.borrow_mut();
        let swing = physics
            .swinging
            .iter()
            .position(|swinging| swinging.window == drag.window)
            .map(|index| physics.swinging.remove(index))
            .filter(|_| fun.swing)
            .map(|mut swinging| {
                swinging.advance(extent, now);
                swinging
            });
        let id = physics.track_id();
        let presentation = flight_presentation(id, &path, landed_extent, swing.as_ref());
        physics
            .flights
            .retain(|flight| flight.window != drag.window);
        physics.flights.push(Flight {
            window: drag.window,
            since: now,
            landed,
            path,
            extent: landed_extent,
            presentation,
        });
    });
}

/// Builds track `id` moving along `path` to `extent` while advancing `swing`, which continues
/// settling after landing until upright or the track ends.
fn flight_presentation(
    id: u64,
    path: &[[f64; 2]],
    extent: Rect,
    swing: Option<&Swinging>,
) -> BentPresentation {
    let flying = THROW_PATH_MICROS * (path.len().saturating_sub(1) as u64);
    let at = |elapsed: u64| {
        let along = elapsed as f64 / THROW_PATH_MICROS as f64;
        let index = along.floor() as usize;
        match (path.get(index), path.get(index + 1)) {
            (Some(from), Some(to)) => {
                let share = along - index as f64;
                [
                    from[0] + (to[0] - from[0]) * share,
                    from[1] + (to[1] - from[1]) * share,
                ]
            }
            _ => path
                .last()
                .copied()
                .unwrap_or([f64::from(extent.x), f64::from(extent.y)]),
        }
    };
    let mut turns = Vec::new();
    let mut lasting = flying;
    if let Some(swinging) = swing {
        let lattice_step = THROW_LONGEST_MICROS.div_ceil(MAX_DEFORMATION_FRAMES as u64 - 1);
        let mut motion = swinging.motion.clone();
        let mut elapsed = 0;
        loop {
            turns.push(turn_of(&motion));
            if (elapsed >= flying && !motion.moving()) || elapsed >= THROW_LONGEST_MICROS {
                break;
            }
            // Carried in small steps so the simulation follows the flight's
            // bounces rather than cutting across them.
            for _ in 0..lattice_step.div_ceil(THROW_PATH_MICROS) {
                elapsed += THROW_PATH_MICROS;
                let place = at(elapsed);
                let pivot = Point {
                    x: place[0] + swinging.grab[0],
                    y: place[1] + swinging.grab[1],
                };
                motion.advance(
                    &swinging.rod,
                    pivot,
                    swinging.now + Duration::from_micros(elapsed),
                    &[],
                );
            }
        }
        if !motion.moving() {
            if let Some(last) = turns.last_mut() {
                *last = 0.0;
            }
        }
        lasting = lasting.max(lattice_step * (turns.len().saturating_sub(1) as u64));
        let deform_step = lattice_step;
        let pivot = [
            f64::from(extent.x) + swinging.grab[0],
            f64::from(extent.y) + swinging.grab[1],
        ];
        let deform = turned(extent, pivot, &turns, deform_step).map(|deform| Deformation {
            keeps_input: false,
            ..deform
        });
        return finish_flight(id, extent, lasting, &at, deform);
    }
    finish_flight(id, extent, lasting, &at, None)
}

fn finish_flight(
    id: u64,
    extent: Rect,
    lasting: u64,
    at: &dyn Fn(u64) -> [f64; 2],
    deform: Option<Deformation>,
) -> BentPresentation {
    let unit = f64::from(SCENE_UNITS_PER_PIXEL);
    let step = lasting
        .div_ceil(MAX_TRACK_SAMPLES as u64 - 1)
        .clamp(THROW_PATH_MICROS, u64::from(MAX_TRACK_STEP_MICROS));
    let count = lasting.div_ceil(step) + 1;
    let samples = (0..count)
        .map(|index| {
            let place = at((index * step).min(lasting));
            PresentationSample {
                opacity: 1000,
                scale: [1000, 1000],
                translation: [
                    ((place[0] - f64::from(extent.x)) * unit).round() as i32,
                    ((place[1] - f64::from(extent.y)) * unit).round() as i32,
                ],
                progress: 0,
            }
        })
        .collect::<Vec<_>>();
    let scene = SCENE_UNITS_PER_PIXEL;
    let first = samples[0];
    BentPresentation {
        opacity: 1000,
        scale: [1000, 1000],
        pivot: [
            extent.x.saturating_mul(scene),
            extent.y.saturating_mul(scene),
        ],
        translation: first.translation,
        track: PresentationTrack {
            id,
            step_micros: u32::try_from(step).unwrap_or(MAX_TRACK_STEP_MICROS),
            samples,
        },
        standing: deform.as_ref().map(|deform| deform.at(0)),
        deform,
        now: first,
        catch: Some(
            [extent.x, extent.y, extent.width, extent.height]
                .map(|length| length.saturating_mul(scene)),
        ),
    }
}

/// A press landing at `at`: the window flying under it, the topmost if
/// several, stops where it is drawn and really stands there, and is the
/// window the press lands on.
pub(super) fn catch_flying_window(state: &mut DesktopState, at: Point) -> Option<u64> {
    let now = pointer_now();
    let order = state
        .windows
        .iter()
        .rev()
        .map(|window| window.id)
        .collect::<Vec<_>>();
    let caught = PHYSICS.with(|physics| {
        let physics = &mut *physics.borrow_mut();
        let (index, offset) = order.iter().find_map(|window| {
            let index = physics
                .flights
                .iter()
                .position(|flight| flight.window == *window)?;
            let flight = &physics.flights[index];
            let offset = flight.offset(now.saturating_duration_since(flight.since));
            let drawn = flight.extent;
            let inside = at.x >= f64::from(drawn.x) + offset[0]
                && at.y >= f64::from(drawn.y) + offset[1]
                && at.x < f64::from(drawn.right()) + offset[0]
                && at.y < f64::from(drawn.bottom()) + offset[1];
            inside.then_some((index, offset))
        })?;
        let flight = physics.flights.remove(index);
        Some((flight, offset))
    })?;
    let (flight, offset) = caught;
    let window = state
        .windows
        .iter_mut()
        .find(|window| window.id == flight.window && window.rectangle == flight.landed)?;
    window.rectangle.x = flight.landed.x.saturating_add(offset[0].round() as i32);
    window.rectangle.y = flight.landed.y.saturating_add(offset[1].round() as i32);
    Some(flight.window)
}

#[cfg(test)]
pub(super) fn flying_windows() -> Vec<u64> {
    PHYSICS.with(|physics| {
        physics
            .borrow()
            .flights
            .iter()
            .map(|flight| flight.window)
            .collect()
    })
}
