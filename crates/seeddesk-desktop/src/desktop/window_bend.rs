//! Samples theme deformer lattices sparser than tracks because the broker interpolates between
//! them. When chrome cannot be handed off as a run, `bend_solids` translates solid centers to keep
//! title bars attached.

mod concertina;
mod fabric;
pub(super) use concertina::{
    concertina_missing_chrome, concertina_solid_chrome, discard_concertina, flatten_held_concertina,
};

use super::*;
use seeddesk_core::desktop_protocol::{
    Deformation, DeformationFrame, InputTime, PresentationSample, PresentationTrack,
    MAX_DEFORMATION_FRAMES, MAX_DEFORMATION_SHADE, MAX_TRACK_SAMPLES, MAX_TRACK_STEP_MICROS,
    MIN_TRACK_STEP_MICROS,
};
use seeddesk_ui::appearance::motion::running;
use seeddesk_ui::appearance::theme::motion::{DesktopSwitch, SwitchStyle, Wobble};
use seeddesk_ui::appearance::window_deform::{Context, Deform, Lattice};
use std::f32::consts::PI;

/// How far apart, at the most, a bend's lattices are taken: two frames of a
/// sixty-hertz display, which a fold or a curl changes little across.
pub(super) const BEND_STEP_MICROS: u64 = 20_000;

/// How something is bent at one moment of its way: the deformer, how far
/// it stands from its far end, 0, toward as drawn, 1, and what it is bent
/// toward, relative to its middle.
pub(super) type BentAt = (Deform, f32, Option<[f32; 2]>);

/// Samples `after` over `extent` (`seed` distinguishes creases) from `timing.0` to `timing.1` us,
/// or static at `elapsed` us with no track. Returns `None` if never bent.
pub(super) fn bend(
    extent: Rect,
    seed: u64,
    timing: Option<(u64, u64)>,
    elapsed: u64,
    after: impl Fn(u64) -> Option<BentAt>,
) -> Option<Deformation> {
    let (deform, _, _) = after(elapsed)?;
    if !deform.bends() || extent.width <= 0 || extent.height <= 0 {
        return None;
    }
    let size = [extent.width as f32, extent.height as f32];
    bend_lattices(extent, timing, elapsed, |at| {
        let (deform, shown, toward) = after(at)?;
        Some(deform.lattice(shown, &Context { size, toward, seed }))
    })
}

fn bend_lattices(
    extent: Rect,
    timing: Option<(u64, u64)>,
    elapsed: u64,
    lattice_at: impl Fn(u64) -> Option<Lattice>,
) -> Option<Deformation> {
    let (step, moments) = match timing {
        Some((from, duration)) => {
            let span = duration.saturating_sub(from);
            let steps = span
                .div_ceil(BEND_STEP_MICROS)
                .clamp(1, MAX_DEFORMATION_FRAMES as u64 - 1);
            let step = span.div_ceil(steps).clamp(
                u64::from(MIN_TRACK_STEP_MICROS),
                u64::from(MAX_TRACK_STEP_MICROS),
            );
            let moments = if span == 0 {
                vec![duration]
            } else {
                (0..=steps)
                    .map(|index| (from + index * step).min(duration))
                    .collect()
            };
            (step, moments)
        }
        None => (BEND_STEP_MICROS, vec![elapsed]),
    };
    let lattices = moments
        .into_iter()
        .map(lattice_at)
        .collect::<Option<Vec<_>>>()?;
    deformation(extent, step, &lattices)
}

fn deformation(extent: Rect, step: u64, lattices: &[Lattice]) -> Option<Deformation> {
    let first = lattices.first()?;
    if lattices.iter().all(Lattice::is_flat)
        || lattices.iter().any(|lattice| {
            (lattice.columns, lattice.rows, lattice.smooth)
                != (first.columns, first.rows, first.smooth)
        })
    {
        return None;
    }
    let unit = SCENE_UNITS_PER_PIXEL as f32;
    let shaded = lattices
        .iter()
        .any(|lattice| lattice.shade.iter().any(|shade| *shade != 0.0));
    let frames = lattices
        .iter()
        .map(|lattice| DeformationFrame {
            offsets: lattice
                .offsets
                .iter()
                .map(|offset| offset.map(|value| (value * unit).round() as i32))
                .collect(),
            shade: if shaded {
                lattice
                    .shade
                    .iter()
                    .map(|shade| {
                        (shade * f32::from(MAX_DEFORMATION_SHADE)).round().clamp(
                            -f32::from(MAX_DEFORMATION_SHADE),
                            f32::from(MAX_DEFORMATION_SHADE),
                        ) as i16
                    })
                    .collect()
            } else {
                Vec::new()
            },
        })
        .collect();
    Some(Deformation {
        lattice: [first.columns, first.rows],
        frame: [extent.x, extent.y, extent.width, extent.height]
            .map(|length| length.saturating_mul(SCENE_UNITS_PER_PIXEL)),
        smooth: first.smooth,
        keeps_input: false,
        step_micros: u32::try_from(step).unwrap_or(MAX_TRACK_STEP_MICROS),
        frames,
    })
}

