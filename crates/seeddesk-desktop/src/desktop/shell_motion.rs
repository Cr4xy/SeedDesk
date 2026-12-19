//! Transitions run solely on summed broker wake-up deltas (`advance_motion`, never wall clock) and
//! hand sampled `PresentationTrack`s to the broker for refresh-rate interpolation, preserving track
//! IDs so windows inherit launch-frame openings and dropping state across reloads.
//! Surfaces cache in `scene_presentations` textures between min-alpha markers (`present_surface`,
//! `begin_run`/`end_run`) or fall back under `UnpresentedScope`/`ClippedSkinScope` at `SceneRungs`'
//! moving rung and request frame redraws when textures run out; window effects share
//! `end_chrome_run` and `push_window_flourishes`.

use super::window_bend::{self, BentAt};
use super::*;
use crate::scene_primitives::builders::window_transform;
use seeddesk_core::desktop_protocol::Deformation;
use seeddesk_core::desktop_protocol::{
    PresentationSample, PresentationTrack, ScenePresentation, WindowEffect, WindowPresentation,
    WindowVisualTransform, MAX_TRACK_SAMPLES, MAX_TRACK_STEP_MICROS, MAX_WINDOW_EFFECT_TIME_MS,
    MIN_TRACK_STEP_MICROS, WINDOW_EFFECT_MORE_PARAMETER_COUNT, WINDOW_EFFECT_PARAMETER_COUNT,
};
use seeddesk_ui::appearance::motion::{frame_micros, running, Faces};
use seeddesk_ui::appearance::skin;
use seeddesk_ui::appearance::theme::motion::{
    Curve, Easing, Flourish, Morph, MorphAt, Presented, Reveal, Transition,
};
use seeddesk_ui::appearance::theme::Color as ThemeColor;
use seeddesk_ui::appearance::window_effect::{self, Effect, Moment};
use std::collections::{BTreeMap, BTreeSet};
use std::rc::Rc;

mod reactions;
pub(super) use reactions::*;

/// How long a closing window stays held after its transition while waiting for the app to close it
/// or keep it (e.g. unsaved work).
pub(super) const CLOSE_HOLD_MICROS: u64 = 500_000;

/// Max sample spacing for a `PresentationTrack`; the broker interpolates every refresh between
/// samples so curves stay well within 1 px, capping a window transition's longest track at 76
/// samples.
pub(super) const TRACK_STEP_MICROS: u32 = 8_000;

/// How often what the shell draws afresh with a moving window — a line of
/// light — is drawn again: as often as the broker can be asked, so
/// it keeps up with the window the broker moves at every refresh.
pub(super) const FLOURISH_FRAME_MICROS: u64 = MIN_DESKTOP_WAKE_MICROS;

/// Time on the motion clock after which every transition a theme can declare
/// has run: reading a theme refuses a longer one.
#[cfg(test)]
pub(super) const SETTLED_TRANSITIONS_MICROS: u64 =
    seeddesk_ui::appearance::theme::motion::MAX_DURATION_MS as u64 * 1_000;

/// The shell surfaces that open and close: each menu and pop-up, by the
/// display it stands on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ShellSurface {
    StartMenu(usize),
    WindowList(usize),
    WindowMenu(usize),
    TrayMenu(usize),
    DesktopMenu(usize),
    BarMenu(usize),
    StatusMenu(usize),
    Calendar(usize),
}

fn open_shell_surfaces(state: &DesktopState) -> Vec<ShellSurface> {
    let generation = generation_state(state);
    [
        open_menu_output(state).map(|(index, _)| ShellSurface::StartMenu(index)),
        open_window_list(state).map(|(index, _)| ShellSurface::WindowList(index)),
        open_window_menu(state).map(|(index, _)| ShellSurface::WindowMenu(index)),
        open_tray_menu(state).map(|(index, _)| ShellSurface::TrayMenu(index)),
        open_desktop_menu(state).map(|(index, _)| ShellSurface::DesktopMenu(index)),
        open_bar_menu(state).map(|(index, _)| ShellSurface::BarMenu(index)),
        open_status_menu(state).map(|(index, _)| ShellSurface::StatusMenu(index)),
        calendar_output(state)
            .filter(|_| generation.calendar.is_some())
            .map(|(index, _)| ShellSurface::Calendar(index)),
    ]
    .into_iter()
    .flatten()
    .collect()
}

/// How a surface is drawn again: what composing it pushed, pushed once more,
/// at the rung the composition drawing it now asks for.
type Redraw = Rc<dyn Fn(&mut SceneLayers<'_>, SceneDetail)>;

/// Which track a transition is handed to the broker on, and where along its
/// way that track's first sample was taken. Nothing until it is first handed
/// over.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct TrackStart {
    id: u64,
    /// Microseconds into the transition.
    from: u64,
}

struct OpenSurface {
    surface: ShellSurface,
    since: u64,
    redraw: Option<Redraw>,
    track: TrackStart,
}

struct LeavingSurface {
    since: u64,
    reveal: Reveal,
    redraw: Redraw,
    track: TrackStart,
}

struct Arriving {
    key: notifications::NotificationKey,
    since: u64,
    track: TrackStart,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum WindowMove {
    Opening(Reveal),
    /// Closing, by the person's own ask. `asked` is when the close request
    /// went to its program, once the transition has run.
    Closing {
        reveal: Reveal,
        asked: Option<u64>,
    },
    /// toward is the button centre relative to the window centre, in logical pixels.
    Minimising {
        reveal: Reveal,
        toward: [f32; 2],
    },
    /// Coming back from its button on the bar by `reveal`, whose far end
    /// stands at that button.
    Unminimising {
        reveal: Reveal,
        toward: [f32; 2],
    },
    Morphing(Morphed),
}

/// Morphing resize state: the app is asked to resize immediately but keeps drawing its old size
/// until it catches up.
/// Growing axes hold the window at its own size behind a widening crop from its old rect
/// (`window_effect::morph_source`); shrinking axes stretch old onto new until redraw.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Morphed {
    morph: Morph,
    from: Rect,
    from_presentation: WindowPresentation,
    to: Rect,
    to_presentation: WindowPresentation,
    /// How far into its way the window's program first showed it at a size
    /// other than the one it stood at ([`window_redrawn`]); nothing while it
    /// has not.
    redrawn: Option<u64>,
}

/// The longest a morph goes on holding past its theme's own hold, while the
/// window's program has not yet drawn it at its new size: a program slower
/// than that is shown travelling anyway rather than holding the desktop up.
const MOST_REDRAW_WAIT_MICROS: u64 = 300_000;

impl Morphed {
    fn transition(self) -> Transition {
        let whole = self.hold_micros() + self.morph.transition().duration_micros();
        Transition {
            duration_ms: u32::try_from(whole.div_ceil(1_000)).unwrap_or(u32::MAX),
            easing: Easing::Curve(Curve::Linear),
        }
    }

    /// Hold duration: theme hold extended until the app redraws at the new size (so travel does not
    /// cut the old picture short), capped at `MOST_REDRAW_WAIT_MICROS` past theme hold.
    /// While `redrawn` is `None`, assumes the full `MOST_REDRAW_WAIT_MICROS` wait.
    fn hold_micros(self) -> u64 {
        let hold = self.morph.hold_micros();
        let waited = self
            .redrawn
            .map_or(MOST_REDRAW_WAIT_MICROS, |at| at.saturating_sub(hold));
        hold + waited.min(MOST_REDRAW_WAIT_MICROS)
    }

    /// Where it stands `elapsed` into its way ([`Morph::at`]): through its
    /// theme's hold as the theme says, then at its pose's far end while it
    /// waits for its program, then travelling.
    fn at(self, elapsed: u64) -> MorphAt {
        let theme = self.morph.hold_micros();
        let hold = self.hold_micros();
        if elapsed < theme {
            return self.morph.at(elapsed);
        }
        if elapsed < hold {
            return MorphAt {
                holding: true,
                shown: 0.0,
                travelled: [0.0, 0.0],
            };
        }
        self.morph.at(elapsed - (hold - theme))
    }

    fn done(self, elapsed: u64) -> bool {
        elapsed >= self.hold_micros() + self.morph.transition().duration_micros()
    }

    fn presented(self, elapsed: u64) -> Presented {
        let at = self.at(elapsed);
        let pose = self.morph.pose().at(at.shown);
        let anchor = pose.anchor;
        let pivot = anchored(self.to, anchor);
        let (from_content, to_content) = self.contents();
        let mut scale = [1.0; 2];
        let mut offset = [0.0; 2];
        for axis in 0..2 {
            let ([from_at, from_length], [to_at, to_length]) =
                (span(self.from, axis), span(self.to, axis));
            let along = at.travelled[axis];
            let start = from_at + (to_at - from_at) * along;
            let length = from_length + (to_length - from_length) * along;
            let middle = start + length * anchor[axis];
            if from_length <= to_length {
                // At its own size, its content where the content stands on
                // its way.
                let content = span(from_content, axis)[0]
                    + (span(to_content, axis)[0] - span(from_content, axis)[0]) * along;
                let moved = content - span(to_content, axis)[0];
                scale[axis] = pose.scale[axis];
                offset[axis] = middle - pivot[axis]
                    + (pivot[axis] + moved - middle) * pose.scale[axis]
                    + pose.offset[axis];
            } else {
                scale[axis] = length / to_length.max(1.0) * pose.scale[axis];
                offset[axis] = middle - pivot[axis] + pose.offset[axis];
            }
        }
        Presented {
            opacity: pose.opacity,
            scale,
            offset,
            anchor,
        }
    }

    /// Returns [left, top, right, bottom] in logical pixels.
    fn seen(self, elapsed: u64) -> [f32; 4] {
        let at = self.at(elapsed);
        let pose = self.morph.pose().at(at.shown);
        let mut seen = [0.0; 4];
        for axis in 0..2 {
            let ([from_at, from_length], [to_at, to_length]) =
                (span(self.from, axis), span(self.to, axis));
            let along = at.travelled[axis];
            let start = from_at + (to_at - from_at) * along;
            let length = from_length + (to_length - from_length) * along;
            let middle = start + length * pose.anchor[axis];
            let place =
                |value: f32| middle + (value - middle) * pose.scale[axis] + pose.offset[axis];
            seen[axis] = place(start);
            seen[axis + 2] = place(start + length);
        }
        seen
    }

    /// How far the window's frame reaches where the way begins, from its top
    /// left (0) to its right and bottom (1): the place it stood, along an
    /// axis it grows on; all of it along one it shrinks on.
    fn reach(self) -> [f32; 2] {
        let (from_content, to_content) = self.contents();
        [0, 1].map(|axis| {
            let ([from_at, from_length], [to_at, to_length]) =
                (span(self.from, axis), span(self.to, axis));
            if from_length > to_length {
                return 1.0;
            }
            let frame_at = span(from_content, axis)[0] - (span(to_content, axis)[0] - to_at);
            (from_at + from_length - frame_at) / to_length.max(1.0)
        })
    }

    /// Where the window's program draws, as it stood and as it stands.
    fn contents(self) -> (Rect, Rect) {
        (
            self.from_presentation.frame.inset(self.from),
            self.to_presentation.frame.inset(self.to),
        )
    }
}