pub(super) fn bend_solids(solids: &mut [SolidSceneElement], from: usize, deform: &Deformation) {
    for solid in solids.iter_mut().skip(from) {
        let rectangle = solid.rectangle;
        let middle = [
            f64::from(rectangle.x) + f64::from(rectangle.width) / 2.0,
            f64::from(rectangle.y) + f64::from(rectangle.height) / 2.0,
        ];
        let (moved, _) = deform.displacement(middle);
        solid.rectangle.x = rectangle.x.saturating_add(moved[0].round() as i32);
        solid.rectangle.y = rectangle.y.saturating_add(moved[1].round() as i32);
    }
}

// Wobble and desktop-switch presentations only apply to windows not in a `shell_motion` transition
// (opening/closing/minimizing), which always takes precedence. Updated per composition via
// `begin_bends` and queried via `bent_presentation`.

const WOBBLE_SIDE: u8 = 5;

/// The longest a wobbling window settles on one track before the desktop
/// looks at it again, and hands it another if it still wobbles.
const WOBBLE_SETTLE_MICROS: u64 = 1_200_000;

/// The most time one look at a wobbling window moves it on by: a desktop
/// that was not asked for a while finds it settled.
const WOBBLE_LONGEST_PASS_MICROS: u64 = 4_000_000;

/// Below this, in logical pixels, a wobble has settled.
const WOBBLE_STILL: f32 = 0.3;

const WOBBLE_STEP_MICROS: u64 = 20_000;
const WOBBLE_SUBSTEP_SECONDS: f32 = 0.002;

#[derive(Clone, Debug, PartialEq)]
pub(super) struct BentPresentation {
    pub(super) opacity: u16,
    pub(super) scale: [u32; 2],
    pub(super) pivot: [i32; 2],
    pub(super) translation: [i32; 2],
    pub(super) track: PresentationTrack,
    pub(super) deform: Option<Deformation>,
    /// How it stands at this composition, for chrome drawn as solids: its
    /// sample and its bend at this moment.
    pub(super) now: PresentationSample,
    pub(super) standing: Option<Deformation>,
    /// Where the desktop takes the pointer from a window flying on its own
    /// (`WindowVisualTransform::catch`).
    pub(super) catch: Option<[i32; 4]>,
}

/// A window wobbling: each lattice point's lag behind where it belongs and
/// how fast it moves, in logical pixels, as they stood when its track was
/// handed over, and that track.
#[derive(Clone, Debug)]
struct Wobbling {
    window: u64,
    offsets: Vec<[f32; 2]>,
    velocities: Vec<[f32; 2]>,
    /// How much each point lags, from 0 where the pointer holds it to 1
    /// farthest away.
    weights: Vec<f32>,
    origin: [i32; 2],
    size: [i32; 2],
    input: Option<InputTime>,
    now: u64,
    age: u64,
    handed: Option<BentPresentation>,
}

#[derive(Clone, Copy, Debug)]
struct SwitchingWindow {
    window: u64,
    leaving: bool,
    track: u64,
    /// Microseconds into the switch its track's first sample stands.
    from: Option<u64>,
}

#[derive(Clone, Debug)]
struct Switching {
    switch: DesktopSwitch,
    /// Whether `switch` is the plain slide a swipe falls back on under a
    /// theme that switches desktops at once, rather than the theme's own.
    fallback: bool,
    since: u64,
    /// How far through the switch it began: 0 for a switch from rest, more
    /// for one a swipe carried part of the way and let go of.
    start: f32,
    /// 1 toward a later desktop, -1 toward an earlier one.
    direction: f32,
    windows: Vec<SwitchingWindow>,
}

/// A desktop switch standing where the fingers of a touchpad swipe hold it,
/// rather than running on its own time.
#[derive(Clone, Debug)]
struct Following {
    switch: DesktopSwitch,
    fallback: bool,
    direction: f32,
    /// How far through the switch the fingers have carried it, 0 to 1.
    progress: f32,
    leaving: Vec<u64>,
    arriving: Vec<u64>,
}

/// The switch a swipe slides desktops with under a theme that has none of
/// its own: the plain slide, quick enough to finish a let-go swipe without
/// keeping the person waiting.
const SWIPE_FALLBACK_SWITCH: DesktopSwitch = DesktopSwitch {
    duration_ms: 220,
    easing: seeddesk_ui::appearance::theme::motion::Easing::Curve(
        seeddesk_ui::appearance::theme::motion::Curve::EaseOutCubic,
    ),
    style: SwitchStyle::Slide,
    shade: 0.0,
};

#[derive(Default)]
struct Bends {
    concertina: Option<Box<concertina::Press>>,
    fabric: Option<Box<fabric::Drape>>,
    wobbling: Vec<Wobbling>,
    switching: Option<Switching>,
    following: Option<Following>,
    presented: Vec<(u64, BentPresentation)>,
    /// The windows leaving with a desktop switch that this composition kept
    /// on the screen.
    kept: Vec<u64>,
    wake: Option<u64>,
    next_track: u64,
}

thread_local! {
    static BENDS: RefCell<Bends> = RefCell::new(Bends {
        // Apart from the tracks `shell_motion` gives out, the particle
        // emitters `particles` names (from `0xC000_0000`), and a predecessor
        // generation's.
        next_track: (u64::from(std::process::id()) << 32) | 0x8000_0000,
        ..Bends::default()
    });
}

impl Bends {
    fn track_id(&mut self) -> u64 {
        self.next_track = self.next_track.wrapping_add(1).max(1);
        self.next_track
    }
}

pub(super) fn start_desktop_switch(
    now: u64,
    from: usize,
    to: usize,
    leaving: &[u64],
    arriving: &[u64],
) {
    let Some(switch) = running(|motion| motion.desktop_switch)
        .filter(|switch| switch.style != SwitchStyle::Unknown)
    else {
        return;
    };
    BENDS.with(|bends| {
        let bends = &mut *bends.borrow_mut();
        let mut windows = Vec::new();
        for (list, leaving) in [(leaving, true), (arriving, false)] {
            for window in list {
                let track = bends.track_id();
                windows.push(SwitchingWindow {
                    window: *window,
                    leaving,
                    track,
                    from: None,
                });
            }
        }
        // A switch a swipe is holding stays held: letting go of it replaces
        // this one with the rest of the swipe's own way.
        bends.switching = Some(Switching {
            switch,
            fallback: false,
            since: now,
            start: 0.0,
            direction: if to > from { 1.0 } else { -1.0 },
            windows,
        });
    });
}

/// The switch a touchpad swipe moves desktops with: the theme's own, or the
/// plain slide under a theme that switches at once. Nothing when the person
/// asked for reduced motion, under which a swipe switches when it is let go.
fn swipe_switch() -> Option<(DesktopSwitch, bool)> {
    running(|motion| {
        Some(
            motion
                .desktop_switch
                .filter(|switch| switch.style != SwitchStyle::Unknown)
                .map_or((SWIPE_FALLBACK_SWITCH, true), |switch| (switch, false)),
        )
    })
}

pub(super) fn desktop_switch_can_follow() -> bool {
    swipe_switch().is_some()
}

/// Updates an interactive touchpad desktop-switch to `progress`. Only the first call of a swipe
/// captures `leaving`/`arriving`; subsequent calls only update progress.
pub(super) fn follow_desktop_switch(
    from: usize,
    to: usize,
    leaving: &[u64],
    arriving: &[u64],
    progress: f32,
) {
    let Some((switch, fallback)) = swipe_switch() else {
        return;
    };
    let progress = if progress.is_nan() {
        0.0
    } else {
        progress.clamp(0.0, 1.0)
    };
    BENDS.with(|bends| {
        let bends = &mut *bends.borrow_mut();
        if let Some(following) = bends.following.as_mut() {
            following.progress = progress;
            return;
        }
        bends.switching = None;
        bends.following = Some(Following {
            switch,
            fallback,
            direction: if to > from { 1.0 } else { -1.0 },
            progress,
            leaving: leaving.to_vec(),
            arriving: arriving.to_vec(),
        });
    });
}

/// Releases a swipe-held switch at `now`: finishes forward if `commit`, or animates back to start
/// otherwise. `still` excludes a window moving across desktops so it stays put.
pub(super) fn release_desktop_switch(now: u64, commit: bool, still: Option<u64>) {
    BENDS.with(|bends| {
        let bends = &mut *bends.borrow_mut();
        let Some(following) = bends.following.take() else {
            return;
        };
        let mut windows = Vec::new();
        // Running back is the same switch the other way round: what was
        // arriving leaves again, and what was leaving comes back.
        let (direction, start, leaving, arriving) = if commit {
            (
                following.direction,
                following.progress,
                &following.leaving,
                &following.arriving,
            )
        } else {
            (
                -following.direction,
                1.0 - following.progress,
                &following.arriving,
                &following.leaving,
            )
        };
        for (list, leaving) in [(leaving, true), (arriving, false)] {
            for window in list.iter().filter(|window| Some(**window) != still) {
                let track = bends.track_id();
                windows.push(SwitchingWindow {
                    window: *window,
                    leaving,
                    track,
                    from: None,
                });
            }
        }
        bends.switching = Some(Switching {
            switch: following.switch,
            fallback: following.fallback,
            since: now,
            start,
            direction,
            windows,
        });
    });
}

/// Keeps `window` out of the desktop switch running now: it goes along with
/// the switch, so it stands still while the rest move.
pub(super) fn keep_out_of_desktop_switch(window: u64) {
    BENDS.with(|bends| {
        if let Some(switching) = bends.borrow_mut().switching.as_mut() {
            switching.windows.retain(|member| member.window != window);
        }
    });
}