fn span(rectangle: Rect, axis: usize) -> [f32; 2] {
    if axis == 0 {
        [rectangle.x as f32, rectangle.width as f32]
    } else {
        [rectangle.y as f32, rectangle.height as f32]
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct WindowMotion {
    window: u64,
    since: u64,
    moving: WindowMove,
    track: TrackStart,
    flourish: TrackStart,
    /// The track the chrome drawn for the window rides on, when it is not the
    /// window's own: a morph's, which stands unseen while it holds.
    chrome: TrackStart,
    /// The track the chrome drawn at the place a morph holds at rides on.
    held: TrackStart,
}

impl WindowMotion {
    fn new(window: u64, since: u64, moving: WindowMove) -> Self {
        Self {
            window,
            since,
            moving,
            track: TrackStart::default(),
            flourish: TrackStart::default(),
            chrome: TrackStart::default(),
            held: TrackStart::default(),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
enum LaunchMove {
    /// Opening — or, once that has run, standing — where its window will
    /// stand, exactly as that window would open there.
    Opening(Option<Reveal>),
    /// Leaving without a window, as a window closes: its launch ended, it
    /// waited too long, or the person turned to something else.
    Leaving(Reveal),
    /// Fades into `window` while moving onto its rect; when `fades` is false, only the frame
    /// outline travels there while `window` appears immediately.
    HandingOver {
        handover: Transition,
        window: u64,
        fades: bool,
    },
}

#[derive(Clone, Debug, PartialEq)]
struct LaunchMotion {
    context: u64,
    since: u64,
    moving: LaunchMove,
    /// The frame as it last stood, which is drawn on its way off once the
    /// launch no longer waits for it.
    frame: LaunchPlaceholder,
    track: TrackStart,
    flourish: TrackStart,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct RetainedSurfaceTrack {
    pub(super) key: u64,
    pub(super) leaving: bool,
    pub(super) since_micros: u64,
    pub(super) duration_micros: u64,
    pub(super) easing: Easing,
    pub(super) from_opacity: f32,
    pub(super) to_opacity: f32,
    pub(super) from_scale: [f32; 2],
    pub(super) to_scale: [f32; 2],
    pub(super) from_offset: [f32; 2],
    pub(super) to_offset: [f32; 2],
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct RetainedWindowTrack {
    pub(super) window: u64,
    pub(super) extent: Rect,
    pub(super) since_micros: u64,
    pub(super) duration_micros: u64,
    pub(super) easing: Easing,
    pub(super) from_opacity: f32,
    pub(super) to_opacity: f32,
    pub(super) from_scale: [f32; 2],
    pub(super) to_scale: [f32; 2],
    pub(super) from_offset: [f32; 2],
    pub(super) to_offset: [f32; 2],
    pub(super) effect_name: Option<&'static str>,
    pub(super) effect_params: [f32; seeddesk_core::desktop_protocol::EFFECT_PARAMETER_COUNT],
    pub(super) effect_from_progress: f32,
    pub(super) effect_to_progress: f32,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub(super) struct RetainedMotionSnapshot {
    pub(super) now_micros: u64,
    pub(super) reduced_motion: bool,
    pub(super) surfaces: Vec<RetainedSurfaceTrack>,
    pub(super) windows: Vec<RetainedWindowTrack>,
}

#[derive(Default)]
struct ShellMotion {
    /// The motion clock: every wake-up's elapsed time, summed.
    now: u64,
    faces: Faces,
    open: Vec<OpenSurface>,
    leaving: Vec<LeavingSurface>,
    arriving: Vec<Arriving>,
    /// None before the first composition so a reload does not animate existing popups.
    known_popups: Option<Vec<notifications::NotificationKey>>,
    windows: Vec<WindowMotion>,
    /// Every window that has drawn something; nothing before the first
    /// composition, so a reload opens nothing.
    known_windows: Option<BTreeSet<u64>>,
    /// Where every window stood at the last composition, and how it was
    /// presented; nothing before the first, so a reload moves nothing.
    known_places: Option<BTreeMap<u64, (Rect, WindowPresentation)>>,
    known_minimised: Option<BTreeSet<u64>>,
    launches: Vec<LaunchMotion>,
    /// Every launch frame that has stood; nothing before the first
    /// composition, so a reload opens none of the frames it finds.
    known_launches: Option<BTreeSet<u64>>,
    /// Windows whose closing transition has run, whose close request is let
    /// through to their program.
    releasing: BTreeSet<u64>,
    /// The wake-up the last composition asked for on the transitions'
    /// behalf, apart from whatever else asked for one.
    asked: Option<u64>,
    next_track: u64,
    /// The tracks the last answer handed the broker: one named again goes on
    /// from the moment the broker started it.
    handed: BTreeSet<u64>,
    given: BTreeSet<u64>,
    /// The window-effect programs this answer draws through, each named by
    /// its place here.
    effect_sources: Vec<String>,
    /// The windows whose chrome run carries their window effect's overlay
    /// in this answer, which their own transforms then leave out.
    overlaid: BTreeSet<u64>,
    /// The theme's window-effect programs not yet handed the broker ahead
    /// of their first transition, which compiles each as it is named and
    /// keeps it, so a first close does not wait for its program.
    warming: Vec<String>,
    /// The motion and displays `warming` was last filled for: a new theme
    /// or a change of displays, whose devices may be new, fills it again.
    warmed_for: Option<(
        Option<seeddesk_ui::appearance::theme::motion::Motion>,
        Vec<seeddesk_core::desktop_protocol::DesktopDisplay>,
    )>,
    /// Whether this composition drew something on its way that moves only by
    /// being composed again: art moved as solids, or a flourish drawn
    /// afresh. The desktop then asks for the next frame.
    redrawn: Option<u64>,
}

thread_local! {
    static MOTION: RefCell<ShellMotion> = RefCell::new(ShellMotion {
        // Seeded apart for every process, so a generation that takes over
        // never names a track its predecessor left the broker running.
        next_track: u64::from(std::process::id()) << 32,
        ..ShellMotion::default()
    });
}

impl ShellMotion {
    /// The track `start` hands a transition `elapsed` microseconds into it
    /// to the broker on: the one it was handed on last time, while the broker
    /// still runs it, or a new one from here.
    fn track(&mut self, start: &mut TrackStart, elapsed: u64) -> TrackStart {
        if start.id == 0 || !(self.handed.contains(&start.id) || self.given.contains(&start.id)) {
            self.next_track = self.next_track.wrapping_add(1).max(1);
            *start = TrackStart {
                id: self.next_track,
                from: elapsed,
            };
            self.given.insert(start.id);
        }
        *start
    }

    fn effect_program(&mut self, effect: Effect) -> u32 {
        self.effect_program_of(effect.source())
    }

    fn effect_program_of(&mut self, source: String) -> u32 {
        let index = self
            .effect_sources
            .iter()
            .position(|known| *known == source)
            .unwrap_or_else(|| {
                self.effect_sources.push(source);
                self.effect_sources.len() - 1
            });
        u32::try_from(index).unwrap_or(0)
    }

    fn redraw_in(&mut self, micros: u64) {
        self.redrawn = Some(self.redrawn.map_or(micros, |asked| asked.min(micros)));
    }
}

/// Samples a `PresentationTrack` evenly at spacing <= `TRACK_STEP_MICROS` so the final sample lands
/// at transition completion (within integer-microsecond rounding).
fn sampled_track(
    start: TrackStart,
    duration: u64,
    sample: impl Fn(u64) -> PresentationSample,
) -> PresentationTrack {
    let span = duration.saturating_sub(start.from);
    let steps = span
        .div_ceil(u64::from(TRACK_STEP_MICROS))
        .clamp(1, MAX_TRACK_SAMPLES as u64 - 1);
    let step = span.div_ceil(steps).clamp(
        u64::from(MIN_TRACK_STEP_MICROS),
        u64::from(MAX_TRACK_STEP_MICROS),
    );
    let samples = if span == 0 {
        vec![sample(duration)]
    } else {
        (0..=steps)
            .map(|index| sample((start.from + index * step).min(duration)))
            .collect()
    };
    PresentationTrack {
        id: start.id,
        step_micros: u32::try_from(step).unwrap_or(MAX_TRACK_STEP_MICROS),
        samples,
    }
}

fn sample_of(shown: Presented, progress: Option<f32>) -> PresentationSample {
    let unit = SCENE_UNITS_PER_PIXEL as f32;
    PresentationSample {
        opacity: (shown.opacity.clamp(0.0, 1.0) * 1_000.0).round() as u16,
        scale: shown
            .scale
            .map(|share| (share * 1_000.0).round().clamp(1.0, 8_000.0) as u32),
        translation: shown.offset.map(|offset| (offset * unit).round() as i32),
        progress: progress.map_or(0, |progress| {
            (progress * 1_000.0).round().clamp(0.0, 1_000.0) as u16
        }),
    }
}

/// Records that `window` just drew at `size` so a holding morph starts travelling now with fresh
/// tracks; the broker advances the motion clock to this moment first.
pub(super) fn window_redrawn(window: u64, size: [i32; 2]) {
    MOTION.with(|motion| {
        let motion = &mut *motion.borrow_mut();
        let now = motion.now;
        for moving in motion
            .windows
            .iter_mut()
            .filter(|moving| moving.window == window)
        {
            let WindowMove::Morphing(mut morphed) = moving.moving else {
                continue;
            };
            let stood = morphed.from_presentation.frame.inset(morphed.from);
            let same = (size[0] - stood.width).abs() <= 1 && (size[1] - stood.height).abs() <= 1;
            if morphed.redrawn.is_some() || same {
                continue;
            }
            morphed.redrawn = Some(now.saturating_sub(moving.since));
            moving.moving = WindowMove::Morphing(morphed);
            moving.track = TrackStart::default();
            moving.chrome = TrackStart::default();
            moving.flourish = TrackStart::default();
        }
    });
}

pub(super) fn motion_now() -> u64 {
    MOTION.with(|motion| motion.borrow().now)
}

/// Asks for the composition after this one in `micros` at the latest, for
/// art drawn outside this module that moves only by being composed again.
pub(super) fn redraw_motion_in(micros: u64) {
    MOTION.with(|motion| motion.borrow_mut().redraw_in(micros));
}

pub(super) fn window_extent_of(window: &DesktopWindow) -> Rect {
    window_extent(window)
}

pub(super) fn button_centre_of(state: &DesktopState, window: u64) -> Option<[f32; 2]> {
    window_button_centre(state, window)
}

/// The look the shell's control of `kind` at `area` is drawn in while it is
/// in `state`: its face eased from the one it showed before, while it eases.
pub(super) fn settle_shell_face(
    kind: skin::Kind,
    area: skin::Area,
    look: &skin::Look,
    state: skin::State,
) -> skin::Look {
    MOTION.with(|motion| {
        let motion = &mut *motion.borrow_mut();
        let now = motion.now;
        motion.faces.settle(kind, area, look, state, now)
    })
}

fn window_effect_kind_name(kind: window_effect::Kind) -> &'static str {
    match kind {
        window_effect::Kind::Burn => "burn",
        window_effect::Kind::Wipe => "wipe",
        window_effect::Kind::Hologram => "hologram",
        window_effect::Kind::Slices => "slices",
        window_effect::Kind::Glitch => "glitch",
        window_effect::Kind::Materialise => "materialise",
        window_effect::Kind::Fold => "fold",
        window_effect::Kind::Prism => "prism",
    }
}

fn surface_track_key(surface: ShellSurface) -> u64 {
    let (tag, output) = match surface {
        ShellSurface::StartMenu(i) => (1u64, i),
        ShellSurface::WindowList(i) => (2u64, i),
        ShellSurface::WindowMenu(i) => (3u64, i),
        ShellSurface::TrayMenu(i) => (4u64, i),
        ShellSurface::DesktopMenu(i) => (5u64, i),
        ShellSurface::BarMenu(i) => (6u64, i),
        ShellSurface::StatusMenu(i) => (7u64, i),
        ShellSurface::Calendar(i) => (8u64, i),
    };
    (tag << 32) | (output as u64 & u64::from(u32::MAX))
}

pub(super) fn retained_motion_snapshot(state: &DesktopState) -> RetainedMotionSnapshot {
    let reduced_motion = seeddesk_ui::appearance::reduced_motion();
    let open_reveal = running(|motion| motion.menu_open);
    MOTION.with(|motion| {
        let motion = motion.borrow();
        let now = motion.now;
        let mut surfaces = Vec::new();
        if !reduced_motion {
            if let Some(reveal) = open_reveal {
                let transition = reveal.transition();
                let start = reveal.at(0.0);
                let end = reveal.at(1.0);
                for open in &motion.open {
                    if transition.done(now.saturating_sub(open.since)) {
                        continue;
                    }
                    surfaces.push(RetainedSurfaceTrack {
                        key: surface_track_key(open.surface),
                        leaving: false,
                        since_micros: open.since,
                        duration_micros: transition.duration_micros(),
                        easing: transition.easing,
                        from_opacity: start.opacity,
                        to_opacity: end.opacity,
                        from_scale: start.scale,
                        to_scale: end.scale,
                        from_offset: start.offset,
                        to_offset: end.offset,
                    });
                }
            }
            for (index, leaving) in motion.leaving.iter().enumerate() {
                let transition = leaving.reveal.transition();
                if transition.done(now.saturating_sub(leaving.since)) {
                    continue;
                }
                let start = leaving.reveal.at(1.0);
                let end = leaving.reveal.at(0.0);
                surfaces.push(RetainedSurfaceTrack {
                    key: (0x100u64 << 32) | leaving.track.id.max(index as u64 + 1),
                    leaving: true,
                    since_micros: leaving.since,
                    duration_micros: transition.duration_micros(),
                    easing: transition.easing,
                    from_opacity: start.opacity,
                    to_opacity: end.opacity,
                    from_scale: start.scale,
                    to_scale: end.scale,
                    from_offset: start.offset,
                    to_offset: end.offset,
                });
            }
        }
        let mut windows = Vec::new();
        if !reduced_motion {
            for moving in &motion.windows {
                let Some(window) = state.windows.iter().find(|w| w.id == moving.window) else {
                    continue;
                };
                let Some(transition) = transition_of(moving.moving) else {
                    continue;
                };
                let duration_micros = transition.duration_micros();
                let start = presented_after(moving.moving, 0);
                let end = presented_after(moving.moving, duration_micros);
                let (effect_name, effect_params, effect_from_progress, effect_to_progress) =
                    match moving.moving {
                        WindowMove::Opening(reveal) => match reveal.effect {
                            Some(effect) => (
                                Some(window_effect_kind_name(effect.kind)),
                                pack_window_effect_params(effect),
                                0.0,
                                1.0,
                            ),
                            None => (
                                None,
                                [0.0; seeddesk_core::desktop_protocol::EFFECT_PARAMETER_COUNT],
                                0.0,
                                0.0,
                            ),
                        },
                        WindowMove::Closing { reveal, .. } => match reveal.effect {
                            Some(effect) => (
                                Some(window_effect_kind_name(effect.kind)),
                                pack_window_effect_params(effect),
                                1.0,
                                0.0,
                            ),
                            None => (
                                None,
                                [0.0; seeddesk_core::desktop_protocol::EFFECT_PARAMETER_COUNT],
                                0.0,
                                0.0,
                            ),
                        },
                        WindowMove::Minimising { reveal, .. } => match reveal.effect {
                            Some(effect) => (
                                Some(window_effect_kind_name(effect.kind)),
                                pack_window_effect_params(effect),
                                1.0,
                                0.0,
                            ),
                            None => (
                                None,
                                [0.0; seeddesk_core::desktop_protocol::EFFECT_PARAMETER_COUNT],
                                0.0,
                                0.0,
                            ),
                        },
                        WindowMove::Unminimising { reveal, .. } => match reveal.effect {
                            Some(effect) => (
                                Some(window_effect_kind_name(effect.kind)),
                                pack_window_effect_params(effect),
                                0.0,
                                1.0,
                            ),
                            None => (
                                None,
                                [0.0; seeddesk_core::desktop_protocol::EFFECT_PARAMETER_COUNT],
                                0.0,
                                0.0,
                            ),
                        },
                        WindowMove::Morphing(morphed) => match morphed.morph.effect {
                            Some(effect) => (
                                Some(window_effect_kind_name(effect.kind)),
                                pack_window_effect_params(effect),
                                0.0,
                                1.0,
                            ),
                            None => (
                                None,
                                [0.0; seeddesk_core::desktop_protocol::EFFECT_PARAMETER_COUNT],
                                0.0,
                                0.0,
                            ),
                        },
                    };
                windows.push(RetainedWindowTrack {
                    window: moving.window,
                    extent: window_extent(window),
                    since_micros: moving.since,
                    duration_micros,
                    easing: transition.easing,
                    from_opacity: start.opacity,
                    to_opacity: end.opacity,
                    from_scale: start.scale,
                    to_scale: end.scale,
                    from_offset: start.offset,
                    to_offset: end.offset,
                    effect_name,
                    effect_params,
                    effect_from_progress,
                    effect_to_progress,
                });
            }
        }
        RetainedMotionSnapshot {
            now_micros: now,
            reduced_motion,
            surfaces,
            windows,
        }
    })
}

fn pack_window_effect_params(
    effect: Effect,
) -> [f32; seeddesk_core::desktop_protocol::EFFECT_PARAMETER_COUNT] {
    let mut out = [0.0_f32; seeddesk_core::desktop_protocol::EFFECT_PARAMETER_COUNT];
    let count = effect.values.len().min(out.len());
    out[..count].copy_from_slice(&effect.values[..count]);
    out
}

/// Moves every transition on by the time a wake-up says really passed, and
/// answers the close requests whose closing transitions have just run.
pub(super) fn advance_motion(state: &mut DesktopState, elapsed_micros: u64) -> DesktopAction {
    let (asked, minimised) = MOTION.with(|motion| {
        let motion = &mut *motion.borrow_mut();
        motion.now = motion.now.saturating_add(elapsed_micros);
        let now = motion.now;
        motion.leaving.retain(|leaving| {
            !leaving
                .reveal
                .transition()
                .done(now.saturating_sub(leaving.since))
        });
        motion.arriving.retain(|arriving| {
            running(|motion| motion.notification)
                .is_some_and(|reveal| !reveal.transition().done(now.saturating_sub(arriving.since)))
        });
        // A frame leaving or handing over is gone once it has; one opening
        // stays for as long as its launch waits.
        motion.launches.retain(|launch| {
            let elapsed = now.saturating_sub(launch.since);
            match &launch.moving {
                LaunchMove::Opening(_) => true,
                LaunchMove::Leaving(reveal) => !reveal.transition().done(elapsed),
                LaunchMove::HandingOver { handover, .. } => !handover.done(elapsed),
            }
        });
        let mut asked = Vec::new();
        let mut minimised = Vec::new();
        motion.windows.retain_mut(|window| {
            let elapsed = now.saturating_sub(window.since);
            match &mut window.moving {
                WindowMove::Opening(reveal) => !reveal.transition().done(elapsed),
                WindowMove::Closing { reveal, asked: at } => match *at {
                    None if reveal.transition().done(elapsed) => {
                        *at = Some(now);
                        asked.push(window.window);
                        true
                    }
                    None => true,
                    // Its program had its moment to take it away and kept
                    // it: it comes back as it was.
                    Some(at) => now.saturating_sub(at) < CLOSE_HOLD_MICROS,
                },
                WindowMove::Minimising { reveal, .. } => {
                    let done = reveal.transition().done(elapsed);
                    if done {
                        minimised.push(window.window);
                    }
                    !done
                }
                WindowMove::Unminimising { reveal, .. } => !reveal.transition().done(elapsed),
                WindowMove::Morphing(morphed) => !morphed.done(elapsed),
            }
        });
        motion.releasing.extend(asked.iter().copied());
        (asked, minimised)
    });
    for window in minimised {
        if let Some(window) = state
            .windows
            .iter_mut()
            .find(|candidate| candidate.id == window)
        {
            window.presentation.shown = false;
        }
    }
    desktop_actions(
        asked
            .into_iter()
            .map(|window| DesktopAction::RequestWindow {
                window,
                request: WindowRequest::Close,
            }),
    )
}

/// Whether the desktop has put `window` away, whether or not it is still
/// drawn on its way to its button.
fn window_is_minimized(state: &DesktopState, window: u64) -> bool {
    generation_state(state)
        .desktops
        .windows
        .get(&window)
        .is_some_and(|membership| membership.minimized)
}

/// Session-ending closes bypass the hold; program-initiated closes cannot animate because the
/// broker drops closed surfaces immediately.
pub(super) fn hold_window_closes(state: &mut DesktopState, action: DesktopAction) -> DesktopAction {
    if !closes_in(&action) {
        return action;
    }
    let ending = generation_state(state).shutdown.is_some();
    let close = running(|motion| motion.window_close).filter(|_| !ending);
    hold_closes(state, action, close, !ending)
}

fn closes_in(action: &DesktopAction) -> bool {
    match action {
        DesktopAction::RequestWindow {
            request: WindowRequest::Close,
            ..
        } => true,
        DesktopAction::Batch { actions } => actions.iter().any(closes_in),
        _ => false,
    }
}

/// `sounds` says whether a close asked for the first time plays the theme's
/// `window_close` sound: every close but a session ending's, which plays its
/// own.
fn hold_closes(
    state: &DesktopState,
    action: DesktopAction,
    close: Option<Reveal>,
    sounds: bool,
) -> DesktopAction {
    match action {
        DesktopAction::RequestWindow {
            window,
            request: WindowRequest::Close,
        } => MOTION.with(|motion| {
            let motion = &mut *motion.borrow_mut();
            let pass = DesktopAction::RequestWindow {
                window,
                request: WindowRequest::Close,
            };
            if motion.releasing.remove(&window) {
                return pass;
            }
            let shown = state.windows.iter().any(|candidate| {
                candidate.id == window && candidate.mapped && candidate.presentation.shown
            });
            if motion.windows.iter().any(|moving| {
                moving.window == window && matches!(moving.moving, WindowMove::Closing { .. })
            }) {
                // Already on its way: a second ask adds nothing.
                return DesktopAction::None;
            }
            if sounds && shown {
                if let Some(window) = state
                    .windows
                    .iter()
                    .find(|candidate| candidate.id == window)
                {
                    crate::cue::play_event_at(
                        crate::cue::Event::WindowClose,
                        sound_position(state, window.rectangle),
                    );
                }
                particles::window_event(state, particles::Event::WindowClose, window);
            }
            let Some(reveal) = close.filter(|_| shown) else {
                return pass;
            };
            let standing = state
                .windows
                .iter()
                .find(|candidate| candidate.id == window);
            let reveal = match standing {
                Some(standing) => kindled(reveal, Some(standing), window_extent(standing)),
                None => reveal,
            };
            let now = motion.now;
            motion.windows.retain(|moving| moving.window != window);
            motion.windows.push(WindowMotion::new(
                window,
                now,
                WindowMove::Closing {
                    reveal,
                    asked: None,
                },
            ));
            DesktopAction::None
        }),
        DesktopAction::Batch { actions } => desktop_actions(
            actions
                .into_iter()
                .map(|action| hold_closes(state, action, close, sounds)),
        ),
        other => other,
    }
}

/// Starts a window minimising toward its bar button: logically minimised immediately, while kept
/// drawn along the transition until `begin_motion_frame`/`advance_motion` finishes.
pub(super) fn start_window_minimise(state: &DesktopState, target: u64) {
    let Some(minimise) = running(|motion| motion.window_minimise) else {
        return;
    };
    let Some(window) = state.windows.iter().find(|window| window.id == target) else {
        return;
    };
    let toward = toward_button(state, window);
    MOTION.with(|motion| {
        let motion = &mut *motion.borrow_mut();
        if motion.windows.iter().any(|moving| {
            moving.window == target && matches!(moving.moving, WindowMove::Minimising { .. })
        }) {
            return;
        }
        let now = motion.now;
        motion.windows.retain(|moving| moving.window != target);
        motion.windows.push(WindowMotion::new(
            target,
            now,
            WindowMove::Minimising {
                reveal: minimise.reveal(toward),
                toward,
            },
        ));
    });
}

/// Bar button centre relative to `window` centre in logical pixels (zero when buttonless,
/// shrinking/growing in place); the drop-down terminal has no button and travels above its screen
/// top.
fn toward_button(state: &DesktopState, window: &DesktopWindow) -> [f32; 2] {
    if let Some(toward) = dropdown_toward(state, window) {
        return toward;
    }
    let centre = centre_of(window_extent(window));
    window_button_centre(state, window.id).map_or([0.0, 0.0], |button| {
        [button[0] - centre[0], button[1] - centre[1]]
    })
}

/// The centre of the button that stands for `window` on the bar of the
/// display it stands on, or of the first bar listing it.
fn window_button_centre(state: &DesktopState, window: u64) -> Option<[f32; 2]> {
    let place = window_place(state, window);
    let extent = state
        .windows
        .iter()
        .find(|candidate| candidate.id == window)
        .map(window_extent)?;
    let centre = centre_of(extent);
    let outputs = shell_outputs(state);
    let mut order = (0..outputs.len()).collect::<Vec<_>>();
    order.sort_by_key(|index| {
        !outputs[*index].rectangle.contains(Point {
            x: f64::from(centre[0]),
            y: f64::from(centre[1]),
        })
    });
    order.into_iter().find_map(|index| {
        let output = outputs[index];
        if !output.shows_bar() {
            return None;
        }
        displayed_window_buttons(state, index)
            .into_iter()
            .find(|button| button.entry.windows.contains(&place))
            .map(|button| centre_of(button.rectangle))
    })
}

pub(super) fn window_extent(window: &DesktopWindow) -> Rect {
    match window_title_bar(window) {
        Some(bar) => rectangle_union(window.rectangle, bar),
        None => window.rectangle,
    }
}

fn rectangle_union(a: Rect, b: Rect) -> Rect {
    let x = a.x.min(b.x);
    let y = a.y.min(b.y);
    Rect {
        x,
        y,
        width: a.right().max(b.right()) - x,
        height: a.bottom().max(b.bottom()) - y,
    }
}

fn centre_of(rectangle: Rect) -> [f32; 2] {
    [
        rectangle.x as f32 + rectangle.width as f32 / 2.0,
        rectangle.y as f32 + rectangle.height as f32 / 2.0,
    ]
}

/// Position relative to the screen containing the sound's window, including
/// screens left of the desktop origin. A stranded window sounds centrally.
pub(super) fn sound_position(state: &DesktopState, rectangle: Rect) -> f64 {
    let x = f64::from(rectangle.x) + f64::from(rectangle.width) / 2.0;
    let y = f64::from(rectangle.y) + f64::from(rectangle.height) / 2.0;
    state
        .outputs
        .iter()
        .find(|output| output.contains(Point { x, y }))
        .filter(|output| output.width > 0)
        .map_or(0.5, |output| {
            (x - f64::from(output.x)) / f64::from(output.width)
        })
}

pub(super) fn begin_motion_frame(state: &mut DesktopState) {
    let surfaces = running(|motion| motion.menu_open).is_some()
        || running(|motion| motion.menu_close).is_some();
    let open_now = if surfaces {
        open_shell_surfaces(state)
    } else {
        Vec::new()
    };
    let popups = generation_state(state).notifications.popups.clone();
    let waiting = generation_state(state)
        .launches
        .waiting
        .iter()
        .filter(|frame| launch_frame_in_sight(state, frame))
        .cloned()
        .collect::<Vec<_>>();
    let minimised_now = state
        .windows
        .iter()
        .map(|window| window.id)
        .filter(|id| window_is_minimized(state, *id))
        .collect::<BTreeSet<_>>();
    let returning = MOTION
        .with(|motion| motion.borrow().known_minimised.clone())
        .map(|known| {
            state
                .windows
                .iter()
                .filter(|window| {
                    known.contains(&window.id)
                        && !minimised_now.contains(&window.id)
                        && window.mapped
                        && window.presentation.shown
                })
                .map(|window| (window.id, toward_button(state, window)))
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    let mut moved = Moves::default();
    let opened = MOTION.with(|motion| {
        let motion = &mut *motion.borrow_mut();
        let now = motion.now;
        motion.effect_sources.clear();
        motion.overlaid.clear();
        motion.redrawn = None;
        let close = running(|motion| motion.menu_close);
        let mut still_open = Vec::new();
        for open in std::mem::take(&mut motion.open) {
            if open_now.contains(&open.surface) {
                still_open.push(open);
            } else if let (Some(reveal), Some(redraw)) = (close, open.redraw) {
                motion.leaving.push(LeavingSurface {
                    since: now,
                    reveal,
                    redraw,
                    track: TrackStart::default(),
                });
            }
        }
        for surface in &open_now {
            if !still_open.iter().any(|open| open.surface == *surface) {
                still_open.push(OpenSurface {
                    surface: *surface,
                    since: now,
                    redraw: None,
                    track: TrackStart::default(),
                });
            }
        }
        motion.open = still_open;
        if !surfaces {
            motion.leaving.clear();
        }

        match &motion.known_popups {
            Some(known) if running(|motion| motion.notification).is_some() => {
                for key in &popups {
                    if !known.contains(key) {
                        motion.arriving.push(Arriving {
                            key: key.clone(),
                            since: now,
                            track: TrackStart::default(),
                        });
                    }
                }
            }
            _ => {}
        }
        motion
            .arriving
            .retain(|arriving| popups.contains(&arriving.key));
        motion.known_popups = Some(popups);

        let opening = running(|motion| motion.window_open);
        let handed = settle_launch_motions(motion, state, &waiting, opening);
        let mut opened = handed
            .opened
            .map(|rectangle| sound_position(state, rectangle));

        match &mut motion.known_windows {
            None => {
                motion.known_windows = Some(
                    state
                        .windows
                        .iter()
                        .filter(|window| window.mapped)
                        .map(|window| window.id)
                        .collect(),
                );
            }
            Some(known) => {
                for window in state.windows.iter().filter(|window| window.mapped) {
                    if known.insert(window.id)
                        && window.presentation.shown
                        && !handed.windows.contains(&window.id)
                    {
                        opened = Some(sound_position(state, window.rectangle));
                        particles::window_event(state, particles::Event::WindowOpen, window.id);
                        if let Some(reveal) = opening {
                            motion.windows.push(WindowMotion::new(
                                window.id,
                                now,
                                WindowMove::Opening(kindled(
                                    reveal,
                                    Some(window),
                                    window_extent(window),
                                )),
                            ));
                        }
                    }
                }
                known.retain(|id| state.windows.iter().any(|window| window.id == *id));
            }
        }
        moved = settle_window_places(motion, state, &returning);
        motion.known_minimised = Some(minimised_now);
        let minimised = |id: u64| window_is_minimized(state, id);
        motion.windows.retain(|moving| {
            state
                .windows
                .iter()
                .any(|window| window.id == moving.window && window.mapped)
                && match moving.moving {
                    // Brought back while it was leaving: it stands as it is.
                    WindowMove::Minimising { .. } => minimised(moving.window),
                    _ => true,
                }
        });
        motion
            .releasing
            .retain(|id| state.windows.iter().any(|window| window.id == *id));
        opened
    });
    if let Some(position) = opened {
        crate::cue::play_event_at(crate::cue::Event::WindowOpen, position);
    }
    for (event, position) in [
        (crate::cue::Event::WindowMaximise, moved.grew),
        (crate::cue::Event::WindowRestore, moved.went_back),
        (crate::cue::Event::WindowUnminimise, moved.returned),
    ] {
        if let Some(position) = position {
            crate::cue::play_event_at(event, position);
        }
    }
    // Windows wobbling or turning with their desktop, which every window on
    // its way here wins over.
    let (now, moving) = MOTION.with(|motion| {
        let motion = motion.borrow();
        (
            motion.now,
            motion
                .windows
                .iter()
                .map(|moving| moving.window)
                .collect::<BTreeSet<_>>(),
        )
    });
    window_bend::begin_bends(state, now, &moving);
    // A window on its way to its button is kept on the screen until it gets
    // there; everything else about being put away happened when it was.
    for id in minimising_windows() {
        if let Some(window) = state.windows.iter_mut().find(|window| window.id == id) {
            window.presentation.shown = true;
        }
    }
    reactions::begin_reactions(state, MOTION.with(|motion| motion.borrow().now));
}

/// The windows on their way to their button, which stay on the screen, and
/// count as shown to whoever asks, until they get there.
pub(super) fn minimising_windows() -> BTreeSet<u64> {
    MOTION.with(|motion| {
        motion
            .borrow()
            .windows
            .iter()
            .filter(|moving| matches!(moving.moving, WindowMove::Minimising { .. }))
            .map(|moving| moving.window)
            .collect()
    })
}

/// What bringing the windows' places up to date found, for their sounds:
/// where across its screen a window that changed so stands, the last of
/// several.
#[derive(Default)]
struct Moves {
    grew: Option<f64>,
    went_back: Option<f64>,
    returned: Option<f64>,
}

fn settle_window_places(
    motion: &mut ShellMotion,
    state: &DesktopState,
    returning: &[(u64, [f32; 2])],
) -> Moves {
    let now = motion.now;
    let mut moves = Moves::default();
    let unminimise = running(|motion| motion.window_unminimise);
    for &(id, toward) in returning {
        moves.returned = state
            .windows
            .iter()
            .find(|window| window.id == id)
            .map(|window| sound_position(state, window.rectangle));
        let Some(unminimise) = unminimise else {
            continue;
        };
        let reveal = unminimise.reveal(toward);
        // One still on its way to its button turns back from where it is.
        let since = motion
            .windows
            .iter()
            .find(|moving| moving.window == id)
            .and_then(|moving| match moving.moving {
                WindowMove::Minimising {
                    reveal: leaving, ..
                } => {
                    let gone = leaving
                        .transition()
                        .fraction(now.saturating_sub(moving.since));
                    let back = (1.0 - gone) * reveal.transition().duration_micros() as f32;
                    Some(now.saturating_sub(back as u64))
                }
                _ => None,
            })
            .unwrap_or(now);
        motion.windows.retain(|moving| moving.window != id);
        motion.windows.push(WindowMotion::new(
            id,
            since,
            WindowMove::Unminimising { reveal, toward },
        ));
    }
    if let Some(known) = &motion.known_places {
        let (maximise, restore) = (
            running(|motion| motion.window_maximise),
            running(|motion| motion.window_restore),
        );
        let mut started = Vec::new();
        for window in state
            .windows
            .iter()
            .filter(|window| window.mapped && window.presentation.shown)
        {
            let Some(&(from, before)) = known.get(&window.id) else {
                continue;
            };
            let after = window.presentation;
            if (before.maximized, before.fullscreen) == (after.maximized, after.fullscreen)
                || from == window.rectangle
            {
                continue;
            }
            let grows =
                (after.maximized && !before.maximized) || (after.fullscreen && !before.fullscreen);
            let position = Some(sound_position(state, window.rectangle));
            if grows {
                moves.grew = position;
            } else {
                moves.went_back = position;
            }
            if let Some(morph) = if grows { maximise } else { restore } {
                started.push(WindowMotion::new(
                    window.id,
                    now,
                    WindowMove::Morphing(Morphed {
                        morph,
                        from,
                        from_presentation: before,
                        to: window.rectangle,
                        to_presentation: after,
                        redrawn: None,
                    }),
                ));
            }
        }
        for morphing in started {
            // A window already asked to close goes on closing.
            if motion.windows.iter().any(|moving| {
                moving.window == morphing.window
                    && matches!(moving.moving, WindowMove::Closing { .. })
            }) {
                continue;
            }
            motion
                .windows
                .retain(|moving| moving.window != morphing.window);
            motion.windows.push(morphing);
        }
    }
    motion.known_places = Some(
        state
            .windows
            .iter()
            .filter(|window| window.mapped)
            .map(|window| (window.id, (window.rectangle, window.presentation)))
            .collect(),
    );
    moves
}

struct LaunchesSettled {
    opened: Option<Rect>,
    /// The windows that replaced a frame, which go on from it rather than
    /// opening again.
    windows: BTreeSet<u64>,
}

fn settle_launch_motions(
    motion: &mut ShellMotion,
    state: &DesktopState,
    waiting: &[LaunchPlaceholder],
    opening: Option<Reveal>,
) -> LaunchesSettled {
    let now = motion.now;
    let mut settled = LaunchesSettled {
        opened: None,
        windows: BTreeSet::new(),
    };
    // A frame found standing at the first composition — a reload took over
    // while its launch waited — stands still, and still hands over to its
    // window or leaves without one.
    let first = motion.known_launches.is_none();
    let known = motion.known_launches.get_or_insert_with(BTreeSet::new);
    for frame in waiting {
        if known.insert(frame.context) {
            if !first {
                settled.opened = Some(frame.rectangle);
                particles::launch_event(state, frame.rectangle);
            }
            motion.launches.push(LaunchMotion {
                context: frame.context,
                since: now,
                moving: LaunchMove::Opening(
                    opening
                        .filter(|_| !first)
                        .map(|reveal| kindled(reveal, None, frame.rectangle)),
                ),
                frame: frame.clone(),
                track: TrackStart::default(),
                flourish: TrackStart::default(),
            });
        }
    }
    let closing = running(|motion| motion.window_close);
    let handover = super::launch_placeholders::launch_outline();
    let mut launches = Vec::with_capacity(motion.launches.len());
    for mut launch in std::mem::take(&mut motion.launches) {
        if !matches!(launch.moving, LaunchMove::Opening(_)) {
            launches.push(launch);
            continue;
        }
        if let Some(frame) = waiting.iter().find(|frame| frame.context == launch.context) {
            launch.frame = frame.clone();
            launches.push(launch);
            continue;
        }
        let replaced = state.windows.iter().find(|window| {
            window.launch_context == launch.context
                && window.arrival == WindowArrival::Launched
                && window.mapped
                && window.presentation.shown
        });
        let Some(window) = replaced else {
            if let Some(reveal) = closing {
                launch.moving = LaunchMove::Leaving(kindled(reveal, None, launch.frame.rectangle));
                launch.since = now;
                launch.track = TrackStart::default();
                launch.flourish = TrackStart::default();
                launches.push(launch);
            }
            continue;
        };
        settled.windows.insert(window.id);
        if let LaunchMove::Opening(Some(reveal)) = launch.moving {
            if !reveal.transition().done(now.saturating_sub(launch.since)) {
                motion.windows.retain(|moving| moving.window != window.id);
                motion.windows.push(WindowMotion {
                    track: launch.track,
                    flourish: launch.flourish,
                    ..WindowMotion::new(window.id, launch.since, WindowMove::Opening(reveal))
                });
            }
        }
        // A theme whose windows appear at once replaces its frames at once:
        // only the frame's outline travels, onto a window standing somewhere
        // other than where it was guessed to.
        let fades = opening.is_some();
        let travels = window.rectangle != launch.frame.rectangle
            && !window.presentation.maximized
            && !window.presentation.fullscreen;
        if let Some(handover) = handover.filter(|_| fades || travels) {
            launch.moving = LaunchMove::HandingOver {
                handover,
                window: window.id,
                fades,
            };
            launch.since = now;
            launch.track = TrackStart::default();
            launch.flourish = TrackStart::default();
            launches.push(launch);
        }
    }
    motion.launches = launches;
    if let Some(known) = &mut motion.known_launches {
        let launches = &motion.launches;
        known.retain(|context| {
            waiting.iter().any(|frame| frame.context == *context)
                || launches.iter().any(|launch| launch.context == *context)
        });
    }
    settled
}

pub(super) fn end_motion_frame(state: &mut DesktopState) {
    let (transforms, sources, wake) = MOTION.with(|motion| {
        let motion = &mut *motion.borrow_mut();
        let now = motion.now;
        let mut transforms = Vec::new();
        for index in 0..motion.windows.len() {
            let Some(window) = state
                .windows
                .iter()
                .find(|window| window.id == motion.windows[index].window)
            else {
                continue;
            };
            transforms.push(window_presentation(motion, index, window));
        }
        for (window, bent) in window_bend::bent_windows() {
            if transforms
                .iter()
                .any(|transform| transform.window == window)
            {
                continue;
            }
            transforms.push(WindowVisualTransform {
                opacity: bent.opacity,
                scale: bent.scale,
                pivot: bent.pivot,
                translation: bent.translation,
                track: Some(bent.track),
                deform: bent.deform,
                catch: bent.catch,
                ..window_transform(window)
            });
        }
        let mut wake: Option<u64> = None;
        let mut soonest = |micros: u64| {
            wake = Some(wake.map_or(micros, |wake| wake.min(micros)));
        };
        if let Some(next) = motion.faces.next_frame(now) {
            soonest(next);
        }
        // Whatever moves on a track moves without this generation; it asks
        // only to be woken when that track has run.
        let left = |transition: Transition, since: u64| {
            let elapsed = now.saturating_sub(since);
            (!transition.done(elapsed)).then(|| transition.remaining_micros(elapsed))
        };
        let open = running(|motion| motion.menu_open);
        for surface in &motion.open {
            if let Some(next) = open.and_then(|reveal| left(reveal.transition(), surface.since)) {
                soonest(next);
            }
        }
        for leaving in &motion.leaving {
            if let Some(next) = left(leaving.reveal.transition(), leaving.since) {
                soonest(next);
            }
        }
        let arriving = running(|motion| motion.notification);
        for card in &motion.arriving {
            if let Some(next) = arriving.and_then(|reveal| left(reveal.transition(), card.since)) {
                soonest(next);
            }
        }
        for moving in &motion.windows {
            let transition = match moving.moving {
                WindowMove::Opening(reveal) => reveal.transition(),
                WindowMove::Closing {
                    reveal,
                    asked: None,
                } => reveal.transition(),
                WindowMove::Closing {
                    asked: Some(at), ..
                } => {
                    soonest(CLOSE_HOLD_MICROS.saturating_sub(now.saturating_sub(at)));
                    continue;
                }
                WindowMove::Minimising { reveal, .. } | WindowMove::Unminimising { reveal, .. } => {
                    reveal.transition()
                }
                WindowMove::Morphing(morphed) => morphed.transition(),
            };
            // Finished transitions still need a 0-delay wake-up to finalize.
            soonest(left(transition, moving.since).unwrap_or(0));
        }
        for launch in &motion.launches {
            match &launch.moving {
                // A frame that has opened stands still until its launch
                // ends one way or another, which is not a wake-up's to tell.
                LaunchMove::Opening(Some(reveal)) => {
                    if let Some(next) = left(reveal.transition(), launch.since) {
                        soonest(next);
                    }
                }
                LaunchMove::Opening(None) => {}
                LaunchMove::Leaving(reveal) => {
                    soonest(left(reveal.transition(), launch.since).unwrap_or(0));
                }
                LaunchMove::HandingOver { handover, .. } => {
                    soonest(left(*handover, launch.since).unwrap_or(0));
                }
            }
        }
        if let Some(next) = motion.redrawn {
            soonest(next);
        }
        if let Some(next) = window_bend::bends_wake() {
            soonest(next);
        }
        // The broker goes on from where it started every track this answer
        // names again.
        let scene = &state.appearance.gpu_scene;
        motion.handed = transforms
            .iter()
            .filter_map(|transform: &WindowVisualTransform| transform.track.as_ref())
            .chain(
                scene
                    .scene_presentations
                    .iter()
                    .chain(&scene.capture_presentations)
                    .filter_map(|presentation| presentation.track.as_ref()),
            )
            .map(|track| track.id)
            .collect();
        motion.given.clear();
        // More of the theme's programs to hand over: the next answer names
        // them, as soon as the desktop may be woken.
        let wake = if warm_effect_sources(motion, state) {
            Some(0)
        } else {
            wake
        };
        (transforms, motion.effect_sources.clone(), wake)
    });
    state.appearance.gpu_scene.windows = transforms;
    state.appearance.gpu_scene.window_effects = sources;
    let wake = wake.map(|micros| micros.max(MIN_DESKTOP_WAKE_MICROS));
    MOTION.with(|motion| motion.borrow_mut().asked = wake);
    if let Some(micros) = wake {
        request_wake(state, micros);
    }
}

/// Names remaining theme window-effect programs within the answer budget so the broker pre-compiles
/// them before the first transition frame. Returns whether more remain for the next wake.
fn warm_effect_sources(motion: &mut ShellMotion, state: &DesktopState) -> bool {
    let wanted = running(|theme| Some(*theme));
    if motion
        .warmed_for
        .as_ref()
        .is_none_or(|(warmed, displays)| *warmed != wanted || *displays != state.displays)
    {
        motion.warming = wanted
            .map(|theme| theme.window_effect_sources())
            .unwrap_or_default();
        motion.warmed_for = Some((wanted, state.displays.clone()));
    }
    while !motion.warming.is_empty()
        && motion.effect_sources.len() < seeddesk_core::desktop_protocol::MAX_WINDOW_EFFECTS
    {
        let source = motion.warming.remove(0);
        if !motion.effect_sources.contains(&source) {
            motion.effect_sources.push(source);
        }
    }
    !motion.warming.is_empty()
}

pub(super) fn motion_clock() -> u64 {
    MOTION.with(|motion| motion.borrow().now)
}

pub(super) fn motion_wake() -> Option<u64> {
    MOTION.with(|motion| motion.borrow().asked)
}

fn transition_of(moving: WindowMove) -> Option<Transition> {
    match moving {
        WindowMove::Opening(reveal)
        | WindowMove::Closing {
            reveal,
            asked: None,
        } => Some(reveal.transition()),
        WindowMove::Closing { asked: Some(_), .. } => None,
        WindowMove::Minimising { reveal, .. } | WindowMove::Unminimising { reveal, .. } => {
            Some(reveal.transition())
        }
        WindowMove::Morphing(morphed) => Some(morphed.transition()),
    }
}

fn presented_after(moving: WindowMove, elapsed: u64) -> Presented {
    match moving {
        WindowMove::Opening(reveal) => reveal.at(reveal.transition().eased(elapsed)),
        WindowMove::Closing { reveal, asked } => {
            let gone = asked.is_some() || reveal.transition().done(elapsed);
            reveal.at(if gone {
                0.0
            } else {
                1.0 - reveal.transition().eased(elapsed)
            })
        }
        WindowMove::Minimising { reveal, .. } => {
            reveal.at(1.0 - reveal.transition().eased(elapsed))
        }
        WindowMove::Unminimising { reveal, .. } => reveal.at(reveal.transition().eased(elapsed)),
        WindowMove::Morphing(morphed) => morphed.presented(elapsed),
    }
}

/// The window effect something moving as `moving` says is drawn through
/// `elapsed` into its way, how far it stands — as far as it has come in, or
/// has still to go out — and its clock, in seconds since the way began.
fn effect_after(moving: WindowMove, elapsed: u64) -> Option<(Effect, f32, f32)> {
    let seconds = effect_seconds(elapsed);
    match moving {
        WindowMove::Opening(reveal) => {
            Some((reveal.effect?, reveal.transition().eased(elapsed), seconds))
        }
        WindowMove::Closing { reveal, asked } => {
            let gone = asked.is_some() || reveal.transition().done(elapsed);
            Some((
                reveal.effect?,
                if gone {
                    0.0
                } else {
                    1.0 - reveal.transition().eased(elapsed)
                },
                seconds,
            ))
        }
        WindowMove::Minimising { reveal, .. } => Some((
            reveal.effect?,
            1.0 - reveal.transition().eased(elapsed),
            seconds,
        )),
        WindowMove::Unminimising { reveal, .. } => {
            Some((reveal.effect?, reveal.transition().eased(elapsed), seconds))
        }
        WindowMove::Morphing(morphed) => {
            Some((morphed.morph.effect?, morphed.at(elapsed).shown, seconds))
        }
    }
}

/// A window effect's clock `micros` into its way, in seconds, as the broker
/// reads it: in whole milliseconds, and no later than it may start.
fn effect_seconds(micros: u64) -> f32 {
    effect_clock(micros) as f32 / 1_000.0
}

fn effect_clock(micros: u64) -> u32 {
    u32::try_from(micros / 1_000)
        .unwrap_or(u32::MAX)
        .min(MAX_WINDOW_EFFECT_TIME_MS)
}

fn declared_effect(
    motion: &mut ShellMotion,
    effect: Effect,
    progress: f32,
    extent: Rect,
    clock: u32,
) -> WindowEffect {
    let fixed = effect.fixed();
    let mut parameters = [0; WINDOW_EFFECT_PARAMETER_COUNT];
    parameters.copy_from_slice(&fixed[..WINDOW_EFFECT_PARAMETER_COUNT]);
    let mut more_parameters = [0; WINDOW_EFFECT_MORE_PARAMETER_COUNT];
    more_parameters.copy_from_slice(&fixed[WINDOW_EFFECT_PARAMETER_COUNT..]);
    let unit = SCENE_UNITS_PER_PIXEL as f32;
    WindowEffect {
        program: motion.effect_program(effect),
        parameters,
        more_parameters,
        progress: (progress * 1_000.0).round().clamp(0.0, 1_000.0) as u16,
        frame: [extent.x, extent.y, extent.width, extent.height]
            .map(|length| length.saturating_mul(SCENE_UNITS_PER_PIXEL)),
        time_ms: clock,
        overlay: effect
            .margin()
            .map(|margins| margins.map(|margin| (margin * unit).round() as i32)),
    }
}

/// Seeds `reveal`'s effect origin at `window`'s close button (or near top-right if none); safe to
/// compute once because opening/closing windows do not move.
fn kindled(reveal: Reveal, window: Option<&DesktopWindow>, extent: Rect) -> Reveal {
    let Some(effect) = reveal.effect else {
        return reveal;
    };
    let close = window
        .and_then(window_title_bar)
        .and_then(|bar| {
            title_controls(bar)
                .into_iter()
                .find(|(control, _)| *control == TitleControl::Close)
        })
        .map(|(_, button)| centre_of(button));
    let width = extent.width.max(1) as f32;
    let height = extent.height.max(1) as f32;
    let point = close.unwrap_or([
        extent.right() as f32 - 18.0_f32.min(width / 2.0),
        extent.y as f32 + 14.0_f32.min(height / 2.0),
    ]);
    Reveal {
        effect: Some(effect.from_origin([
            (point[0] - extent.x as f32) / width,
            (point[1] - extent.y as f32) / height,
        ])),
        ..reveal
    }
}

fn bend_after(moving: WindowMove, elapsed: u64) -> Option<BentAt> {
    match moving {
        WindowMove::Opening(reveal) => {
            Some((reveal.deform?, reveal.transition().eased(elapsed), None))
        }
        WindowMove::Closing { reveal, asked } => {
            let gone = asked.is_some() || reveal.transition().done(elapsed);
            Some((
                reveal.deform?,
                if gone {
                    0.0
                } else {
                    1.0 - reveal.transition().eased(elapsed)
                },
                None,
            ))
        }
        WindowMove::Minimising { reveal, toward } => Some((
            reveal.deform?,
            1.0 - reveal.transition().eased(elapsed),
            Some(toward),
        )),
        WindowMove::Unminimising { reveal, toward } => Some((
            reveal.deform?,
            reveal.transition().eased(elapsed),
            Some(toward),
        )),
        WindowMove::Morphing(morphed) => {
            Some((morphed.morph.deform?, morphed.at(elapsed).shown, None))
        }
    }
}

/// The progress the broker hands the program of `moving`'s effect `elapsed`
/// into its way: a morph's says whether it holds as well
/// ([`window_effect::morph_progress`]).
fn sent_progress(moving: WindowMove, elapsed: u64) -> Option<f32> {
    match moving {
        WindowMove::Morphing(morphed) => {
            let at = morphed.at(elapsed);
            Some(window_effect::morph_progress(at.holding, at.shown))
        }
        _ => effect_after(moving, elapsed).map(|(_, progress, _)| progress),
    }
}

fn window_reveal(moving: WindowMove) -> Option<Reveal> {
    match moving {
        WindowMove::Opening(reveal)
        | WindowMove::Closing { reveal, .. }
        | WindowMove::Minimising { reveal, .. }
        | WindowMove::Unminimising { reveal, .. } => Some(reveal),
        WindowMove::Morphing(morphed) => Some(morphed.morph.pose()),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Part {
    Window,
    /// The chrome drawn for it where it stands, which a morph keeps unseen
    /// while it holds.
    Chrome,
    /// The chrome drawn for it where a morph holds, seen only while it does.
    Held,
}

struct Moved {
    opacity: u16,
    scale: [u32; 2],
    /// On the scene grid.
    pivot: [i32; 2],
    translation: [i32; 2],
    effect: Option<WindowEffect>,
    track: Option<PresentationTrack>,
    deform: Option<Deformation>,
}

fn moved(
    motion: &mut ShellMotion,
    moving: WindowMove,
    since: u64,
    track: &mut TrackStart,
    extent: Rect,
) -> Moved {
    moved_part(motion, moving, since, track, extent, Part::Window)
}

fn moved_part(
    motion: &mut ShellMotion,
    moving: WindowMove,
    since: u64,
    track: &mut TrackStart,
    extent: Rect,
    part: Part,
) -> Moved {
    let elapsed = motion.now.saturating_sub(since);
    let posed = move |elapsed: u64| part_presented(moving, part, elapsed);
    let shown = posed(elapsed);
    let now = sample_of(shown, None);
    let unit = SCENE_UNITS_PER_PIXEL as f32;
    let pivot = anchored(extent, shown.anchor).map(|value| (value * unit).round() as i32);
    let frame = [extent.x, extent.y, extent.width, extent.height]
        .map(|length| length.saturating_mul(SCENE_UNITS_PER_PIXEL));
    // The effect's clock stands where its track starts, which the broker
    // runs on from there.
    let mut clock = elapsed;
    let timing = transition_of(moving).map(|transition| {
        let start = motion.track(track, elapsed);
        clock = start.from;
        (start, transition.duration_micros())
    });
    let track = timing.map(|(start, duration)| {
        sampled_track(start, duration, |elapsed| {
            sample_of(posed(elapsed), sent_progress(moving, elapsed))
        })
    });
    let clock = effect_clock(clock);
    let effect = match moving {
        WindowMove::Morphing(morphed) => {
            let program = motion.effect_program_of(window_effect::morph_source(
                morphed.morph.effect,
                morphed.morph.stagger,
            ));
            let fixed = morphed
                .morph
                .effect
                .map_or([0; window_effect::PARAMETER_SLOTS], Effect::fixed);
            let mut parameters = [0; WINDOW_EFFECT_PARAMETER_COUNT];
            parameters.copy_from_slice(&fixed[..WINDOW_EFFECT_PARAMETER_COUNT]);
            let reach = if part == Part::Held {
                [1.0, 1.0]
            } else {
                morphed.reach()
            };
            for (slot, reach) in parameters[6..].iter_mut().zip(reach) {
                *slot = (reach * window_effect::FIXED_POINT).round() as i32;
            }
            Some(WindowEffect {
                program,
                parameters,
                more_parameters: [0; WINDOW_EFFECT_MORE_PARAMETER_COUNT],
                progress: sent_progress(moving, elapsed).map_or(0, |progress| {
                    (progress * 1_000.0).round().clamp(0.0, 1_000.0) as u16
                }),
                frame,
                time_ms: clock,
                overlay: None,
            })
        }
        _ => effect_after(moving, elapsed)
            .map(|(effect, progress, _)| declared_effect(motion, effect, progress, extent, clock)),
    };
    let deform = window_bend::bend(
        extent,
        since,
        timing.map(|(start, duration)| (start.from, duration)),
        elapsed,
        |elapsed| bend_after(moving, elapsed),
    );
    Moved {
        opacity: now.opacity,
        scale: now.scale,
        pivot,
        translation: now.translation,
        effect,
        track,
        deform,
    }
}

fn part_presented(moving: WindowMove, part: Part, elapsed: u64) -> Presented {
    let WindowMove::Morphing(morphed) = moving else {
        return presented_after(moving, elapsed);
    };
    let holding = morphed.at(elapsed).holding;
    let hidden = |shown: Presented| Presented {
        opacity: 0.0,
        ..shown
    };
    match part {
        Part::Window => morphed.presented(elapsed),
        Part::Chrome if holding => hidden(morphed.presented(elapsed)),
        Part::Chrome => morphed.presented(elapsed),
        Part::Held => {
            let shown = morphed
                .morph
                .pose()
                .at(morphed.at(elapsed.min(morphed.hold_micros())).shown);
            if holding {
                shown
            } else {
                hidden(shown)
            }
        }
    }
}

/// The window `window` as it stood where its morph holds, drawn there while
/// it holds — its title bar, its ring — on a track of its own.
pub(super) fn held_window(state: &DesktopState, window: u64) -> Option<DesktopWindow> {
    let morphed = MOTION.with(|motion| {
        let motion = motion.borrow();
        motion
            .windows
            .iter()
            .find_map(|moving| match moving.moving {
                WindowMove::Morphing(morphed)
                    if moving.window == window
                        && morphed
                            .morph
                            .at(motion.now.saturating_sub(moving.since))
                            .holding =>
                {
                    Some(morphed)
                }
                _ => None,
            })
    })?;
    let drawn = state
        .windows
        .iter()
        .find(|candidate| candidate.id == window)?;
    Some(DesktopWindow {
        rectangle: morphed.from,
        presentation: WindowPresentation {
            shown: true,
            ..morphed.from_presentation
        },
        ..drawn.clone()
    })
}

pub(super) fn begin_held_chrome_run(solids: &mut Vec<SolidSceneElement>) -> Option<usize> {
    presents_runs(solids).then(|| begin_run(solids))
}

pub(super) fn end_held_chrome_run(solids: &mut Vec<SolidSceneElement>, from: usize, window: u64) {
    let presentation = MOTION.with(|motion| {
        let motion = &mut *motion.borrow_mut();
        let index = motion
            .windows
            .iter()
            .position(|moving| moving.window == window)?;
        let moving = motion.windows[index];
        let WindowMove::Morphing(morphed) = moving.moving else {
            return None;
        };
        let mut track = moving.held;
        let moved = moved_part(
            motion,
            moving.moving,
            moving.since,
            &mut track,
            morphed.from,
            Part::Held,
        );
        motion.windows[index].held = track;
        Some(presentation_of(moved))
    });
    match presentation {
        Some(presentation) => end_run_at(solids, from, None, presentation, Some(false)),
        None => abandon_run(solids),
    }
}

pub(super) fn present_held_chrome(
    solids: &mut Vec<SolidSceneElement>,
    from: usize,
    state: &DesktopState,
    window: u64,
) {
    let presented = MOTION.with(|motion| {
        let motion = &mut *motion.borrow_mut();
        let moving = *motion
            .windows
            .iter()
            .find(|moving| moving.window == window)?;
        let WindowMove::Morphing(morphed) = moving.moving else {
            return None;
        };
        motion.redraw_in(frame_micros());
        let elapsed = motion.now.saturating_sub(moving.since);
        Some((
            part_presented(moving.moving, Part::Held, elapsed),
            effect_after(moving.moving, elapsed),
            morphed.from,
        ))
    });
    let Some((shown, effect, extent)) = presented else {
        return;
    };
    let start = from.min(solids.len());
    for solid in &mut solids[start..] {
        solid.pointer_opaque = false;
    }
    present_moved_solids(solids, from, shown, effect, extent, &state.outputs);
}

fn window_presentation(
    motion: &mut ShellMotion,
    index: usize,
    window: &DesktopWindow,
) -> WindowVisualTransform {
    let moving = motion.windows[index];
    let mut track = moving.track;
    let moved = moved(
        motion,
        moving.moving,
        moving.since,
        &mut track,
        window_extent(window),
    );
    motion.windows[index].track = track;
    let mut effect = moved.effect;
    // Chrome run draws the effect overlay in front of surfaces, so omit it on the window.
    if motion.overlaid.contains(&window.id) {
        if let Some(effect) = &mut effect {
            effect.overlay = None;
        }
    }
    WindowVisualTransform {
        opacity: moved.opacity,
        scale: moved.scale,
        pivot: moved.pivot,
        translation: moved.translation,
        effect,
        track: moved.track,
        deform: moved.deform,
        ..window_transform(window.id)
    }
}

fn anchored(rectangle: Rect, anchor: [f32; 2]) -> [f32; 2] {
    [
        rectangle.x as f32 + rectangle.width as f32 * anchor[0],
        rectangle.y as f32 + rectangle.height as f32 * anchor[1],
    ]
}

/// Fallback for `end_chrome_run` when chrome cannot run as a broker track: lays moved solids
/// directly and requests the next frame since they only advance on recomposition.
pub(super) fn present_window_chrome(
    solids: &mut Vec<SolidSceneElement>,
    from: usize,
    state: &DesktopState,
    window: u64,
) {
    if from >= solids.len() {
        return;
    }
    let presented = MOTION.with(|motion| {
        let motion = &mut *motion.borrow_mut();
        let moving = *motion
            .windows
            .iter()
            .find(|moving| moving.window == window)?;
        let drawn = state
            .windows
            .iter()
            .find(|candidate| candidate.id == window)?;
        if transition_of(moving.moving).is_some() {
            motion.redraw_in(frame_micros());
        }
        let elapsed = motion.now.saturating_sub(moving.since);
        let extent = window_extent(drawn);
        let seen = match moving.moving {
            WindowMove::Morphing(morphed) => Some(morphed.seen(elapsed)),
            _ => None,
        };
        Some((
            part_presented(moving.moving, Part::Chrome, elapsed),
            effect_after(moving.moving, elapsed),
            extent,
            seen,
            window_bend::bend(extent, moving.since, None, elapsed, |elapsed| {
                bend_after(moving.moving, elapsed)
            }),
        ))
    });
    let Some((shown, effect, extent, seen, bent)) = presented.or_else(|| {
        // A private buffer can arrive before the next desktop reply.
        // Unlike a separate chrome run, pre-bent solids cannot be
        // straightened by the broker at that boundary.
        if window_bend::uses_fabric(window) || window_bend::concertina_solid_chrome(window) {
            return None;
        }
        let bent = window_bend::bent_presentation(window)?;
        let drawn = state
            .windows
            .iter()
            .find(|candidate| candidate.id == window)?;
        let unit = SCENE_UNITS_PER_PIXEL as f32;
        MOTION.with(|motion| motion.borrow_mut().redraw_in(frame_micros()));
        Some((
            Presented {
                opacity: f32::from(bent.now.opacity) / 1000.0,
                scale: bent.now.scale.map(|value| value as f32 / 1000.0),
                offset: bent.now.translation.map(|value| value as f32 / unit),
                anchor: Presented::IDENTITY.anchor,
            },
            None,
            window_extent(drawn),
            None,
            bent.standing,
        ))
    }) else {
        return;
    };
    if let Some(bent) = &bent {
        window_bend::bend_solids(solids, from, bent);
        // Broker rejects elements spanning screen seams or edges, so clip bent solids first.
        clip_elements_from(solids, from, &state.outputs);
    }
    present_moved_solids(solids, from, shown, effect, extent, &state.outputs);
    // A morph's chrome is cut to the rectangle the window is seen on, as
    // its program cuts the window.
    if let Some([left, top, right, bottom]) = seen {
        let seen = Rect {
            x: left.floor() as i32,
            y: top.floor() as i32,
            width: (right.ceil() - left.floor()).max(0.0) as i32,
            height: (bottom.ceil() - top.floor()).max(0.0) as i32,
        };
        clip_elements_from(solids, from, &[seen]);
    }
}

/// Lays every solid composed since `from` at the presentation `shown` of
/// something standing over `extent`, drawn through `effect` at its progress
/// unless the composition gave that up to fit ([`MovingChrome`]).
fn present_moved_solids(
    solids: &mut Vec<SolidSceneElement>,
    from: usize,
    shown: Presented,
    effect: Option<(Effect, f32, f32)>,
    extent: Rect,
    outputs: &[Rect],
) {
    let effect = effect.filter(|_| moving_chrome_takes_its_effect());
    if shown == Presented::IDENTITY && effect.is_none() {
        return;
    }
    let unit = f64::from(SCENE_UNITS_PER_PIXEL);
    let scale = shown.scale.map(f64::from);
    let pivot =
        anchored(extent, shown.anchor).map(|value| (f64::from(value) * unit).round() as i64);
    let offset = scene_offset(shown.offset);
    present_solids(
        solids,
        from,
        shown.opacity,
        scale,
        pivot,
        offset,
        outputs,
        None,
    );
    if let Some((effect, progress, seconds)) = effect {
        let map = |value: i64, axis: usize| {
            pivot[axis] as f64 + (value - pivot[axis]) as f64 * scale[axis] + offset[axis] as f64
        };
        let unit = i64::from(SCENE_UNITS_PER_PIXEL);
        let (left, top) = (
            map(i64::from(extent.x) * unit, 0),
            map(i64::from(extent.y) * unit, 1),
        );
        let (right, bottom) = (
            map(i64::from(extent.right()) * unit, 0),
            map(i64::from(extent.bottom()) * unit, 1),
        );
        affect_solids(
            solids,
            from,
            effect,
            Moment {
                size: [extent.width as f32, extent.height as f32],
                progress,
                seconds,
            },
            [left, top, right - left, bottom - top],
        );
    }
}

pub(super) fn begin_chrome_run(
    solids: &mut Vec<SolidSceneElement>,
    state: &DesktopState,
    window: u64,
) -> Option<usize> {
    (window_moving(state, window) && presents_runs(solids)).then(|| begin_run(solids))
}

pub(super) fn end_chrome_run(
    solids: &mut Vec<SolidSceneElement>,
    from: usize,
    state: &DesktopState,
    window: u64,
) {
    let presentation = MOTION
        .with(|motion| {
            let motion = &mut *motion.borrow_mut();
            let index = motion
                .windows
                .iter()
                .position(|moving| moving.window == window)?;
            let drawn = state
                .windows
                .iter()
                .find(|candidate| candidate.id == window)?;
            let moving = motion.windows[index];
            // A morph's chrome is unseen while the window holds, so it rides a
            // track of its own; everything else's rides the window's.
            let morphing = matches!(moving.moving, WindowMove::Morphing(_));
            let mut track = if morphing {
                moving.chrome
            } else {
                moving.track
            };
            let moved = moved_part(
                motion,
                moving.moving,
                moving.since,
                &mut track,
                window_extent(drawn),
                Part::Chrome,
            );
            if morphing {
                motion.windows[index].chrome = track;
            } else {
                motion.windows[index].track = track;
            }
            if moved
                .effect
                .as_ref()
                .is_some_and(|effect| effect.overlay.is_some())
            {
                motion.overlaid.insert(window);
            }
            Some(presentation_of(moved))
        })
        .or_else(|| {
            window_bend::bent_presentation(window).map(|bent| ScenePresentation {
                solid_elements: [0, 0],
                opacity: bent.opacity,
                scale: bent.scale,
                pivot: bent.pivot,
                translation: bent.translation,
                effect: None,
                track: Some(bent.track),
                deform: bent.deform,
            })
        });
    match presentation {
        Some(presentation) => {
            end_run_at(solids, from, None, presentation, None);
        }
        // The window stood still after all: its chrome stays where it was
        // drawn, behind a marker that draws nothing.
        None => abandon_run(solids),
    }
}

fn presentation_of(moved: Moved) -> ScenePresentation {
    ScenePresentation {
        solid_elements: [0, 0],
        opacity: moved.opacity,
        scale: moved.scale,
        pivot: moved.pivot,
        translation: moved.translation,
        effect: moved.effect,
        track: moved.track,
        deform: moved.deform,
    }
}

const MOST_EFFECT_PIECES: f64 = 600.0;

/// Solids use premultiplied alpha, so cap RGB channels to alpha after additive effect tinting.
fn affect_solids(
    solids: &mut Vec<SolidSceneElement>,
    from: usize,
    effect: Effect,
    moment: Moment,
    frame: [f64; 4],
) {
    if frame[2] <= 0.0 || frame[3] <= 0.0 {
        return;
    }
    let unit = f64::from(SCENE_UNITS_PER_PIXEL);
    let composed = solids.split_off(from.min(solids.len()));
    for element in composed {
        let rectangle = element.rectangle;
        let area = f64::from(rectangle.width) * f64::from(rectangle.height);
        let cell = (6.0 * unit).max((area / MOST_EFFECT_PIECES).sqrt());
        let columns = (f64::from(rectangle.width) / cell).ceil().max(1.0) as i64;
        let rows = (f64::from(rectangle.height) / cell).ceil().max(1.0) as i64;
        let cut = |start: i32, length: i32, count: i64, index: i64| {
            i64::from(start) + i64::from(length) * index / count
        };
        for row in 0..rows {
            for column in 0..columns {
                let (left, right) = (
                    cut(rectangle.x, rectangle.width, columns, column),
                    cut(rectangle.x, rectangle.width, columns, column + 1),
                );
                let (top, bottom) = (
                    cut(rectangle.y, rectangle.height, rows, row),
                    cut(rectangle.y, rectangle.height, rows, row + 1),
                );
                if right <= left || bottom <= top {
                    continue;
                }
                let point = [
                    (((left + right) as f64 / 2.0 - frame[0]) / frame[2]) as f32,
                    (((top + bottom) as f64 / 2.0 - frame[1]) / frame[3]) as f32,
                ];
                let colour = element.rgba.map(|channel| f32::from(channel) / 255.0);
                let within = |at: [f32; 2]| {
                    let x = frame[0] + f64::from(at[0]) * frame[2];
                    let y = frame[1] + f64::from(at[1]) * frame[3];
                    if x >= f64::from(rectangle.x)
                        && y >= f64::from(rectangle.y)
                        && x <= f64::from(rectangle.x) + f64::from(rectangle.width)
                        && y <= f64::from(rectangle.y) + f64::from(rectangle.height)
                    {
                        colour
                    } else {
                        [0.0; 4]
                    }
                };
                let [red, green, blue, alpha] = effect
                    .apply_at(point, moment, colour, within)
                    .map(|channel| (channel * 255.0).round().clamp(0.0, 255.0) as u8);
                if alpha == 0 {
                    continue;
                }
                let shown = [red.min(alpha), green.min(alpha), blue.min(alpha), alpha];
                let (Ok(x), Ok(y), Ok(width), Ok(height)) = (
                    i32::try_from(left),
                    i32::try_from(top),
                    i32::try_from(right - left),
                    i32::try_from(bottom - top),
                ) else {
                    continue;
                };
                solids.push(SolidSceneElement {
                    rectangle: SceneRect {
                        x,
                        y,
                        width,
                        height,
                    },
                    rgba: shown,
                    pointer_opaque: element.pointer_opaque,
                });
            }
        }
    }
}

#[cfg(test)]
pub(super) fn affect_solids_for_tests(
    solids: &mut Vec<SolidSceneElement>,
    from: usize,
    effect: Effect,
    progress: f32,
    frame: [f64; 4],
    size: [f32; 2],
) {
    affect_solids(
        solids,
        from,
        effect,
        Moment {
            size,
            progress,
            seconds: 0.0,
        },
        frame,
    );
}

struct Flourishing {
    reveal: Reveal,
    moving: WindowMove,
    since: u64,
    extent: Rect,
    /// Where its button on the bar stands relative to its own centre, for a
    /// window on its way to or from that button.
    toward: Option<[f32; 2]>,
    track: FlourishTrack,
}

#[derive(Clone, Copy)]
enum FlourishTrack {
    Window(usize),
    Launch(usize),
}

/// Draws non-particle window flourishes (over windows, below shell bars/menus/panels; burn embers
/// use `particles::declare`). PaperRoll runs on a broker track; shape-changing flourishes redraw
/// each frame and request the next.
pub(super) fn push_window_flourishes(elements: &mut Vec<SolidSceneElement>, state: &DesktopState) {
    let subjects = MOTION.with(|motion| {
        let motion = &*motion.borrow();
        let windows = motion
            .windows
            .iter()
            .enumerate()
            .filter_map(|(index, moving)| {
                let reveal = window_reveal(moving.moving)?;
                let window = state
                    .windows
                    .iter()
                    .find(|window| window.id == moving.window)?;
                let toward = match moving.moving {
                    WindowMove::Minimising { toward, .. }
                    | WindowMove::Unminimising { toward, .. } => Some(toward),
                    _ => None,
                };
                Some(Flourishing {
                    reveal,
                    moving: moving.moving,
                    since: moving.since,
                    extent: window_extent(window),
                    toward,
                    track: FlourishTrack::Window(index),
                })
            });
        let launches = motion
            .launches
            .iter()
            .enumerate()
            .filter_map(|(index, launch)| {
                let moving = match launch.moving {
                    LaunchMove::Opening(Some(reveal)) => WindowMove::Opening(reveal),
                    LaunchMove::Leaving(reveal) => WindowMove::Closing {
                        reveal,
                        asked: None,
                    },
                    LaunchMove::Opening(None) | LaunchMove::HandingOver { .. } => return None,
                };
                launch_frame_in_sight(state, &launch.frame).then(|| Flourishing {
                    reveal: window_reveal(moving).expect("a frame opens or leaves by a reveal"),
                    moving,
                    since: launch.since,
                    extent: launch.frame.rectangle,
                    toward: None,
                    track: FlourishTrack::Launch(index),
                })
            });
        windows
            .chain(launches)
            .filter(|subject| {
                !matches!(
                    subject.reveal.flourish,
                    Flourish::None | Flourish::Unknown | Flourish::Embers
                )
            })
            .collect::<Vec<_>>()
    });
    for subject in subjects {
        let Some(transition) = transition_of(subject.moving) else {
            continue;
        };
        let elapsed = MOTION
            .with(|motion| motion.borrow().now)
            .saturating_sub(subject.since);
        if transition.done(elapsed) {
            continue;
        }
        if subject.reveal.flourish == Flourish::PaperRoll && presents_runs(elements) {
            present_paper_roll(elements, state, &subject, elapsed, transition);
            continue;
        }
        // A cushion shows nothing until its window lands: the desktop asks
        // only for the moment it does.
        if subject.reveal.flourish == Flourish::Cushion {
            match landing_starts(&subject) {
                None => continue,
                Some(start) if elapsed < start => {
                    MOTION.with(|motion| motion.borrow_mut().redraw_in(start - elapsed));
                    continue;
                }
                Some(_) => {}
            }
        }
        MOTION.with(|motion| motion.borrow_mut().redraw_in(FLOURISH_FRAME_MICROS));
        let (shown, progress, frame) = flourish_pose(&subject, elapsed);
        let mut painter = ScenePainter::solids(elements, OutputGrid::under(state, state.pointer))
            .clipped_to(&state.outputs);
        match subject.reveal.flourish {
            Flourish::CrtLine => crt_line(&mut painter, frame, shown, progress),
            Flourish::PaperRoll => paper_roll(&mut painter, frame, subject.reveal.effect, progress),
            // Embers fly as particles the broker draws by itself
            // (`particles::declare`).
            Flourish::Brackets => {
                let (rectangle, strength) = brackets_at(&subject, elapsed, frame, progress);
                brackets(&mut painter, rectangle, strength);
            }
            Flourish::Beam => {
                if let Some(toward) = subject.toward {
                    let centre = centre_of(subject.extent);
                    beam(
                        &mut painter,
                        frame,
                        [centre[0] + toward[0], centre[1] + toward[1]],
                        progress,
                    );
                }
            }
            Flourish::Cushion => cushion(&mut painter, frame, landing(&subject, elapsed, progress)),
            Flourish::Cathedral => {
                cathedral_flourish(&mut painter, &subject, elapsed, frame, progress)
            }
            Flourish::Embers | Flourish::None | Flourish::Unknown => {}
        }
    }
}

/// Returns `(presented, progress, [left, top, right, bottom])` in logical pixels at `elapsed`;
/// `progress` uses the effect if present, otherwise the transition.
fn flourish_pose(subject: &Flourishing, elapsed: u64) -> (Presented, f32, [f32; 4]) {
    if let WindowMove::Morphing(morphed) = subject.moving {
        let at = morphed.at(elapsed);
        return (
            morphed.morph.pose().at(at.shown),
            at.shown,
            morphed.seen(elapsed),
        );
    }
    let shown = presented_after(subject.moving, elapsed);
    let progress = effect_after(subject.moving, elapsed)
        .map(|(_, progress, _)| progress)
        .unwrap_or_else(|| {
            let eased = subject.reveal.transition().eased(elapsed);
            match subject.moving {
                WindowMove::Closing { .. } | WindowMove::Minimising { .. } => 1.0 - eased,
                _ => eased,
            }
        });
    let extent = subject.extent;
    let pivot = anchored(extent, shown.anchor);
    let place = |value: f32, axis: usize| {
        pivot[axis] + (value - pivot[axis]) * shown.scale[axis] + shown.offset[axis]
    };
    let frame = [
        place(extent.x as f32, 0),
        place(extent.y as f32, 1),
        place(extent.right() as f32, 0),
        place(extent.bottom() as f32, 1),
    ];
    (shown, progress, frame)
}

/// Draws the paper roll at its track's first sample and hands it to the broker; subsequent track
/// samples scale and translate that initial run around its center.
fn present_paper_roll(
    elements: &mut Vec<SolidSceneElement>,
    state: &DesktopState,
    subject: &Flourishing,
    elapsed: u64,
    transition: Transition,
) {
    let start = MOTION.with(|motion| {
        let motion = &mut *motion.borrow_mut();
        let slot = match subject.track {
            FlourishTrack::Window(index) => &mut motion.windows[index].flourish,
            FlourishTrack::Launch(index) => &mut motion.launches[index].flourish,
        };
        let mut track = *slot;
        let start = motion.track(&mut track, elapsed);
        match subject.track {
            FlourishTrack::Window(index) => motion.windows[index].flourish = track,
            FlourishTrack::Launch(index) => motion.launches[index].flourish = track,
        }
        start
    });
    let effect = subject.reveal.effect;
    let roll_at = |elapsed: u64| {
        let (_, progress, frame) = flourish_pose(subject, elapsed);
        roll_rectangle(frame, effect, progress)
    };
    let Some(first) = roll_at(start.from) else {
        return;
    };
    let unit = SCENE_UNITS_PER_PIXEL as f32;
    let middle = |rectangle: [f32; 4]| {
        [
            (rectangle[0] + rectangle[2]) / 2.0,
            (rectangle[1] + rectangle[3]) / 2.0,
        ]
    };
    let pivot = middle(first);
    let pose = |elapsed: u64| match roll_at(elapsed) {
        Some(rectangle) => {
            let centre = middle(rectangle);
            PresentationSample {
                opacity: 1_000,
                scale: [0, 1].map(|axis| {
                    let (now, then) = (
                        rectangle[axis + 2] - rectangle[axis],
                        first[axis + 2] - first[axis],
                    );
                    ((now / then.max(0.001)) * 1_000.0)
                        .round()
                        .clamp(1.0, 8_000.0) as u32
                }),
                translation: [0, 1]
                    .map(|axis| ((centre[axis] - pivot[axis]) * unit).round() as i32),
                progress: 0,
            }
        }
        None => PresentationSample {
            opacity: 0,
            scale: [1_000, 1_000],
            translation: [0, 0],
            progress: 0,
        },
    };
    let track = sampled_track(start, transition.duration_micros(), pose);
    let now = pose(elapsed);
    let run = begin_run(elements);
    {
        let (_, progress, frame) = flourish_pose(subject, start.from);
        let mut painter = ScenePainter::solids(elements, OutputGrid::under(state, state.pointer))
            .clipped_to(&state.outputs);
        paper_roll(&mut painter, frame, effect, progress);
    }
    end_run_at(
        elements,
        run,
        None,
        ScenePresentation {
            solid_elements: [0, 0],
            opacity: now.opacity,
            scale: now.scale,
            pivot: pivot.map(|value| (value * unit).round() as i32),
            translation: now.translation,
            effect: None,
            track: Some(track),
            deform: None,
        },
        Some(false),
    );
}

fn painted_area(left: f32, top: f32, right: f32, bottom: f32) -> skin::Area {
    let (x, y) = (left.floor() as i32, top.floor() as i32);
    skin::Area::new(
        x,
        y,
        (right.ceil() as i32 - x).max(1),
        (bottom.ceil() as i32 - y).max(1),
    )
}

fn crt_line(painter: &mut impl skin::Painter, frame: [f32; 4], shown: Presented, progress: f32) {
    let flat = 1.0 - (shown.scale[1] / 0.2).clamp(0.0, 1.0);
    let strength = flat * (progress * 8.0).clamp(0.0, 1.0);
    if strength <= 0.0 {
        return;
    }
    let middle = (frame[1] + frame[3]) / 2.0;
    let thickness = (frame[3] - frame[1]).max(2.0);
    let area = painted_area(
        frame[0],
        middle - thickness / 2.0,
        frame[2].max(frame[0] + 2.0),
        middle + thickness / 2.0,
    );
    let ring = ink(focus_border_rgba());
    let core = faded(
        mix_colors(ring, ThemeColor::rgb(255, 255, 255), 0.6),
        strength,
    );
    painter.shaped(&skin::Shaped {
        area,
        corners: skin::Corners::SQUARE,
        fill: skin::Fill::Solid(core),
        edge: None,
        glow: Some(skin::Glow {
            offset: [0.0, 0.0],
            blur: 14.0,
            spread: 2.0,
            color: faded(ring, 0.8 * strength),
        }),
    });
}

fn roll_rectangle(frame: [f32; 4], effect: Option<Effect>, progress: f32) -> Option<[f32; 4]> {
    roll_geometry(frame, effect, progress).map(|(rectangle, _)| rectangle)
}

fn roll_geometry(
    frame: [f32; 4],
    effect: Option<Effect>,
    progress: f32,
) -> Option<([f32; 4], bool)> {
    if progress >= 1.0 {
        return None;
    }
    let direction = effect
        .filter(|effect| effect.kind == window_effect::Kind::Wipe)
        .map_or(0.0, |effect| effect.values[0]);
    let thickness = 6.0 + 16.0 * (1.0 - progress);
    let across = direction > 1.5;
    let (from, to) = if across {
        (frame[0], frame[2])
    } else {
        (frame[1], frame[3])
    };
    let front = if direction > 2.5 || (direction > 0.5 && direction < 1.5) {
        to - (to - from) * progress
    } else {
        from + (to - from) * progress
    };
    Some((
        if across {
            [
                front - thickness / 2.0,
                frame[1] - 2.0,
                front + thickness / 2.0,
                frame[3] + 2.0,
            ]
        } else {
            [
                frame[0] - 2.0,
                front - thickness / 2.0,
                frame[2] + 2.0,
                front + thickness / 2.0,
            ]
        },
        across,
    ))
}

fn paper_roll(
    painter: &mut impl skin::Painter,
    frame: [f32; 4],
    effect: Option<Effect>,
    progress: f32,
) {
    let Some((rectangle, across)) = roll_geometry(frame, effect, progress) else {
        return;
    };
    let light = ink(panel_rgba());
    let shade = mix_colors(light, ink(panel_edge_rgba()), 0.85);
    let area = painted_area(rectangle[0], rectangle[1], rectangle[2], rectangle[3]);
    let (start, end) = if across {
        ([0.0, 0.5], [1.0, 0.5])
    } else {
        ([0.5, 0.0], [0.5, 1.0])
    };
    let halves = if across {
        let half = area.width / 2;
        [
            skin::Area::new(area.x, area.y, half, area.height),
            skin::Area::new(area.x + half, area.y, area.width - half, area.height),
        ]
    } else {
        let half = area.height / 2;
        [
            skin::Area::new(area.x, area.y, area.width, half),
            skin::Area::new(area.x, area.y + half, area.width, area.height - half),
        ]
    };
    for (index, half) in halves.into_iter().enumerate() {
        let colors = if index == 0 {
            [shade, light]
        } else {
            [light, shade]
        };
        painter.shaped(&skin::Shaped {
            area: half,
            corners: skin::Corners::SQUARE,
            fill: skin::Fill::Linear {
                from: start,
                to: end,
                colors,
            },
            edge: None,
            glow: (index == 1).then_some(skin::Glow {
                offset: if across { [3.0, 0.0] } else { [0.0, 3.0] },
                blur: 8.0,
                spread: 0.0,
                color: ThemeColor::rgba(0, 0, 0, 72),
            }),
        });
    }
}

fn brackets_at(
    subject: &Flourishing,
    elapsed: u64,
    frame: [f32; 4],
    progress: f32,
) -> ([f32; 4], f32) {
    let grown = |rectangle: [f32; 4], by: f32| {
        [
            rectangle[0] - by,
            rectangle[1] - by,
            rectangle[2] + by,
            rectangle[3] + by,
        ]
    };
    let edges = |rectangle: Rect| {
        [
            rectangle.x as f32,
            rectangle.y as f32,
            rectangle.right() as f32,
            rectangle.bottom() as f32,
        ]
    };
    if let WindowMove::Morphing(morphed) = subject.moving {
        let hold = morphed.hold_micros();
        if elapsed < hold {
            let locked = elapsed as f32 / hold.max(1) as f32;
            return (grown(edges(morphed.from), (1.0 - locked) * 18.0), locked);
        }
        let travel = morphed.morph.transition();
        let along = travel.fraction(elapsed - hold);
        let ahead = Easing::Curve(Curve::EaseOutCubic).apply((along * 1.6).min(1.0));
        let (from, to) = (edges(morphed.from), edges(morphed.to));
        let place: [f32; 4] =
            std::array::from_fn(|edge| from[edge] + (to[edge] - from[edge]) * ahead);
        let strength = if hold == 0 {
            (along * 6.0).min(1.0)
        } else {
            1.0
        } * (1.0 - ((along - 0.8) / 0.2).clamp(0.0, 1.0));
        return (place, strength);
    }
    (
        grown(frame, (1.0 - progress) * 22.0),
        (progress * 4.0).min(1.0) * ((1.0 - progress) * 3.0).min(1.0),
    )
}

fn brackets(painter: &mut impl skin::Painter, rectangle: [f32; 4], strength: f32) {
    if strength <= 0.01 {
        return;
    }
    let [left, top, right, bottom] = rectangle;
    let arm = (((right - left).min(bottom - top)) * 0.2).clamp(6.0, 28.0);
    let thick = 2.5;
    let ring = ink(focus_border_rgba());
    let core = faded(
        mix_colors(ring, ThemeColor::rgb(255, 255, 255), 0.45),
        strength,
    );
    let glow = faded(ring, 0.7 * strength);
    for (x, y, across, down) in [
        (left, top, 1.0, 1.0),
        (right, top, -1.0, 1.0),
        (right, bottom, -1.0, -1.0),
        (left, bottom, 1.0, -1.0),
    ] {
        for (width, height) in [(arm * across, thick * down), (thick * across, arm * down)] {
            let (x0, x1) = (x.min(x + width), x.max(x + width));
            let (y0, y1) = (y.min(y + height), y.max(y + height));
            painter.shaped(&skin::Shaped {
                area: painted_area(x0, y0, x1, y1),
                corners: skin::Corners::SQUARE,
                fill: skin::Fill::Solid(core),
                edge: None,
                glow: Some(skin::Glow {
                    offset: [0.0, 0.0],
                    blur: 8.0,
                    spread: 1.0,
                    color: glow,
                }),
            });
        }
    }
}

const BEAM_POINTS: u32 = 24;

fn beam(painter: &mut impl skin::Painter, frame: [f32; 4], button: [f32; 2], progress: f32) {
    let strength = (progress * (1.0 - progress) * 4.0).clamp(0.0, 1.0);
    if strength <= 0.02 {
        return;
    }
    let from = [(frame[0] + frame[2]) / 2.0, (frame[1] + frame[3]) / 2.0];
    let ring = ink(focus_border_rgba());
    let light = mix_colors(ring, ThemeColor::rgb(255, 255, 255), 0.6);
    let reach = (1.0 - progress).clamp(0.0, 1.0);
    for index in 0..BEAM_POINTS {
        let along = index as f32 / (BEAM_POINTS - 1) as f32;
        let at = along * (0.25 + 0.75 * reach);
        let x = from[0] + (button[0] - from[0]) * at;
        let y = from[1] + (button[1] - from[1]) * at;
        let size = 2.0 + 4.0 * along;
        let shine = strength * (0.25 + 0.75 * along);
        painter.shaped(&skin::Shaped {
            area: painted_area(
                x - size / 2.0,
                y - size / 2.0,
                x + size / 2.0,
                y + size / 2.0,
            ),
            corners: skin::Corners::all(skin::Corner::Round(size / 2.0)),
            fill: skin::Fill::Solid(faded(light, shine)),
            edge: None,
            glow: Some(skin::Glow {
                offset: [0.0, 0.0],
                blur: 10.0,
                spread: 1.0,
                color: faded(ring, 0.6 * shine),
            }),
        });
    }
}

fn cathedral_jewels() -> [ThemeColor; 5] {
    let ruby = ink(shell_rgba(|palette| palette.status.error));
    let gold = ink(shell_rgba(|palette| palette.status.warning));
    let emerald = ink(shell_rgba(|palette| palette.seed));
    let sapphire = ink(focus_border_rgba());
    let amethyst = mix_colors(sapphire, ruby, 0.50);
    [ruby, gold, emerald, sapphire, amethyst]
}

fn cathedral_flourish(
    painter: &mut impl skin::Painter,
    subject: &Flourishing,
    elapsed: u64,
    frame: [f32; 4],
    progress: f32,
) {
    let jewels = cathedral_jewels();
    let gold = jewels[1];
    let bright_gold = mix_colors(gold, ThemeColor::rgb(255, 255, 255), 0.42);
    if let Some(toward) = subject.toward {
        let strength = (progress * (1.0 - progress) * 4.0).clamp(0.0, 1.0);
        if strength <= 0.02 {
            return;
        }
        let centre = centre_of(subject.extent);
        let button = [centre[0] + toward[0], centre[1] + toward[1]];
        let from = [(frame[0] + frame[2]) / 2.0, (frame[1] + frame[3]) / 2.0];
        let dx = button[0] - from[0];
        let dy = button[1] - from[1];
        let dist = dx.hypot(dy).max(1.0);
        let perp = [-dy / dist, dx / dist];
        let reach = (1.0 - progress).clamp(0.0, 1.0);
        let count = 20_u32;
        for index in 0..count {
            let along = index as f32 / (count - 1) as f32;
            let at = along * (0.28 + 0.72 * reach);
            let lane = (index % 3) as f32 - 1.0;
            let bow = (at * std::f32::consts::PI).sin() * lane * (14.0 * (1.0 - 0.55 * along));
            let x = from[0] + dx * at + perp[0] * bow;
            let y = from[1] + dy * at + perp[1] * bow;
            let size = 3.5 + 4.5 * along;
            let shine = strength * (0.30 + 0.70 * along);
            let jewel = jewels[(index as usize) % jewels.len()];
            let core = mix_colors(jewel, ThemeColor::rgb(255, 255, 255), 0.45);
            painter.shaped(&skin::Shaped {
                area: painted_area(
                    x - size / 2.0,
                    y - size / 2.0,
                    x + size / 2.0,
                    y + size / 2.0,
                ),
                corners: skin::Corners::all(skin::Corner::Cut(size / 2.0)),
                fill: skin::Fill::Solid(faded(core, shine)),
                edge: Some(skin::Edge {
                    width: 1.0,
                    color: faded(bright_gold, 0.75 * shine),
                }),
                glow: Some(skin::Glow {
                    offset: [0.0, 0.0],
                    blur: 10.0,
                    spread: 1.0,
                    color: faded(jewel, 0.65 * shine),
                }),
            });
        }
        let crown = 6.0 + 4.0 * strength;
        painter.shaped(&skin::Shaped {
            area: painted_area(
                button[0] - crown / 2.0,
                button[1] - crown / 2.0,
                button[0] + crown / 2.0,
                button[1] + crown / 2.0,
            ),
            corners: skin::Corners::all(skin::Corner::Cut(crown / 2.0)),
            fill: skin::Fill::Solid(faded(bright_gold, strength)),
            edge: None,
            glow: Some(skin::Glow {
                offset: [0.0, 0.0],
                blur: 12.0,
                spread: 1.5,
                color: faded(gold, 0.75 * strength),
            }),
        });
        return;
    }

    let (rectangle, strength) = brackets_at(subject, elapsed, frame, progress);
    if strength <= 0.01 {
        return;
    }
    let [left, top, right, bottom] = rectangle;
    let arm = (((right - left).min(bottom - top)) * 0.18).clamp(8.0, 26.0);
    let thick = 2.5;
    let corner_jewels = [jewels[0], jewels[3], jewels[4], jewels[2]];
    for (idx, (x, y, across, down)) in [
        (left, top, 1.0, 1.0),
        (right, top, -1.0, 1.0),
        (right, bottom, -1.0, -1.0),
        (left, bottom, 1.0, -1.0),
    ]
    .into_iter()
    .enumerate()
    {
        let jewel = corner_jewels[idx];
        for (width, height) in [(arm * across, thick * down), (thick * across, arm * down)] {
            let (x0, x1) = (x.min(x + width), x.max(x + width));
            let (y0, y1) = (y.min(y + height), y.max(y + height));
            painter.shaped(&skin::Shaped {
                area: painted_area(x0, y0, x1, y1),
                corners: skin::Corners::all(skin::Corner::Cut(1.0)),
                fill: skin::Fill::Solid(faded(bright_gold, strength)),
                edge: None,
                glow: Some(skin::Glow {
                    offset: [0.0, 0.0],
                    blur: 9.0,
                    spread: 1.0,
                    color: faded(gold, 0.65 * strength),
                }),
            });
        }
        let gem = 9.0;
        let gem_core = mix_colors(jewel, ThemeColor::rgb(255, 255, 255), 0.35);
        painter.shaped(&skin::Shaped {
            area: painted_area(x - gem / 2.0, y - gem / 2.0, x + gem / 2.0, y + gem / 2.0),
            corners: skin::Corners::all(skin::Corner::Cut(gem / 2.0)),
            fill: skin::Fill::Solid(faded(gem_core, strength)),
            edge: Some(skin::Edge {
                width: 1.0,
                color: faded(bright_gold, 0.9 * strength),
            }),
            glow: Some(skin::Glow {
                offset: [0.0, 0.0],
                blur: 11.0,
                spread: 1.0,
                color: faded(jewel, 0.70 * strength),
            }),
        });
    }
}

fn landing(subject: &Flourishing, elapsed: u64, progress: f32) -> f32 {
    let arriving = match subject.moving {
        WindowMove::Morphing(morphed) => !morphed.at(elapsed).holding,
        WindowMove::Opening(_) | WindowMove::Unminimising { .. } => true,
        _ => false,
    };
    if !arriving {
        return 0.0;
    }
    let fraction = match subject.moving {
        WindowMove::Morphing(morphed) => morphed
            .morph
            .transition()
            .fraction(elapsed.saturating_sub(morphed.hold_micros())),
        _ => subject.reveal.transition().fraction(elapsed),
    };
    let _ = progress;
    let touch = ((fraction - LANDING_FROM) / 0.3).clamp(0.0, 1.0);
    let rest = ((fraction - 0.75) / 0.25).clamp(0.0, 1.0);
    touch * (1.0 - rest)
}

const LANDING_FROM: f32 = 0.45;

fn landing_starts(subject: &Flourishing) -> Option<u64> {
    let into = |duration: u64| (duration as f32 * LANDING_FROM) as u64;
    match subject.moving {
        WindowMove::Morphing(morphed) => {
            Some(morphed.hold_micros() + into(morphed.morph.transition().duration_micros()))
        }
        WindowMove::Opening(_) | WindowMove::Unminimising { .. } => {
            Some(into(subject.reveal.transition().duration_micros()))
        }
        _ => None,
    }
}

const PUFFS: u32 = 3;

fn cushion(painter: &mut impl skin::Painter, frame: [f32; 4], impact: f32) {
    if impact <= 0.02 {
        return;
    }
    let [left, _, right, bottom] = frame;
    let width = right - left;
    let middle = (left + right) / 2.0;
    let spread = width * (0.42 + 0.14 * impact);
    let depth = 6.0 + 8.0 * impact;
    painter.shaped(&skin::Shaped {
        area: painted_area(
            middle - spread,
            bottom - depth / 2.0,
            middle + spread,
            bottom + depth / 2.0,
        ),
        corners: skin::Corners::all(skin::Corner::Round(depth / 2.0)),
        fill: skin::Fill::Solid(ThemeColor::rgba(0, 0, 0, (70.0 * impact) as u8)),
        edge: None,
        glow: Some(skin::Glow {
            offset: [0.0, 2.0],
            blur: 14.0,
            spread: 2.0,
            color: ThemeColor::rgba(0, 0, 0, (60.0 * impact) as u8),
        }),
    });
    let puff = mix_colors(ink(panel_rgba()), ThemeColor::rgb(255, 255, 255), 0.25);
    for side in [-1.0_f32, 1.0] {
        for index in 0..PUFFS {
            let out = 1.0 - impact;
            let reach = 10.0 + 22.0 * out * (1.0 + index as f32 * 0.6);
            let x = if side < 0.0 { left } else { right } + side * reach;
            let y = bottom - 4.0 - out * 10.0 * (index as f32 + 1.0) * 0.7;
            let size = 5.0 + 3.0 * index as f32;
            painter.shaped(&skin::Shaped {
                area: painted_area(
                    x - size / 2.0,
                    y - size / 2.0,
                    x + size / 2.0,
                    y + size / 2.0,
                ),
                corners: skin::Corners::all(skin::Corner::Round(size / 2.0)),
                fill: skin::Fill::Solid(faded(puff, 0.75 * impact)),
                edge: None,
                glow: None,
            });
        }
    }
}

fn faded(colour: ThemeColor, share: f32) -> ThemeColor {
    colour.with_alpha(
        (f32::from(colour.alpha()) * share)
            .round()
            .clamp(0.0, 255.0) as u8,
    )
}

fn mix_colors(from: ThemeColor, to: ThemeColor, toward: f32) -> ThemeColor {
    let [a, b] = [from.to_rgba(), to.to_rgba()];
    let mix = |index: usize| {
        (f32::from(a[index]) + (f32::from(b[index]) - f32::from(a[index])) * toward)
            .round()
            .clamp(0.0, 255.0) as u8
    };
    ThemeColor::rgba(mix(0), mix(1), mix(2), mix(3))
}

/// Whether a surface is on its way onto or off the screen at this moment,
/// which is the only time the detail ladder's rungs for moving surfaces
/// change what a composition draws ([`SceneRungs`]).
pub(super) fn surfaces_in_motion() -> bool {
    MOTION.with(|motion| {
        let motion = &*motion.borrow();
        let now = motion.now;
        let opening = running(|motion| motion.menu_open).is_some_and(|reveal| {
            motion
                .open
                .iter()
                .any(|open| !reveal.transition().done(now.saturating_sub(open.since)))
        });
        opening
            || motion.leaving.iter().any(|leaving| {
                !leaving
                    .reveal
                    .transition()
                    .done(now.saturating_sub(leaving.since))
            })
    })
}

struct OnItsWay {
    shown: Presented,
    track: PresentationTrack,
}

fn revealed(
    motion: &mut ShellMotion,
    start: &mut TrackStart,
    reveal: Reveal,
    elapsed: u64,
    leaving: bool,
) -> OnItsWay {
    let transition = reveal.transition();
    let stands = move |elapsed: u64| {
        let eased = transition.eased(elapsed);
        reveal.at(if leaving { 1.0 - eased } else { eased })
    };
    let start = motion.track(start, elapsed);
    OnItsWay {
        shown: stands(elapsed),
        track: sampled_track(start, transition.duration_micros(), |elapsed| {
            sample_of(stands(elapsed), None)
        }),
    }
}

/// Draws a menu/pop-up via `draw` (passing the moving-surfaces detail rung while opening, else the
/// standing-shell rung) at its opening presentation, and caches it for closing.
pub(super) fn present_surface(
    surface: ShellSurface,
    solids: &mut Vec<SolidSceneElement>,
    rasters: &mut Vec<PendingRasterSceneElement>,
    rungs: SceneRungs,
    outputs: &[Rect],
    draw: impl Fn(&mut SceneLayers<'_>, SceneDetail) + 'static,
) {
    let redraw: Redraw = Rc::new(draw);
    let way = MOTION.with(|motion| {
        let motion = &mut *motion.borrow_mut();
        let now = motion.now;
        let index = motion
            .open
            .iter()
            .position(|open| open.surface == surface)?;
        motion.open[index].redraw = Some(Rc::clone(&redraw));
        let reveal = running(|motion| motion.menu_open)?;
        let elapsed = now.saturating_sub(motion.open[index].since);
        if reveal.transition().done(elapsed) {
            return None;
        }
        let mut track = motion.open[index].track;
        let way = revealed(motion, &mut track, reveal, elapsed, false);
        motion.open[index].track = track;
        Some(way)
    });
    present_drawn(solids, rasters, rungs, outputs, way, None, &*redraw);
}

/// Uses the moving-surfaces rung rather than the surface's original rung so the detail ladder can
/// shed it instead of causing broker refusal on high-scale displays.
pub(super) fn push_leaving_surfaces(
    solids: &mut Vec<SolidSceneElement>,
    rasters: &mut Vec<PendingRasterSceneElement>,
    rungs: SceneRungs,
    outputs: &[Rect],
) {
    let leaving = MOTION.with(|motion| {
        let motion = &mut *motion.borrow_mut();
        let now = motion.now;
        let mut leaving = Vec::new();
        for index in 0..motion.leaving.len() {
            let (since, reveal) = (motion.leaving[index].since, motion.leaving[index].reveal);
            let elapsed = now.saturating_sub(since);
            if reveal.transition().done(elapsed) {
                continue;
            }
            let mut track = motion.leaving[index].track;
            let way = revealed(motion, &mut track, reveal, elapsed, true);
            motion.leaving[index].track = track;
            leaving.push((way, Rc::clone(&motion.leaving[index].redraw)));
        }
        leaving
    });
    for (way, redraw) in leaving {
        present_drawn(
            solids,
            rasters,
            rungs,
            outputs,
            Some(way),
            Some(false),
            &*redraw,
        );
    }
}

/// Draws one notification card through `draw`, at the presentation its
/// arrival has reached while it arrives. Cards arriving together go on
/// along one track, so they reach the broker as one run.
pub(super) fn present_notification(
    solids: &mut Vec<SolidSceneElement>,
    key: &notifications::NotificationKey,
    outputs: &[Rect],
    draw: impl FnOnce(&mut Vec<SolidSceneElement>),
) {
    let way = MOTION.with(|motion| {
        let motion = &mut *motion.borrow_mut();
        let index = motion
            .arriving
            .iter()
            .position(|arriving| arriving.key == *key)?;
        let reveal = running(|motion| motion.notification)?;
        let since = motion.arriving[index].since;
        let elapsed = motion.now.saturating_sub(since);
        if reveal.transition().done(elapsed) {
            return None;
        }
        let shared = motion
            .arriving
            .iter()
            .map(|arriving| (arriving.since, arriving.track))
            .find(|(arrived, track)| {
                *arrived == since
                    && track.id != 0
                    && (motion.handed.contains(&track.id) || motion.given.contains(&track.id))
            })
            .map(|(_, track)| track);
        let mut track = shared.unwrap_or(motion.arriving[index].track);
        let way = revealed(motion, &mut track, reveal, elapsed, false);
        motion.arriving[index].track = track;
        Some(way)
    });
    let from = solids.len();
    let Some(way) = way else {
        draw(solids);
        return;
    };
    if presents_runs(solids) {
        let run = begin_run(solids);
        draw(solids);
        end_run(solids, run, None, way, None);
        return;
    }
    MOTION.with(|motion| motion.borrow_mut().redraw_in(frame_micros()));
    let shown = way.shown;
    entering_presentation(|| draw(solids));
    present_solids(
        solids,
        from,
        shown.opacity,
        shown.scale.map(f64::from),
        anchor_of_range(solids, from, shown.anchor),
        scene_offset(shown.offset),
        outputs,
        None,
    );
}

fn present_drawn(
    solids: &mut Vec<SolidSceneElement>,
    rasters: &mut Vec<PendingRasterSceneElement>,
    rungs: SceneRungs,
    outputs: &[Rect],
    way: Option<OnItsWay>,
    claims: Option<bool>,
    draw: &dyn Fn(&mut SceneLayers<'_>, SceneDetail),
) {
    let (solid_from, raster_from) = (solids.len(), rasters.len());
    let Some(way) = way else {
        draw(
            &mut SceneLayers {
                solids,
                rasters,
                images: rungs.standing.draws_labels_as_images(),
            },
            rungs.standing,
        );
        return;
    };
    if presents_runs(solids) {
        let run = begin_run(solids);
        draw(
            &mut SceneLayers {
                solids,
                rasters,
                images: rungs.standing.draws_labels_as_images(),
            },
            rungs.standing,
        );
        end_run(solids, run, Some((rasters, raster_from)), way, claims);
        return;
    }
    MOTION.with(|motion| motion.borrow_mut().redraw_in(frame_micros()));
    entering_presentation(|| {
        draw(
            &mut SceneLayers {
                solids,
                rasters,
                images: false,
            },
            rungs.moving,
        );
    });
    // Omit raster elements while moving because they stay fixed at their drawn position.
    rasters.truncate(raster_from);
    let shown = way.shown;
    present_solids(
        solids,
        solid_from,
        shown.opacity,
        shown.scale.map(f64::from),
        anchor_of_range(solids, solid_from, shown.anchor),
        scene_offset(shown.offset),
        outputs,
        claims,
    );
}

/// Pushes a minimum-alpha marker solid so preceding elements are not merged into this
/// ScenePresentation run.
fn begin_run(solids: &mut Vec<SolidSceneElement>) -> usize {
    let from = solids.len();
    solids.push(SolidSceneElement {
        rectangle: SceneRect {
            x: 0,
            y: 0,
            width: 1,
            height: 1,
        },
        rgba: POINTER_CLAIM_RGBA,
        pointer_opaque: false,
    });
    open_run(solids, from);
    from
}

fn end_run(
    solids: &mut Vec<SolidSceneElement>,
    from: usize,
    rasters: Option<(&mut Vec<PendingRasterSceneElement>, usize)>,
    way: OnItsWay,
    claims: Option<bool>,
) {
    let pivot = anchor_of_range(solids, from + 1, way.shown.anchor)
        .map(|value| value.clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32);
    let now = sample_of(way.shown, None);
    end_run_at(
        solids,
        from,
        rasters,
        ScenePresentation {
            solid_elements: [0, 0],
            opacity: now.opacity,
            scale: now.scale,
            pivot,
            translation: now.translation,
            effect: None,
            track: Some(way.track),
            deform: None,
        },
        claims,
    );
}

/// Closes the ScenePresentation run with a second invisible marker so following elements stay
/// separate.
fn end_run_at(
    solids: &mut Vec<SolidSceneElement>,
    from: usize,
    rasters: Option<(&mut Vec<PendingRasterSceneElement>, usize)>,
    presentation: ScenePresentation,
    claims: Option<bool>,
) {
    let Some(first) = solids.get(from + 1).map(|solid| solid.rectangle) else {
        solids.truncate(from);
        abandon_run(solids);
        return;
    };
    let marker = SceneRect {
        x: first.x,
        y: first.y,
        width: 1,
        height: 1,
    };
    solids[from].rectangle = marker;
    if claims == Some(false) {
        for solid in &mut solids[from..] {
            solid.pointer_opaque = false;
        }
        if let Some((rasters, raster_from)) = rasters {
            for raster in &mut rasters[raster_from..] {
                raster.pointer_opaque = false;
            }
        }
    }
    solids.push(SolidSceneElement {
        rectangle: marker,
        rgba: POINTER_CLAIM_RGBA,
        pointer_opaque: false,
    });
    present_run(solids, from, presentation);
}

/// Draws a launch placeholder frame with its window's opening transition and effect on a track that
/// `settle_launch_motions` hands over to the window on arrival.
pub(super) fn present_launch_frame(
    elements: &mut Vec<SolidSceneElement>,
    state: &DesktopState,
    frame: &LaunchPlaceholder,
    draw: impl FnOnce(&mut Vec<SolidSceneElement>),
) {
    let on_its_way = MOTION.with(|motion| {
        let motion = &mut *motion.borrow_mut();
        let index = motion
            .launches
            .iter()
            .position(|launch| launch.context == frame.context)?;
        let LaunchMove::Opening(Some(reveal)) = motion.launches[index].moving else {
            return None;
        };
        let since = motion.launches[index].since;
        if reveal.transition().done(motion.now.saturating_sub(since)) {
            return None;
        }
        let mut track = motion.launches[index].track;
        let moved = moved(
            motion,
            WindowMove::Opening(reveal),
            since,
            &mut track,
            frame.rectangle,
        );
        motion.launches[index].track = track;
        let elapsed = motion.now.saturating_sub(since);
        Some((
            presentation_of(moved),
            presented_after(WindowMove::Opening(reveal), elapsed),
            effect_after(WindowMove::Opening(reveal), elapsed),
        ))
    });
    let Some((presentation, shown, effect)) = on_its_way else {
        draw(elements);
        return;
    };
    present_frame_on_its_way(
        elements,
        state,
        frame.rectangle,
        presentation,
        (shown, effect),
        None,
        draw,
    );
}

/// Draws departing launch frames (closing if no window arrived, or fading/travelling into the
/// replacing window; `draw`'s `bool` requests outline-only when the theme has no open transition).
/// None accept pointer input.
pub(super) fn push_departing_launch_frames(
    elements: &mut Vec<SolidSceneElement>,
    state: &DesktopState,
    draw: impl Fn(&mut Vec<SolidSceneElement>, &LaunchPlaceholder, bool),
) {
    let departing =
        MOTION.with(|motion| {
            let motion = &mut *motion.borrow_mut();
            let mut departing = Vec::new();
            for index in 0..motion.launches.len() {
                let launch = motion.launches[index].clone();
                if !launch_frame_in_sight(state, &launch.frame) {
                    continue;
                }
                let elapsed = motion.now.saturating_sub(launch.since);
                match launch.moving {
                    LaunchMove::Opening(_) => {}
                    LaunchMove::Leaving(reveal) => {
                        if reveal.transition().done(elapsed) {
                            continue;
                        }
                        let leaving = WindowMove::Closing {
                            reveal,
                            asked: None,
                        };
                        let mut track = launch.track;
                        let moved = moved(
                            motion,
                            leaving,
                            launch.since,
                            &mut track,
                            launch.frame.rectangle,
                        );
                        motion.launches[index].track = track;
                        departing.push((
                            launch.frame,
                            presentation_of(moved),
                            (
                                presented_after(leaving, elapsed),
                                effect_after(leaving, elapsed),
                            ),
                            false,
                        ));
                    }
                    LaunchMove::HandingOver {
                        handover,
                        window,
                        fades,
                    } => {
                        if handover.done(elapsed) {
                            continue;
                        }
                        let Some(standing) = state.windows.iter().find(|candidate| {
                            candidate.id == window && candidate.presentation.shown
                        }) else {
                            continue;
                        };
                        let opening = motion
                            .windows
                            .iter()
                            .find(|moving| moving.window == window)
                            .copied();
                        let mut track = launch.track;
                        let start = motion.track(&mut track, elapsed);
                        motion.launches[index].track = track;
                        let handing = HandOver {
                            handover,
                            fades,
                            since: launch.since,
                            frame: launch.frame.rectangle,
                            window: window_extent(standing),
                            opening,
                        };
                        let now = motion.now;
                        // The window draws the effect's overlay, if it has
                        // one, while its frame fades into it.
                        let effect = opening.and_then(|moving| {
                            let elapsed = now.saturating_sub(moving.since);
                            let (effect, progress, _) = effect_after(moving.moving, elapsed)?;
                            Some(WindowEffect {
                                overlay: None,
                                ..declared_effect(
                                    motion,
                                    effect,
                                    progress,
                                    launch.frame.rectangle,
                                    effect_clock(elapsed),
                                )
                            })
                        });
                        let at = handing.sample(now);
                        let unit = SCENE_UNITS_PER_PIXEL;
                        departing.push((
                            launch.frame.clone(),
                            ScenePresentation {
                                solid_elements: [0, 0],
                                opacity: at.opacity,
                                scale: at.scale,
                                pivot: [
                                    launch.frame.rectangle.x.saturating_mul(unit),
                                    launch.frame.rectangle.y.saturating_mul(unit),
                                ],
                                translation: at.translation,
                                effect,
                                track: Some(sampled_track(
                                    start,
                                    handover.duration_micros(),
                                    |elapsed| handing.sample(launch.since + elapsed),
                                )),
                                deform: None,
                            },
                            handing.shown(now),
                            !fades,
                        ));
                    }
                }
            }
            departing
        });
    for (frame, presentation, shown, outline) in departing {
        present_frame_on_its_way(
            elements,
            state,
            frame.rectangle,
            presentation,
            shown,
            Some(false),
            |elements| draw(elements, &frame, outline),
        );
    }
}

struct HandOver {
    handover: Transition,
    /// Whether the frame fades into the window, or only its outline travels
    /// onto it.
    fades: bool,
    since: u64,
    frame: Rect,
    window: Rect,
    opening: Option<WindowMotion>,
}

impl HandOver {
    fn sample(&self, now: u64) -> PresentationSample {
        let (shown, along) = self.at(now);
        let unit = SCENE_UNITS_PER_PIXEL as f32;
        let travelled = self.travelled(along);
        let pivot = anchored(self.window, shown.anchor);
        let origin = [self.frame.x as f32, self.frame.y as f32];
        let size = [self.frame.width as f32, self.frame.height as f32];
        PresentationSample {
            opacity: ((shown.opacity * if self.fades { 1.0 - along } else { 1.0 }).clamp(0.0, 1.0)
                * 1_000.0)
                .round() as u16,
            scale: [0, 1].map(|axis| {
                let fitted = travelled[axis + 2] / size[axis].max(1.0);
                (fitted * shown.scale[axis] * 1_000.0)
                    .round()
                    .clamp(1.0, 8_000.0) as u32
            }),
            translation: [0, 1].map(|axis| {
                let placed = pivot[axis]
                    + (travelled[axis] - pivot[axis]) * shown.scale[axis]
                    + shown.offset[axis];
                ((placed - origin[axis]) * unit).round() as i32
            }),
            progress: self
                .opening
                .and_then(|moving| effect_after(moving.moving, now.saturating_sub(moving.since)))
                .map_or(0, |(_, progress, _)| {
                    (progress * 1_000.0).round().clamp(0.0, 1_000.0) as u16
                }),
        }
    }

    fn at(&self, now: u64) -> (Presented, f32) {
        let shown = self.opening.map_or(Presented::IDENTITY, |moving| {
            presented_after(moving.moving, now.saturating_sub(moving.since))
        });
        (shown, self.handover.eased(now.saturating_sub(self.since)))
    }

    fn travelled(&self, along: f32) -> [f32; 4] {
        let mix = |from: i32, to: i32| from as f32 + (to - from) as f32 * along;
        [
            mix(self.frame.x, self.window.x),
            mix(self.frame.y, self.window.y),
            mix(self.frame.width, self.window.width),
            mix(self.frame.height, self.window.height),
        ]
    }

    fn shown(&self, now: u64) -> (Presented, Option<(Effect, f32, f32)>) {
        let sample = self.sample(now);
        let unit = SCENE_UNITS_PER_PIXEL as f32;
        (
            Presented {
                opacity: f32::from(sample.opacity) / 1_000.0,
                scale: sample.scale.map(|share| share as f32 / 1_000.0),
                offset: sample.translation.map(|offset| offset as f32 / unit),
                anchor: [0.0, 0.0],
            },
            self.opening
                .and_then(|moving| effect_after(moving.moving, now.saturating_sub(moving.since))),
        )
    }
}

fn present_frame_on_its_way(
    elements: &mut Vec<SolidSceneElement>,
    state: &DesktopState,
    extent: Rect,
    presentation: ScenePresentation,
    shown: (Presented, Option<(Effect, f32, f32)>),
    claims: Option<bool>,
    draw: impl FnOnce(&mut Vec<SolidSceneElement>),
) {
    if presents_runs(elements) {
        let run = begin_run(elements);
        draw(elements);
        end_run_at(elements, run, None, presentation, claims);
        return;
    }
    MOTION.with(|motion| motion.borrow_mut().redraw_in(frame_micros()));
    let from = elements.len();
    {
        let _moving = MovingChromeScope::enter();
        draw(elements);
    }
    if claims == Some(false) {
        for solid in &mut elements[from..] {
            solid.pointer_opaque = false;
        }
    }
    present_moved_solids(elements, from, shown.0, shown.1, extent, &state.outputs);
}

/// ClippedSkinScope keeps skin boxes in the transformed solids list instead of sending them
/// untransformed to the broker.
fn entering_presentation(draw: impl FnOnce()) {
    let _clipped = ClippedSkinScope::enter();
    draw();
}

/// Whether `window` has its own moving presentation this frame, telling callers to move its chrome
/// via `begin_chrome_run` or `present_window_chrome`.
pub(super) fn window_moving(state: &DesktopState, window: u64) -> bool {
    state.windows.iter().any(|candidate| candidate.id == window)
        && (MOTION.with(|motion| {
            motion
                .borrow()
                .windows
                .iter()
                .any(|moving| moving.window == window)
        }) || window_bend::bent_presentation(window).is_some())
}

fn scene_offset(offset: [f32; 2]) -> [i64; 2] {
    let unit = SCENE_UNITS_PER_PIXEL as f32;
    [
        (offset[0] * unit).round() as i64,
        (offset[1] * unit).round() as i64,
    ]
}

fn anchor_of_range(solids: &[SolidSceneElement], from: usize, anchor: [f32; 2]) -> [i64; 2] {
    let drawn = &solids[from.min(solids.len())..];
    let left = drawn
        .iter()
        .map(|element| i64::from(element.rectangle.x))
        .min();
    let top = drawn
        .iter()
        .map(|element| i64::from(element.rectangle.y))
        .min();
    let right = drawn.iter().map(|element| element.rectangle.right()).max();
    let bottom = drawn.iter().map(|element| element.rectangle.bottom()).max();
    match (left, top, right, bottom) {
        (Some(left), Some(top), Some(right), Some(bottom)) => [
            left + ((right - left) as f64 * f64::from(anchor[0])).round() as i64,
            top + ((bottom - top) as f64 * f64::from(anchor[1])).round() as i64,
        ],
        _ => [0, 0],
    }
}

/// Fades every solid composed since `from` to `opacity`, scales it by
/// `scale` along each axis about `pivot` and moves it by `offset`, all on the
/// scene grid, and
/// cuts what that leaves to the displays. A solid faded to nothing is left
/// out, as the broker requires. `claims` replaces whether each claims the
/// pointer, where it says.
#[allow(clippy::too_many_arguments)]
fn present_solids(
    solids: &mut Vec<SolidSceneElement>,
    from: usize,
    opacity: f32,
    scale: [f64; 2],
    pivot: [i64; 2],
    offset: [i64; 2],
    outputs: &[Rect],
    claims: Option<bool>,
) {
    let opacity = opacity.clamp(0.0, 1.0);
    let map = |value: i64, axis: usize| {
        pivot[axis] + ((value - pivot[axis]) as f64 * scale[axis]).round() as i64 + offset[axis]
    };
    let composed = solids.split_off(from.min(solids.len()));
    for element in composed {
        let rgba = element
            .rgba
            .map(|channel| (f32::from(channel) * opacity).round().clamp(0.0, 255.0) as u8);
        if rgba[3] == 0 {
            continue;
        }
        let rectangle = element.rectangle;
        let (left, right) = (map(i64::from(rectangle.x), 0), map(rectangle.right(), 0));
        let (top, bottom) = (map(i64::from(rectangle.y), 1), map(rectangle.bottom(), 1));
        let (Ok(x), Ok(y), Ok(width), Ok(height)) = (
            i32::try_from(left),
            i32::try_from(top),
            i32::try_from(right - left),
            i32::try_from(bottom - top),
        ) else {
            continue;
        };
        if width <= 0 || height <= 0 {
            continue;
        }
        solids.push(SolidSceneElement {
            rectangle: SceneRect {
                x,
                y,
                width,
                height,
            },
            rgba,
            pointer_opaque: claims.unwrap_or(element.pointer_opaque),
        });
    }
    clip_elements_from(solids, from, outputs);
}