/// Advances wobbles and desktop switches to `now` before composition, skipping `moving` windows
/// handled by transitions. Windows leaving in a switch remain shown until it finishes.
pub(super) fn begin_bends(state: &mut DesktopState, now: u64, moving: &BTreeSet<u64>) {
    let input = pointer_source_time();
    let drag = drag_state(state);
    // A window swinging or flying by the person's choice
    // ([`super::window_physics`]) is presented by that rather than wobbling.
    let (physical, physical_wake) = super::window_physics::begin_window_physics(state, moving);
    let wobble = running(|motion| motion.window_drag);
    let outputs = shell_outputs(state);
    let extents = state
        .windows
        .iter()
        .filter(|window| window.mapped)
        .map(|window| (window.id, window_extent(window)))
        .collect::<BTreeMap<_, _>>();
    let rectangles = state
        .windows
        .iter()
        .map(|window| (window.id, window.rectangle))
        .collect::<BTreeMap<_, _>>();
    let holding = BENDS.with(|bends| {
        let bends = &mut *bends.borrow_mut();
        bends.presented.clear();
        bends.wake = physical_wake;
        let mut holding = Vec::new();

        if let Some(switching) = &mut bends.switching {
            let elapsed = now.saturating_sub(switching.since);
            let theme_kept = if switching.fallback {
                running(|_| Some(())).is_some()
            } else {
                running(|motion| motion.desktop_switch).is_some()
            };
            if !theme_kept || switching.switch.transition().done(elapsed) {
                bends.switching = None;
            }
        }
        if bends.following.is_some() && swipe_switch().is_none() {
            bends.following = None;
        }
        let mut switched = Vec::new();
        if let Some(switching) = &mut bends.switching {
            let elapsed = now.saturating_sub(switching.since);
            let transition = switching.switch.transition();
            let start = switching.start;
            for member in &mut switching.windows {
                let Some(extent) = extents.get(&member.window).copied() else {
                    continue;
                };
                if moving.contains(&member.window) {
                    continue;
                }
                let from = *member.from.get_or_insert(elapsed);
                if member.leaving {
                    holding.push(member.window);
                }
                let output = output_of(&outputs, extent);
                let switch = switching.switch;
                let direction = switching.direction;
                let leaving = member.leaving;
                let at = |elapsed: u64| {
                    switch_pose(
                        switch,
                        start + (1.0 - start) * transition.eased(elapsed),
                        direction,
                        leaving,
                        extent,
                        output,
                    )
                };
                switched.push((
                    member.window,
                    presentation_along(
                        extent,
                        member.track,
                        (from, elapsed),
                        transition.duration_micros(),
                        at,
                    ),
                ));
            }
            let left = transition.remaining_micros(elapsed);
            bends.wake = Some(bends.wake.map_or(left, |wake| wake.min(left)));
        }
        // A switch the fingers hold stands where they put it, and moves only
        // when they do, so it asks to be woken for nothing.
        let mut held = Vec::new();
        if let Some(following) = &bends.following {
            for (list, leaving) in [(&following.leaving, true), (&following.arriving, false)] {
                for window in list {
                    let Some(extent) = extents.get(window).copied() else {
                        continue;
                    };
                    if moving.contains(window) {
                        continue;
                    }
                    holding.push(*window);
                    let output = output_of(&outputs, extent);
                    let (switch, progress, direction) =
                        (following.switch, following.progress, following.direction);
                    held.push((*window, extent, move |_: u64| {
                        switch_pose(switch, progress, direction, leaving, extent, output)
                    }));
                }
            }
        }
        for (window, extent, at) in held {
            let track = bends.track_id();
            switched.push((window, presentation_along(extent, track, (0, 0), 0, at)));
        }

        match wobble {
            None => bends.wobbling.clear(),
            Some(wobble) => {
                let dragged = drag
                    .filter(|drag| !moving.contains(&drag.window))
                    .and_then(|drag| Some((drag, *extents.get(&drag.window)?)));
                if let Some((drag, extent)) = dragged {
                    if !bends
                        .wobbling
                        .iter()
                        .any(|wobbling| wobbling.window == drag.window)
                    {
                        // The grab is measured from the window, which stands
                        // below its title bar in the extent.
                        let window = rectangles.get(&drag.window).copied().unwrap_or(extent);
                        let held = [
                            drag.offset_x as f32 + (window.x - extent.x) as f32,
                            drag.offset_y as f32 + (window.y - extent.y) as f32,
                        ];
                        bends
                            .wobbling
                            .push(Wobbling::new(drag, extent, held, input, now));
                    }
                }
                let mut kept = Vec::new();
                for mut wobbling in std::mem::take(&mut bends.wobbling) {
                    let Some(extent) = extents
                        .get(&wobbling.window)
                        .copied()
                        .filter(|_| !moving.contains(&wobbling.window))
                    else {
                        continue;
                    };
                    let held = dragged.is_some_and(|(drag, _)| drag.window == wobbling.window);
                    let changed = wobbling.advance(wobble, extent, held, input, now);
                    let run_out = wobbling
                        .handed
                        .as_ref()
                        .is_some_and(|handed| wobbling.age >= handed.track.duration_micros())
                        && !wobbling.still();
                    if wobbling.handed.is_none() || changed || run_out {
                        let id = bends.track_id();
                        // During active drag (`held && changed`), only predict `3 *
                        // WOBBLE_STEP_MICROS` since new pointer samples replace it; on the first
                        // pause, schedule the full `WOBBLE_SETTLE_MICROS` tail from current spring
                        // state.
                        let horizon = if held && changed {
                            3 * WOBBLE_STEP_MICROS
                        } else {
                            WOBBLE_SETTLE_MICROS
                        };
                        wobbling.handed = None;
                        wobbling.handed = Some(wobbling.settle(wobble, id, horizon));
                        wobbling.age = 0;
                    }
                    let duration = wobbling
                        .handed
                        .as_ref()
                        .map_or(0, |handed| handed.track.duration_micros());
                    let settled = wobbling.age >= duration && wobbling.still();
                    if settled && !held {
                        continue;
                    }
                    // Settled under a held pointer, it waits for the next
                    // move without asking to be woken.
                    if !settled {
                        let left = duration
                            .saturating_sub(wobbling.age)
                            .max(MIN_DESKTOP_WAKE_MICROS);
                        bends.wake = Some(bends.wake.map_or(left, |wake| wake.min(left)));
                    }
                    kept.push(wobbling);
                }
                bends.wobbling = kept;
            }
        }
        for wobbling in &bends.wobbling {
            // Only a window actually bent is presented: a track bending
            // nothing would take its input for no reason.
            let Some(handed) = wobbling.handed.as_ref().filter(|handed| {
                handed.deform.is_some()
                    && !(wobbling.age >= handed.track.duration_micros() && wobbling.still())
            }) else {
                continue;
            };
            if !switched
                .iter()
                .chain(&physical)
                .any(|(window, _)| *window == wobbling.window)
            {
                bends.presented.push((wobbling.window, handed.clone()));
            }
        }
        bends.presented.extend(
            physical
                .into_iter()
                .filter(|(window, _)| !switched.iter().any(|(switching, _)| switching == window)),
        );
        bends.presented.extend(switched);
        fabric::compose(bends, state, moving);
        concertina::compose(bends, state, moving);
        bends.kept.clone_from(&holding);
        holding
    });
    for window in holding {
        if let Some(window) = state
            .windows
            .iter_mut()
            .find(|candidate| candidate.id == window)
        {
            window.presentation.shown = true;
        }
    }
}

/// The windows leaving with a desktop switch that the last composition kept
/// on the screen, and that the broker so still shows: between compositions
/// the desktop's own settling has already put them away with their desktop.
pub(super) fn windows_kept_by_desktop_switch() -> BTreeSet<u64> {
    BENDS.with(|bends| bends.borrow().kept.iter().copied().collect())
}

pub(super) fn bent_presentation(window: u64) -> Option<BentPresentation> {
    BENDS.with(|bends| {
        bends
            .borrow()
            .presented
            .iter()
            .find(|(id, _)| *id == window)
            .map(|(_, presentation)| presentation.clone())
    })
}

pub(super) fn bent_windows() -> Vec<(u64, BentPresentation)> {
    BENDS.with(|bends| bends.borrow().presented.clone())
}

/// Active window bend or desktop-switch motion descriptor for retained scene
/// engine-evaluated track emission.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum RetainedBendKind {
    Wobble {
        stiffness: f32,
        damping: f32,
        lag: [f32; 2],
        velocity: [f32; 2],
        settled: bool,
    },
    DesktopSwitch {
        style: SwitchStyle,
        direction: f32,
        leaving: bool,
        since_micros: u64,
        duration_micros: u64,
        start_progress: f32,
        interactive_progress: Option<f32>,
    },
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct RetainedWindowBend {
    pub(super) window: u64,
    pub(super) kind: RetainedBendKind,
}

pub(super) fn retained_bends_snapshot() -> Vec<RetainedWindowBend> {
    let wobble_cfg = running(|motion| motion.window_drag);
    BENDS.with(|bends| {
        let bends = bends.borrow();
        let mut out = Vec::new();
        if let Some(switching) = &bends.switching {
            let duration_micros = switching.switch.transition().duration_micros();
            for member in &switching.windows {
                out.push(RetainedWindowBend {
                    window: member.window,
                    kind: RetainedBendKind::DesktopSwitch {
                        style: switching.switch.style,
                        direction: switching.direction,
                        leaving: member.leaving,
                        since_micros: switching.since,
                        duration_micros,
                        start_progress: switching.start,
                        interactive_progress: None,
                    },
                });
            }
        }
        if let Some(following) = &bends.following {
            for (list, leaving) in [(&following.leaving, true), (&following.arriving, false)] {
                for &window in list {
                    out.push(RetainedWindowBend {
                        window,
                        kind: RetainedBendKind::DesktopSwitch {
                            style: following.switch.style,
                            direction: following.direction,
                            leaving,
                            since_micros: 0,
                            duration_micros: 0,
                            start_progress: following.progress,
                            interactive_progress: Some(following.progress),
                        },
                    });
                }
            }
        }
        if let Some(cfg) = wobble_cfg {
            let frequency = 1.2 + 3.3 * cfg.stiffness;
            let ratio = 0.06 + 0.6 * cfg.damping;
            let stiffness = (2.0 * PI * frequency).powi(2);
            let damping = 2.0 * ratio * stiffness.sqrt();
            for wobbling in &bends.wobbling {
                if out.iter().any(|entry| entry.window == wobbling.window) {
                    continue;
                }
                let mut peak_lag = [0.0_f32; 2];
                let mut peak_vel = [0.0_f32; 2];
                let mut peak_mag = 0.0_f32;
                for (offset, vel) in wobbling.offsets.iter().zip(&wobbling.velocities) {
                    let mag = offset[0].hypot(offset[1]);
                    if mag > peak_mag {
                        peak_mag = mag;
                        peak_lag = *offset;
                        peak_vel = *vel;
                    }
                }
                out.push(RetainedWindowBend {
                    window: wobbling.window,
                    kind: RetainedBendKind::Wobble {
                        stiffness,
                        damping,
                        lag: peak_lag,
                        velocity: peak_vel,
                        settled: wobbling.still(),
                    },
                });
            }
        }
        out
    })
}

/// Only the broker may move this window's chrome through its sheet.
/// It can withdraw the presentation when a new buffer becomes private.
pub(super) fn uses_fabric(window: u64) -> bool {
    BENDS.with(|bends| {
        bends
            .borrow()
            .fabric
            .as_ref()
            .is_some_and(|drape| drape.window == window)
    })
}

/// Forget both ends of the current fabric track when the composition
/// itself discovers a private overlay. Repaint only if it actually bent.
pub(super) fn discard_fabric() -> bool {
    BENDS.with(|bends| {
        let mut bends = bends.borrow_mut();
        let Some(drape) = bends.fabric.take() else {
            return false;
        };
        let before = bends.presented.len();
        bends
            .presented
            .retain(|(window, _)| *window != drape.window);
        bends.presented.len() != before
    })
}

/// [`discard_fabric`] when the draped window is one `reaches` names: one
/// standing where a window showing a card or a private field is.
pub(super) fn discard_fabric_where(reaches: impl FnOnce(u64) -> bool) -> bool {
    let draped = BENDS.with(|bends| bends.borrow().fabric.as_ref().map(|drape| drape.window));
    draped.is_some_and(reaches) && discard_fabric()
}

pub(super) fn bends_wake() -> Option<u64> {
    BENDS.with(|bends| {
        let bends = bends.borrow();
        match (
            bends.wake,
            bends.fabric.as_deref().and_then(fabric::Drape::wake),
        ) {
            (Some(one), Some(other)) => Some(one.min(other)),
            (one, other) => one.or(other),
        }
    })
}

/// Samples `at` along `track` over `extent` for a way of length `duration`, starting `from` us into
/// the way and currently at `elapsed` us.
fn presentation_along(
    extent: Rect,
    track: u64,
    (from, elapsed): (u64, u64),
    duration: u64,
    at: impl Fn(u64) -> (PresentationSample, Option<Lattice>),
) -> BentPresentation {
    let span = duration.saturating_sub(from);
    let steps = span
        .div_ceil(u64::from(TRACK_STEP_MICROS))
        .clamp(1, MAX_TRACK_SAMPLES as u64 - 1);
    let step = span.div_ceil(steps).clamp(
        u64::from(MIN_TRACK_STEP_MICROS),
        u64::from(MAX_TRACK_STEP_MICROS),
    );
    let samples = if span == 0 {
        vec![at(duration).0]
    } else {
        (0..=steps)
            .map(|index| at((from + index * step).min(duration)).0)
            .collect()
    };
    let deform = bend_lattices(extent, Some((from, duration)), from, |elapsed| {
        at(elapsed).1
    });
    let now = at(elapsed.min(duration)).0;
    let unit = SCENE_UNITS_PER_PIXEL;
    BentPresentation {
        opacity: now.opacity,
        scale: now.scale,
        pivot: [
            extent
                .x
                .saturating_add(extent.width / 2)
                .saturating_mul(unit),
            extent
                .y
                .saturating_add(extent.height / 2)
                .saturating_mul(unit),
        ],
        translation: now.translation,
        track: PresentationTrack {
            id: track,
            step_micros: u32::try_from(step).unwrap_or(MAX_TRACK_STEP_MICROS),
            samples,
        },
        standing: deform
            .as_ref()
            .map(|deform| deform.at(elapsed.saturating_sub(from))),
        deform,
        now,
        catch: None,
    }
}

/// The output a window standing over `extent` belongs to: the one holding
/// its middle, or the first.
fn output_of(outputs: &[ShellOutput], extent: Rect) -> Rect {
    let middle = Point {
        x: f64::from(extent.x) + f64::from(extent.width) / 2.0,
        y: f64::from(extent.y) + f64::from(extent.height) / 2.0,
    };
    outputs
        .iter()
        .find(|output| output.rectangle.contains(middle))
        .or_else(|| outputs.first())
        .map_or(extent, |output| output.rectangle)
}

fn switch_pose(
    switch: DesktopSwitch,
    eased: f32,
    direction: f32,
    leaving: bool,
    extent: Rect,
    output: Rect,
) -> (PresentationSample, Option<Lattice>) {
    let unit = SCENE_UNITS_PER_PIXEL as f32;
    // How far from standing on its own desktop: 0 standing, 1 gone.
    let away = if leaving { eased } else { 1.0 - eased };
    // Which way it goes: a leaving window goes against the direction, one
    // arriving comes from along it.
    let side = if leaving { -direction } else { direction };
    let still = PresentationSample {
        opacity: 1000,
        scale: [1000, 1000],
        translation: [0, 0],
        progress: 0,
    };
    let width = output.width.max(1) as f32;
    let height = output.height.max(1) as f32;
    let middle = [
        output.x as f32 + width / 2.0,
        output.y as f32 + height / 2.0,
    ];
    let size = [extent.width.max(1) as f32, extent.height.max(1) as f32];
    let lattice = |place: &dyn Fn([f32; 2]) -> ([f32; 2], f32)| {
        // A cube's projection is linear down each column. Spend its points
        // across the face, and keep straight edges: smooth interpolation of
        // displacements folds the ends of a nearly edge-on face back over it.
        let (columns, rows, smooth) = match switch.style {
            SwitchStyle::Cube => (9_u8, 2_u8, false),
            SwitchStyle::Triptych => (9_u8, 3_u8, false),
            _ => (5, 5, true),
        };
        let count = usize::from(columns) * usize::from(rows);
        let mut offsets = Vec::with_capacity(count);
        let mut shade = Vec::with_capacity(count);
        for row in 0..rows {
            for column in 0..columns {
                let rest = [
                    extent.x as f32 + size[0] * f32::from(column) / f32::from(columns - 1),
                    extent.y as f32 + size[1] * f32::from(row) / f32::from(rows - 1),
                ];
                let (at, shaded) = place(rest);
                offsets.push([at[0] - rest[0], at[1] - rest[1]]);
                shade.push(shaded.clamp(-1.0, 1.0));
            }
        }
        Lattice {
            columns,
            rows,
            smooth,
            offsets,
            shade,
        }
    };
    match switch.style {
        SwitchStyle::Slide | SwitchStyle::Unknown => (
            PresentationSample {
                translation: [(side * away * (width + 32.0) * unit).round() as i32, 0],
                ..still
            },
            None,
        ),
        SwitchStyle::Cube => {
            // The two desktops stand on neighbouring faces of a cube whose
            // middle is half a screen behind it, which turns a quarter turn
            // and stands back a little at the middle of the turn.
            let angle = side * away * PI / 2.0;
            let (sin, cos) = angle.sin_cos();
            let eye = 2.0 * width;
            let back = width * 0.3 * (PI * eased).sin();
            // The eye crosses the face's plane before the quarter turn
            // ends. Project the vector from the cube's centre to the eye
            // onto the outward normal and compare it to the half-width.
            let half = width / 2.0;
            let visible = (eye + half + back) * cos > half;
            let place = |rest: [f32; 2]| {
                // Opacity and geometry are sampled at different times.
                // Collapse the hidden face onto the shared edge so even
                // the interpolated meshes can never show a mirrored strip.
                let across = if visible {
                    rest[0] - middle[0]
                } else {
                    -side * half
                };
                let turned = across * cos + half * sin;
                let depth = across * sin - half * cos + half + back;
                let seen = eye / (eye + depth).max(eye * 0.05);
                (
                    [
                        middle[0] + turned * seen,
                        middle[1] + (rest[1] - middle[1]) * seen,
                    ],
                    switch.shade * (1.0 - cos) * 0.8,
                )
            };
            let face = PresentationSample {
                opacity: if visible { 1000 } else { 0 },
                ..still
            };
            (face, Some(lattice(&place)))
        }
        SwitchStyle::Warp => {
            let reach = (width / 2.0).hypot(height / 2.0);
            let place = |rest: [f32; 2]| {
                let from = [rest[0] - middle[0], rest[1] - middle[1]];
                let distance = from[0].hypot(from[1]) / reach;
                let stretch = if leaving {
                    1.0 + 2.4 * away * away * (0.3 + distance)
                } else {
                    (1.0 - away).max(0.02) * (1.0 + 1.5 * away * distance)
                };
                (
                    [middle[0] + from[0] * stretch, middle[1] + from[1] * stretch],
                    -switch.shade * away * 0.8,
                )
            };
            (
                PresentationSample {
                    opacity: ((1.0 - away * away) * 1000.0).round().clamp(0.0, 1000.0) as u16,
                    ..still
                },
                Some(lattice(&place)),
            )
        }
        SwitchStyle::Triptych => {
            // Hinged altarpiece doors: outgoing swings out on its outer hinge with a lancet crown;
            // incoming glides forward from the opposite hinge.
            let half = width / 2.0;
            let eye = 1.85 * width;
            let hinge_x = if leaving {
                middle[0] + side * half
            } else {
                middle[0] - side * half
            };
            let max_turn = if leaving { 0.44 * PI } else { 0.34 * PI };
            let angle = if leaving {
                -side * away * max_turn
            } else {
                side * away * max_turn
            };
            let (sin, cos) = angle.sin_cos();
            let pull_back = if leaving {
                width * 0.14 * away
            } else {
                width * 0.30 * away
            };
            let place = |rest: [f32; 2]| {
                let dx = rest[0] - hinge_x;
                let turned_x = hinge_x + dx * cos;
                let door_depth = dx * sin;
                let u_norm = ((rest[0] - output.x as f32) / width).clamp(0.0, 1.0);
                let arch = 1.0 - (2.0 * u_norm - 1.0).powi(2);
                let v_top = (1.0 - (rest[1] - output.y as f32) / height).clamp(0.0, 1.0);
                let crown_lift = height * 0.045 * away * arch * v_top;
                let depth = door_depth.abs() + pull_back;
                let seen = eye / (eye + depth).max(eye * 0.12);
                let x = middle[0] + (turned_x - middle[0]) * seen;
                let y = middle[1] + ((rest[1] - crown_lift) - middle[1]) * seen;
                let chiaroscuro = switch.shade * (1.0 - cos) * 0.85;
                ([x, y], chiaroscuro)
            };
            let opacity = if leaving {
                (1.0 - away * away * away) * 1000.0
            } else {
                (1.0 - away * away) * 1000.0
            };
            (
                PresentationSample {
                    opacity: opacity.round().clamp(0.0, 1000.0) as u16,
                    ..still
                },
                Some(lattice(&place)),
            )
        }
    }
}

impl Wobbling {
    /// A wobble of the window `drag` carries, standing over `extent`, held
    /// at `held`, in logical pixels from the extent's top left.
    fn new(
        drag: WindowDrag,
        extent: Rect,
        held: [f32; 2],
        input: Option<InputTime>,
        now: u64,
    ) -> Self {
        let side = usize::from(WOBBLE_SIDE);
        let points = (0..side * side)
            .map(|index| {
                [
                    extent.width as f32 * (index % side) as f32 / (side - 1) as f32,
                    extent.height as f32 * (index / side) as f32 / (side - 1) as f32,
                ]
            })
            .collect::<Vec<_>>();
        let distances = points
            .iter()
            .map(|point| (point[0] - held[0]).hypot(point[1] - held[1]))
            .collect::<Vec<_>>();
        let farthest = distances.iter().copied().fold(1.0_f32, f32::max);
        Self {
            window: drag.window,
            offsets: vec![[0.0, 0.0]; side * side],
            velocities: vec![[0.0, 0.0]; side * side],
            weights: distances
                .iter()
                .map(|distance| distance / farthest)
                .collect(),
            origin: [extent.x, extent.y],
            size: [extent.width, extent.height],
            input,
            now,
            age: 0,
            handed: None,
        }
    }

    /// Brings the wobble up to the clocks `input` and `now`, the time each
    /// says passed moving it on along its track, and lags it behind any
    /// move of its window since: whether that move changed it.
    fn advance(
        &mut self,
        wobble: Wobble,
        extent: Rect,
        held: bool,
        input: Option<InputTime>,
        now: u64,
    ) -> bool {
        let by_input = match (input, self.input) {
            (Some(input), Some(before)) => input.elapsed_since(before).map_or(0, |elapsed| {
                u64::try_from(elapsed.as_micros()).unwrap_or(u64::MAX)
            }),
            _ => 0,
        };
        let passed = by_input
            .max(now.saturating_sub(self.now))
            .min(WOBBLE_LONGEST_PASS_MICROS);
        if input.is_some() {
            self.input = input;
        }
        self.now = now;
        if passed > 0 {
            self.simulate(wobble, passed);
            self.age = self.age.saturating_add(passed);
        }
        let moved = [extent.x - self.origin[0], extent.y - self.origin[1]];
        let resized = [extent.width, extent.height] != self.size;
        self.origin = [extent.x, extent.y];
        self.size = [extent.width, extent.height];
        if resized {
            self.offsets.fill([0.0, 0.0]);
            self.velocities.fill([0.0, 0.0]);
            return true;
        }
        if moved == [0, 0] || !held {
            return false;
        }
        for (offset, weight) in self.offsets.iter_mut().zip(&self.weights) {
            for axis in 0..2 {
                offset[axis] =
                    (offset[axis] - moved[axis] as f32 * weight).clamp(-wobble.reach, wobble.reach);
            }
        }
        true
    }

    fn simulate(&mut self, wobble: Wobble, micros: u64) {
        let seconds = micros as f32 / 1_000_000.0;
        let steps = (seconds / WOBBLE_SUBSTEP_SECONDS).ceil().max(1.0) as u32;
        let dt = seconds / steps as f32;
        let frequency = 1.2 + 3.3 * wobble.stiffness;
        let ratio = 0.06 + 0.6 * wobble.damping;
        for ((offset, velocity), weight) in self
            .offsets
            .iter_mut()
            .zip(&mut self.velocities)
            .zip(&self.weights)
        {
            // Farther parts swing a little slower, like jelly.
            let stiffness = (2.0 * PI * frequency).powi(2) * (1.0 - 0.3 * weight);
            let damping = 2.0 * ratio * stiffness.sqrt();
            for _ in 0..steps {
                for axis in 0..2 {
                    let pull = -stiffness * offset[axis] - damping * velocity[axis];
                    velocity[axis] += pull * dt;
                    offset[axis] += velocity[axis] * dt;
                }
            }
        }
    }

    fn still(&self) -> bool {
        self.offsets
            .iter()
            .flatten()
            .all(|value| value.abs() < WOBBLE_STILL)
            && self
                .velocities
                .iter()
                .flatten()
                .all(|value| value.abs() < 5.0)
    }

    fn settle(&self, wobble: Wobble, id: u64, horizon: u64) -> BentPresentation {
        let mut ahead = self.clone();
        let mut lattices = Vec::new();
        let mut elapsed = 0;
        loop {
            lattices.push(ahead.lattice());
            if ahead.still() || elapsed >= horizon {
                break;
            }
            ahead.simulate(wobble, WOBBLE_STEP_MICROS);
            elapsed += WOBBLE_STEP_MICROS;
        }
        if ahead.still() {
            if let Some(last) = lattices.last_mut() {
                last.offsets.fill([0.0, 0.0]);
            }
        }
        let extent = Rect {
            x: self.origin[0],
            y: self.origin[1],
            width: self.size[0],
            height: self.size[1],
        };
        let still = PresentationSample {
            opacity: 1000,
            scale: [1000, 1000],
            translation: [0, 0],
            progress: 0,
        };
        let deform = deformation(extent, WOBBLE_STEP_MICROS, &lattices).map(|deform| Deformation {
            keeps_input: true,
            ..deform
        });
        let unit = SCENE_UNITS_PER_PIXEL;
        BentPresentation {
            opacity: 1000,
            scale: [1000, 1000],
            pivot: [extent.x.saturating_mul(unit), extent.y.saturating_mul(unit)],
            translation: [0, 0],
            track: PresentationTrack {
                id,
                step_micros: u32::try_from(WOBBLE_STEP_MICROS).unwrap_or(MAX_TRACK_STEP_MICROS),
                samples: vec![still; lattices.len()],
            },
            standing: deform.as_ref().map(|deform| deform.at(0)),
            deform,
            now: still,
            catch: None,
        }
    }

    fn lattice(&self) -> Lattice {
        Lattice {
            columns: WOBBLE_SIDE,
            rows: WOBBLE_SIDE,
            smooth: true,
            offsets: self.offsets.clone(),
            shade: vec![0.0; self.offsets.len()],
        }
    }
}
