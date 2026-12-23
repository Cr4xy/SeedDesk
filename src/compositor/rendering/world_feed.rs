//! What the broker tells a render daemon's session-wide world module
//! (`RendererMessage::WorldStepInput`, protocol minor 17), and when that world
//! next wants a frame.
//!
//! One [`WorldFeed`] belongs to one daemon connection. It holds nothing and
//! sends nothing until a `FrameReady` says that daemon runs a world module, so
//! a theme without one costs neither a message nor a timer. Everything here is
//! anonymous: a window is a name made up for it ([`Names`]), its rectangle and
//! state, a click a button and a place, and no key, title, application or text
//! has a field to travel in.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::time::{Duration, Instant};

use crate::desktop_protocol::{
    morph_decoded, DesktopChromeSlot, DesktopChromeSlotKind, DesktopControlImpulse,
    PresentationTrack, MAX_DESKTOP_CONTROL_IMPULSES,
};
use crate::model::Rect;
use seeddesk_core::renderer_protocol::{
    panel_bar_group, window_chrome_group, RendererMessage, WindowChromePart, WireChromeSlot,
    WireChromeSlotKind, WireSynthVoice, WireWindowLatticeMode, WireWindowLatticeRequest,
    WireWindowRect, WireWorldEvent, MAX_CHROME_SLOT_CLIPS, MAX_CHROME_SLOT_CONTROLS,
    MAX_WINDOW_LATTICE_TARGET, MAX_WORLD_CHROME_SLOTS, MAX_WORLD_LATTICE_REQUESTS,
    MAX_WORLD_STEP_EVENTS, MAX_WORLD_STEP_WINDOWS, MAX_WORLD_WAKE_AFTER_MS,
};

/// Control points a side of the grid a world is asked to bend a window by.
const LATTICE_GRID: [u8; 2] = [9, 9];

/// A dragged or resized edge this fast, in logical pixels per second, is told
/// to the world as full intensity.
const FULL_GESTURE_SPEED: f32 = 2400.0;

/// Faster motion than this is a jump, not a throw.
const MAX_SPEED: f32 = 100_000.0;

/// A pointer or window that has not moved for this long is at rest: setting off
/// again is not one slow move from where it lay.
const AT_REST_AFTER_MS: f64 = 100.0;

/// The longest a window let go of goes on being bent, for what hangs or swings
/// behind it to come to rest.
const SETTLES_WITHIN_MS: f64 = 2500.0;

/// How long a window let go of is bent at the least. The world hears of the
/// release only in the step after it, so its answer before then says nothing
/// about what the release set off.
const SETTLES_AT_LEAST_MS: f64 = 100.0;

/// A world that asks for its next step this soon is moving. One that waits
/// longer keeps a clock or an ambient change of its own, and swings nothing.
const MOVES_WITHIN_MS: u32 = 250;

/// How long after a window changed state a transition may still begin that
/// belongs to that change.
const TRANSITION_FOLLOWS_WITHIN_MS: f64 = 500.0;

/// A window the world may be told about, as it stands for one frame.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(in crate::compositor) struct WorldWindow {
    pub(in crate::compositor) id: u64,
    pub(in crate::compositor) rect: [f32; 4],
    /// Drawn on the current desktop, or minimised off it.
    pub(in crate::compositor) shown: bool,
    pub(in crate::compositor) focused: bool,
    pub(in crate::compositor) minimized: bool,
    pub(in crate::compositor) maximized: bool,
    /// The surface that is all of the window its client draws, where one is: a
    /// window with subsurfaces would tear if it alone bent. A SeedDesk title
    /// bar bends with it, where the daemon can draw that.
    pub(in crate::compositor) surface: Option<u64>,
    pub(in crate::compositor) transition: Option<WorldTransition>,
}

/// The desktop's own transition a window is shown through.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(in crate::compositor) struct WorldTransition {
    pub(in crate::compositor) track: u64,
    pub(in crate::compositor) progress: f32,
    pub(in crate::compositor) fades_out: bool,
    /// Where it leads, from the window's middle in logical pixels: its button
    /// on the bar while it is minimised or comes back.
    pub(in crate::compositor) toward: Option<[f32; 2]>,
    /// Where it stands as a window growing to fill its screen or going back,
    /// for a track that moves one.
    pub(in crate::compositor) morph: Option<MorphStage>,
}

/// How far a window growing to fill its screen or going back has come, read
/// from the morph progress its track's samples carry
/// (`desktop_protocol::morph_progress`): through its theme's hold, then waiting
/// for its program to draw it at its new size, then travelling.
///
/// The desktop hands such a morph on a new track once the program has drawn,
/// whose time is not the old one's, so the world is told how far the morph
/// itself has come instead: its hold and its travel on one even clock, at its
/// hold's end while it waits.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(in crate::compositor) struct MorphStage {
    /// How far through its theme's hold, 0..1: 1 once that is over.
    held: f32,
    /// How far through its travel, 0..1, in time.
    travelled: f32,
    /// Its theme's hold as a share of the hold and the travel together, where
    /// this track shows enough of both to tell.
    hold_share: Option<f32>,
}

/// Morph progress per mille, as a track's samples carry it.
const MORPH_HOLD_ENDS: u16 = 499;
const MORPH_SETS_OFF: u16 = 500;

/// `x` for `y = smoothstep(x)`, both 0..1.
fn unsmoothstep(y: f32) -> f32 {
    let y = y.clamp(0.0, 1.0);
    (0.5 - ((1.0 - 2.0 * y).asin() / 3.0).sin()).clamp(0.0, 1.0)
}

impl MorphStage {
    /// Where the morph `track` moves stands `elapsed_micros` into it, or
    /// `None` for a track that moves no morph.
    pub(in crate::compositor) fn of(
        track: &PresentationTrack,
        elapsed_micros: u64,
    ) -> Option<Self> {
        // A morph's track always ends travelling, at its pose as drawn.
        if track.samples.last()?.progress < MORPH_SETS_OFF {
            return None;
        }
        let step = f64::from(track.step_micros.max(1));
        let whole = track.duration_micros() as f64;
        let sets_off = track
            .samples
            .iter()
            .position(|sample| sample.progress >= MORPH_SETS_OFF)
            .map_or(whole, |index| index as f64 * step);
        let elapsed = elapsed_micros as f64;
        let (holding, shown) = morph_decoded(f32::from(track.at(elapsed_micros).progress) / 1000.0);
        let held = if holding && elapsed < sets_off {
            unsmoothstep(1.0 - shown)
        } else {
            1.0
        };
        let travelled = if whole > sets_off {
            ((elapsed - sets_off) / (whole - sets_off)).clamp(0.0, 1.0) as f32
        } else {
            f32::from(u8::from(!holding))
        };
        Some(Self {
            held,
            travelled,
            hold_share: Self::hold_share(track, step, whole - sets_off),
        })
    }

    /// How long the hold lasts, as a share of the hold and `travel` together:
    /// two samples well inside the hold say how fast it goes.
    fn hold_share(track: &PresentationTrack, step: f64, travel: f64) -> Option<f32> {
        let held = |index: usize| {
            let progress = track.samples[index].progress;
            unsmoothstep(f32::from(progress) / f32::from(MORPH_HOLD_ENDS))
        };
        let steep = |index: &usize| (50..=450).contains(&track.samples[*index].progress);
        let first = (0..track.samples.len()).find(steep)?;
        let last = (0..track.samples.len())
            .rfind(steep)
            .filter(|last| *last > first)?;
        let rate = f64::from(held(last) - held(first)) / ((last - first) as f64 * step);
        let hold = 1.0 / rate;
        (rate > 0.0 && travel > 0.0 && hold.is_finite()).then(|| (hold / (hold + travel)) as f32)
    }

    /// How far the morph has come, as a world is told: `hold_share` of it
    /// through the hold, the rest through the travel.
    fn progress(self, hold_share: f32) -> f32 {
        if self.held < 1.0 {
            hold_share * self.held
        } else {
            hold_share + (1.0 - hold_share) * self.travelled
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(in crate::compositor) struct WorldDisplay {
    pub(in crate::compositor) output_id: u32,
    pub(in crate::compositor) bounds: [f32; 4],
    pub(in crate::compositor) scale: f32,
}

/// The session as one frame finds it.
#[derive(Clone, Debug, Default, PartialEq)]
pub(in crate::compositor) struct WorldFacts {
    /// On the clock of the events and of `SubmitFrame::target_present_ns`.
    pub(in crate::compositor) now_ms: f64,
    /// Back to front.
    pub(in crate::compositor) windows: Vec<WorldWindow>,
    pub(in crate::compositor) displays: Vec<WorldDisplay>,
    /// An exclusive plane, a password prompt, a private field or one of
    /// SeedDesk's cards shows: nothing about input or windows is told.
    pub(in crate::compositor) withheld: bool,
    /// The on-screen keyboard shows, so where the pointer is says what is typed.
    pub(in crate::compositor) pointer_withheld: bool,
    pub(in crate::compositor) host_card_shown: bool,
    pub(in crate::compositor) audio_enabled: bool,
    /// Reduce motion is on: no window is bent.
    pub(in crate::compositor) still: bool,
    /// The theme is granted bending windows (`DeformWindows`). Without it no
    /// window is bent, whatever its module answers or declares.
    pub(in crate::compositor) deform_granted: bool,
    /// A pointer button is held, so a window that moves is being handled.
    pub(in crate::compositor) handling: bool,
    /// The unused chrome the desktop composed, and its bar's controls switching.
    pub(in crate::compositor) chrome: WorldChrome,
}

/// What the desktop composed of its chrome for a world to decorate, and what its theme's
/// access allows of it. Fails closed: without access, nothing of it is told.
#[derive(Clone, Debug, Default, PartialEq)]
pub(in crate::compositor) struct WorldChrome {
    /// The theme's access names `LinkControls`: the panel bar's slot and its controls.
    pub(in crate::compositor) link_controls: bool,
    /// The theme's access names `ReactToWindows`: title bars' slots.
    pub(in crate::compositor) react_to_windows: bool,
    /// Each slot with the desktop's rectangle of the output it stands on.
    pub(in crate::compositor) slots: Vec<(Rect, DesktopChromeSlot)>,
    pub(in crate::compositor) impulses: Vec<DesktopControlImpulse>,
}

impl WorldFacts {
    /// Whether a window may be bent: the theme is granted it, and motion is
    /// not reduced.
    fn bends(&self) -> bool {
        self.deform_granted && !self.still
    }
}

/// The bar control impulses the generation's answers carried, renumbered on the broker's own
/// rising count. An answer carries only its own event's impulses, which a later answer may
/// replace before any frame tells a world of them, so the newest are kept for every feed to take
/// once each. An impulse is fresh when the answer adopted before did not carry it: a desktop
/// that restarts and counts from 1 again is heard at once, and an answer adopted twice tells
/// nothing twice.
#[derive(Debug, Default)]
pub(in crate::compositor) struct ImpulseLedger {
    /// The generation's numbers in the answer adopted last.
    adopted: Vec<u64>,
    /// The broker's last number.
    last: u64,
    kept: Vec<DesktopControlImpulse>,
}

impl ImpulseLedger {
    /// Takes in what an adopted answer carried.
    pub(in crate::compositor) fn adopt(&mut self, impulses: &[DesktopControlImpulse]) {
        for impulse in impulses {
            if !self.adopted.contains(&impulse.seq) {
                self.last += 1;
                self.kept.push(DesktopControlImpulse {
                    seq: self.last,
                    ..*impulse
                });
            }
        }
        self.adopted = impulses.iter().map(|impulse| impulse.seq).collect();
        let excess = self.kept.len().saturating_sub(MAX_DESKTOP_CONTROL_IMPULSES);
        self.kept.drain(..excess);
    }

    /// The newest impulses, on the broker's count, oldest first.
    pub(in crate::compositor) fn kept(&self) -> &[DesktopControlImpulse] {
        &self.kept
    }
}

/// What a `FrameReady` said about the daemon's world.
#[derive(Clone, Debug, Default, PartialEq)]
pub(in crate::compositor) struct WorldAnswer {
    pub(in crate::compositor) synth_voices: Vec<WireSynthVoice>,
    pub(in crate::compositor) wake_after_ms: Option<u32>,
    /// A world began that has been told nothing yet: one more frame is owed,
    /// which carries its first input.
    pub(in crate::compositor) began: bool,
}

#[derive(Clone, Copy, Debug)]
struct Gesture {
    resizing: bool,
    /// How hard the window was last moved, which holds until it is at rest: the
    /// displays draw at moments of their own, between two of its moves.
    intensity: f32,
    /// When it was let go of: it is bent on, at no intensity, until the world
    /// rests or [`SETTLES_WITHIN_MS`] have passed.
    released_ms: Option<f64>,
}

#[derive(Clone, Copy, Debug)]
struct Known {
    /// What the world calls it.
    name: u32,
    rect: [f32; 4],
    /// When `rect` last changed.
    moved_ms: f64,
    minimized: bool,
    maximized: bool,
    gesture: Option<Gesture>,
    /// What the window last did that a transition may follow.
    changed: Option<(WireWindowLatticeMode, f64)>,
    transition: Option<Followed>,
}

/// The transition a window was last shown through, and what it is for.
#[derive(Clone, Copy, Debug)]
struct Followed {
    track: u64,
    mode: Option<WireWindowLatticeMode>,
    /// How far its track had come.
    progress: f32,
    /// For a morph, its theme's hold as a share of the whole, once a track
    /// told it: a later one may begin after the hold.
    hold_share: Option<f32>,
}

fn is_morph(mode: WireWindowLatticeMode) -> bool {
    matches!(
        mode,
        WireWindowLatticeMode::Maximise | WireWindowLatticeMode::Unmaximise
    )
}

#[derive(Clone, Debug, PartialEq)]
struct Sent {
    windows: Vec<WireWindowRect>,
    lattice_requests: Vec<WireWindowLatticeRequest>,
    chrome_slots: Vec<WireChromeSlot>,
    flags: [bool; 7],
}

#[derive(Debug, Default)]
pub(in crate::compositor) struct WorldFeed {
    active: bool,
    /// A theme was staged and the daemon has not settled on it yet.
    theme_pending: bool,
    events: VecDeque<WireWorldEvent>,
    dropped: u32,
    pointer: Option<([f32; 2], f64)>,
    /// Buttons whose press the world was told, so each release follows.
    held: BTreeSet<u32>,
    /// The world may believe a button is down whose release was withheld, so
    /// the next step withholds the pointer once, which lets go of it.
    lets_go: bool,
    /// `None` until the world's first step, whose windows are simply there.
    windows: Option<BTreeMap<u64, Known>>,
    displays: BTreeMap<u32, ([f32; 4], f32)>,
    /// The displays whose last frame said the world waits for a moment.
    awake: BTreeSet<u32>,
    sent: Option<Sent>,
    /// The newest bar control impulse taken up, told or not: each is told at most once, also
    /// to the world of a daemon that replaced the one it was meant for.
    last_control_impulse_seq: u64,
}

fn is_pointer(event: &WireWorldEvent) -> bool {
    matches!(
        event,
        WireWorldEvent::PointerMoved { .. } | WireWorldEvent::PointerButton { .. }
    )
}

/// Whether `later` says everything `earlier` did about the same subject.
fn supersedes(later: &WireWorldEvent, earlier: &WireWorldEvent) -> bool {
    match (later, earlier) {
        (WireWorldEvent::PointerMoved { .. }, WireWorldEvent::PointerMoved { .. }) => true,
        (
            WireWorldEvent::WindowMoved { window_id, .. },
            WireWorldEvent::WindowMoved {
                window_id: moved, ..
            },
        ) => window_id == moved,
        (
            WireWorldEvent::DisplayLayoutChanged { output_id, .. },
            WireWorldEvent::DisplayLayoutChanged {
                output_id: changed, ..
            },
        ) => output_id == changed,
        _ => false,
    }
}

/// Whether losing `event` would leave the world holding something for good: a
/// button down or a window open.
fn ends_something(event: &WireWorldEvent) -> bool {
    matches!(
        event,
        WireWorldEvent::PointerButton { pressed: false, .. } | WireWorldEvent::WindowClosed { .. }
    )
}

/// Logical pixels per second.
fn speed(from: f32, to: f32, elapsed_ms: f64) -> f32 {
    if elapsed_ms >= AT_REST_AFTER_MS {
        return 0.0;
    }
    let seconds = (elapsed_ms.max(1.0) / 1000.0) as f32;
    ((to - from) / seconds).clamp(-MAX_SPEED, MAX_SPEED)
}

/// The names of the windows that are there, each a hash of the window's number
/// and no two alike.
#[derive(Default)]
struct Names(BTreeSet<u32>);

impl Names {
    /// Names window `id`. A name another window has is passed over for the
    /// next hash, so what a world keeps by name is always one window's.
    fn give(&mut self, id: u64) -> u32 {
        let mut salted = id;
        loop {
            let name = window_hash(salted);
            if self.0.insert(name) {
                return name;
            }
            salted = salted.rotate_left(17).wrapping_add(0x9e37_79b9_7f4a_7c15);
        }
    }
}

impl WorldFeed {
    /// Whether the daemon runs a world module that input would reach.
    pub(in crate::compositor) fn active(&self) -> bool {
        self.active
    }

    /// Another daemon draws, and has answered nothing yet.
    pub(in crate::compositor) fn daemon_replaced(&mut self) {
        *self = Self {
            theme_pending: true,
            last_control_impulse_seq: self.last_control_impulse_seq,
            ..Self::default()
        };
    }

    pub(in crate::compositor) fn theme_staged(&mut self) {
        self.theme_pending = true;
    }

    /// Takes in what a drawn frame said. Answers whether a world began.
    pub(in crate::compositor) fn answered(&mut self, active: bool, theme_settled: bool) -> bool {
        let settled = theme_settled && std::mem::take(&mut self.theme_pending);
        let began = active && (settled || !self.active);
        if began || (!active && self.active) {
            *self = Self {
                active,
                theme_pending: self.theme_pending,
                last_control_impulse_seq: self.last_control_impulse_seq,
                ..Self::default()
            };
        }
        began
    }

    /// Takes in when `output_id`'s frame said the world wants its next step,
    /// and answers when the feed wants the next frame there: no later than the
    /// moment a window let go of stops being bent. Only that moment is asked
    /// for, so a world at rest costs one frame after a drag and none beyond.
    pub(in crate::compositor) fn next_frame(
        &mut self,
        output_id: u32,
        wake_after_ms: Option<u32>,
        now_ms: f64,
    ) -> Option<u32> {
        if wake_after_ms.is_some_and(|wake| wake <= MOVES_WITHIN_MS) {
            self.awake.insert(output_id);
        } else {
            self.awake.remove(&output_id);
        }
        let ends = self
            .windows
            .iter()
            .flat_map(BTreeMap::values)
            .filter_map(|known| known.gesture?.released_ms)
            .map(|released| released + self.settles_for())
            .reduce(f64::min);
        let Some(ends) = ends else {
            return wake_after_ms;
        };
        let left = (ends - now_ms).ceil().clamp(0.0, SETTLES_WITHIN_MS) as u32;
        Some(wake_after_ms.map_or(left, |wake| wake.min(left)))
    }

    /// `output_id` is drawn without the daemon: its last answer no longer
    /// says that the world moves.
    pub(in crate::compositor) fn output_gone(&mut self, output_id: u32) {
        self.awake.remove(&output_id);
    }

    /// How long a window let go of is bent on.
    fn settles_for(&self) -> f64 {
        if self.awake.is_empty() {
            SETTLES_AT_LEAST_MS
        } else {
            SETTLES_WITHIN_MS
        }
    }

    pub(in crate::compositor) fn pointer_moved(&mut self, pos: [f32; 2], at_ms: f64) {
        if !self.active {
            return;
        }
        let vel = match self.pointer {
            Some((from, _)) if from == pos => return,
            Some((from, before)) => [0, 1].map(|axis| speed(from[axis], pos[axis], at_ms - before)),
            None => [0.0; 2],
        };
        self.pointer = Some((pos, at_ms));
        self.push(WireWorldEvent::PointerMoved {
            pos,
            vel,
            timestamp_ms: at_ms,
        });
    }

    /// Answers whether the world was told of a press it had not heard of.
    pub(in crate::compositor) fn pointer_pressed(
        &mut self,
        button: u32,
        pos: [f32; 2],
        at_ms: f64,
    ) -> bool {
        let told = self.active && self.held.insert(button);
        if told {
            self.pointer = Some((pos, at_ms));
            self.push(WireWorldEvent::PointerButton {
                button,
                pressed: true,
                pos,
                timestamp_ms: at_ms,
            });
        }
        told
    }

    /// A button the world was told is down came up. It is told so wherever the
    /// pointer is by then, but only the place it last knew. Answers whether it
    /// was told anything.
    pub(in crate::compositor) fn pointer_released(&mut self, button: u32, at_ms: f64) -> bool {
        let told = self.active && self.held.remove(&button);
        if told {
            let pos = self.pointer.map_or([0.0; 2], |(pos, _)| pos);
            self.push(WireWorldEvent::PointerButton {
                button,
                pressed: false,
                pos,
                timestamp_ms: at_ms,
            });
        }
        told
    }

    /// Forgets where the pointer was, and every event about it not sent yet.
    pub(in crate::compositor) fn withhold_pointer(&mut self) {
        let told = self.events.len();
        self.events.retain(|event| !is_pointer(event));
        self.lets_go |= !self.held.is_empty() || told != self.events.len();
        self.pointer = None;
        self.held.clear();
    }

    fn push(&mut self, event: WireWorldEvent) {
        // One place stays free for what reports the loss.
        if self.events.len() + 1 >= MAX_WORLD_STEP_EVENTS {
            self.make_room();
        }
        self.events.push_back(event);
    }

    /// Drops the oldest event a later one makes up for, or else the oldest one
    /// whose loss the world can recover from.
    fn make_room(&mut self) {
        let superseded = (0..self.events.len()).find(|&index| {
            self.events
                .range(index + 1..)
                .any(|later| supersedes(later, &self.events[index]))
        });
        let index = superseded
            .or_else(|| self.events.iter().position(|event| !ends_something(event)))
            .unwrap_or(0);
        self.events.remove(index);
        self.dropped = self.dropped.saturating_add(1);
    }

    /// Drops the older half of `events` and reports it, for a socket that cannot take them at once.
    /// Every call leaves less: at last only the report, then nothing, and then it answers `false`.
    fn shed(events: &mut Vec<WireWorldEvent>) -> bool {
        if let [WireWorldEvent::OverflowResync { .. }] = events[..] {
            events.clear();
            return true;
        }
        // One more than half, as the report takes a place of its own.
        let shed = (events.len() / 2 + 1).min(events.len());
        if events.is_empty() {
            return false;
        }
        let lost = events.drain(..shed).fold(0_u32, |lost, event| {
            lost.saturating_add(match event {
                WireWorldEvent::OverflowResync { dropped_count } => dropped_count,
                _ => 1,
            })
        });
        events.insert(
            0,
            WireWorldEvent::OverflowResync {
                dropped_count: lost,
            },
        );
        true
    }

    /// `message` with as many of its events as `fits` admits, or `None` when it does not fit even
    /// without them. The next step then says everything anew.
    pub(in crate::compositor) fn fit<E>(
        &mut self,
        mut message: RendererMessage,
        fits: impl Fn(&RendererMessage) -> Result<bool, E>,
    ) -> Result<Option<RendererMessage>, E> {
        while !fits(&message)? {
            let shed = match &mut message {
                RendererMessage::WorldStepInput { events, .. } => Self::shed(events),
                _ => false,
            };
            if !shed {
                self.sent = None;
                return Ok(None);
            }
        }
        Ok(Some(message))
    }

    /// The step input for a frame that finds the session as `facts` says, or
    /// `None` when the daemon has all of it already. Also answers whether the
    /// frame after is owed, for a window that has yet to come to rest.
    pub(in crate::compositor) fn step(
        &mut self,
        facts: &WorldFacts,
    ) -> (Option<RendererMessage>, bool) {
        if !self.active {
            return (None, false);
        }
        let mut windows = Vec::new();
        let mut lattice_requests = Vec::new();
        if facts.pointer_withheld {
            self.withhold_pointer();
        }
        if facts.withheld {
            // Windows keep the state the world last heard of, so what changed
            // meanwhile is told as one change afterwards.
            self.withhold_pointer();
            self.events
                .retain(|event| matches!(event, WireWorldEvent::DisplayLayoutChanged { .. }));
            // A gap in what is dropped anyway is none to report later.
            self.dropped = 0;
            for known in self.windows.iter_mut().flat_map(BTreeMap::values_mut) {
                known.gesture = None;
            }
        } else {
            lattice_requests = self.note_windows(facts);
            windows = self.told_windows(&facts.windows);
        }
        // A control impulse is taken up once whether or not it may be told, so a permission
        // granted later never replays it.
        let impulses = facts
            .chrome
            .impulses
            .iter()
            .filter(|impulse| impulse.seq > self.last_control_impulse_seq)
            .copied()
            .collect::<Vec<_>>();
        if let Some(newest) = impulses.iter().map(|impulse| impulse.seq).max() {
            self.last_control_impulse_seq = newest;
        }
        let chrome_slots = if facts.withheld {
            Vec::new()
        } else {
            if facts.chrome.link_controls {
                for impulse in impulses {
                    if let Some(name) = self.name_of(impulse.control_window_id) {
                        self.push(WireWorldEvent::ControlStateChanged {
                            control_id: u64::from(name),
                            value: impulse.transition.value(),
                        });
                    }
                }
            }
            self.told_chrome_slots(facts)
        };
        for display in &facts.displays {
            let stands = (display.bounds, display.scale);
            if self.displays.insert(display.output_id, stands) != Some(stands) {
                self.push(WireWorldEvent::DisplayLayoutChanged {
                    output_id: display.output_id,
                    bounds: display.bounds,
                    scale: display.scale,
                });
            }
        }
        self.displays
            .retain(|id, _| facts.displays.iter().any(|shown| shown.output_id == *id));
        let allowed = !facts.withheld;
        let pointer_allowed = allowed && !facts.pointer_withheld;
        let lets_go = std::mem::take(&mut self.lets_go) && pointer_allowed;
        let step = Sent {
            windows,
            lattice_requests,
            chrome_slots,
            flags: [
                facts.audio_enabled && allowed,
                allowed,
                allowed && facts.bends(),
                !pointer_allowed || lets_go,
                facts.host_card_shown,
                allowed && facts.chrome.link_controls,
                allowed && facts.chrome.react_to_windows,
            ],
        };
        let owes = lets_go
            || step
                .lattice_requests
                .iter()
                .any(|request| is_live(request.mode) && request.progress > 0.0);
        if self.events.is_empty() && self.dropped == 0 && self.sent.as_ref() == Some(&step) {
            return (None, owes);
        }
        let mut events = Vec::with_capacity(self.events.len() + 1);
        if self.dropped > 0 {
            events.push(WireWorldEvent::OverflowResync {
                dropped_count: std::mem::take(&mut self.dropped),
            });
        }
        events.extend(self.events.drain(..));
        let [audio_enabled, allow_window_geometry, allow_window_deform, pointer_withheld, host_card_shown, allow_link_controls, allow_window_title_slots] =
            step.flags;
        let message = RendererMessage::WorldStepInput {
            // `SubmitFrame` follows at once and advances the world to the
            // moment it is drawn for.
            now_ms: None,
            events,
            windows: step.windows.clone(),
            lattice_requests: step.lattice_requests.clone(),
            audio_enabled,
            allow_window_geometry,
            allow_window_deform,
            pointer_withheld,
            host_card_shown,
            chrome_slots: step.chrome_slots.clone(),
            allow_link_controls,
            allow_window_title_slots,
        };
        self.sent = Some(step);
        (Some(message), owes)
    }

    /// Queues what became of every window since the last frame, and answers
    /// which ones the world may bend on this one.
    fn note_windows(&mut self, facts: &WorldFacts) -> Vec<WireWindowLatticeRequest> {
        let now = facts.now_ms;
        let first = self.windows.is_none();
        let mut before = self.windows.take().unwrap_or_default();
        let mut after = BTreeMap::new();
        let mut requests = Vec::new();
        let settles_for = self.settles_for();
        let mut names = Names(before.values().map(|known| known.name).collect());
        for window in &facts.windows {
            let was = before.remove(&window.id);
            let name = was.map_or_else(|| names.give(window.id), |known| known.name);
            if was.is_none() && !first {
                self.push(WireWorldEvent::WindowOpened {
                    window_id: u64::from(name),
                    rect: window.rect,
                    timestamp_ms: now,
                });
            }
            let mut known = was.unwrap_or(Known {
                name,
                rect: window.rect,
                moved_ms: now,
                minimized: window.minimized,
                maximized: window.maximized,
                gesture: None,
                changed: (!first).then_some((WireWindowLatticeMode::Open, now)),
                transition: None,
            });
            if known.minimized != window.minimized {
                let mode = if window.minimized {
                    WireWindowLatticeMode::Minimise
                } else {
                    WireWindowLatticeMode::Unminimise
                };
                known.changed = Some((mode, now));
            } else if known.maximized != window.maximized {
                let mode = if window.maximized {
                    WireWindowLatticeMode::Maximise
                } else {
                    WireWindowLatticeMode::Unmaximise
                };
                known.changed = Some((mode, now));
            }
            known.minimized = window.minimized;
            known.maximized = window.maximized;
            if window.shown && known.rect != window.rect {
                let elapsed = now - known.moved_ms;
                let side = |side: usize| speed(known.rect[side], window.rect[side], elapsed);
                let velocity = [side(0), side(1)];
                self.push(WireWorldEvent::WindowMoved {
                    window_id: u64::from(name),
                    rect: window.rect,
                    velocity,
                    timestamp_ms: now,
                });
                let resizing = known.rect[2..] != window.rect[2..];
                let edge = if resizing {
                    [side(2), side(3)]
                } else {
                    velocity
                };
                if facts.handling {
                    known.gesture = Some(Gesture {
                        resizing,
                        intensity: (edge[0].hypot(edge[1]) / FULL_GESTURE_SPEED).clamp(0.0, 1.0),
                        released_ms: None,
                    });
                }
                known.moved_ms = now;
            } else if now - known.moved_ms >= AT_REST_AFTER_MS {
                if let Some(gesture) = &mut known.gesture {
                    gesture.intensity = 0.0;
                }
            }
            known.rect = window.rect;
            let transition = known.follow(window.transition, now);
            // A press elsewhere does not take up a drag that ended.
            let let_go = known
                .gesture
                .is_some_and(|gesture| gesture.released_ms.is_some());
            if !facts.handling || let_go {
                known.settle(now, settles_for);
                // What the window does next takes over from how it was let go.
                if transition.is_some() || !window.shown {
                    known.gesture = None;
                }
            }
            // Nor does the hand show in how a window hangs while the pointer
            // is withheld.
            if !facts.bends() || facts.pointer_withheld {
                known.gesture = None;
            }
            if let Some(surface_id) = window.surface.filter(|_| window.shown && facts.bends()) {
                let bend = match (known.gesture, transition) {
                    (Some(gesture), _) => {
                        let mode = if gesture.resizing {
                            WireWindowLatticeMode::Resize
                        } else {
                            WireWindowLatticeMode::Drag
                        };
                        Some((mode, gesture.intensity, None))
                    }
                    (None, Some(shown)) => Some(shown),
                    (None, None) => None,
                };
                if let Some((mode, progress, toward)) =
                    bend.filter(|_| requests.len() < MAX_WORLD_LATTICE_REQUESTS)
                {
                    requests.push(WireWindowLatticeRequest {
                        surface_id,
                        window_id_hash: name,
                        mode,
                        progress: progress.clamp(0.0, 1.0),
                        lattice: LATTICE_GRID,
                        toward: toward
                            .filter(|toward| toward.iter().all(|value| value.is_finite()))
                            .map(|toward| {
                                toward.map(|value| {
                                    value.clamp(
                                        -MAX_WINDOW_LATTICE_TARGET,
                                        MAX_WINDOW_LATTICE_TARGET,
                                    )
                                })
                            }),
                    });
                }
            }
            after.insert(window.id, known);
        }
        for closed in before.into_values() {
            self.push(WireWorldEvent::WindowClosed {
                window_id: u64::from(closed.name),
                timestamp_ms: now,
            });
        }
        self.windows = Some(after);
        requests
    }

    /// The windows a step names: the focused one and the topmost, in their
    /// order.
    /// The world's name for window `id`, if it was told of the window.
    fn name_of(&self, id: u64) -> Option<u32> {
        Some(self.windows.as_ref()?.get(&id)?.name)
    }

    /// The desktop's chrome slots as a world is told them: only those its theme's access
    /// allows, on each display the slot's output is drawn on, in that display's own logical
    /// pixels, naming windows by the world's names. A slot whose window the world was not told
    /// of is left out.
    fn told_chrome_slots(&self, facts: &WorldFacts) -> Vec<WireChromeSlot> {
        let chrome = &facts.chrome;
        let mut told = Vec::new();
        for (output, slot) in &chrome.slots {
            let (kind, allowed) = match slot.kind {
                DesktopChromeSlotKind::PanelBarSpare => {
                    (WireChromeSlotKind::PanelBarSpare, chrome.link_controls)
                }
                DesktopChromeSlotKind::WindowTitleSpare => (
                    WireChromeSlotKind::WindowTitleSpare,
                    chrome.react_to_windows,
                ),
            };
            if !allowed {
                continue;
            }
            let (target_group_id, target_name) = match slot.target_window {
                None => (panel_bar_group(slot.output_index), 0),
                Some(window) => {
                    let (Some(group), Some(name)) = (
                        window_chrome_group(window, WindowChromePart::Bar),
                        self.name_of(window),
                    ) else {
                        continue;
                    };
                    (group, name)
                }
            };
            let linked: Vec<u64> = slot
                .linked_controls
                .iter()
                .take(MAX_CHROME_SLOT_CONTROLS)
                .map(|window| self.name_of(*window).map_or(0, u64::from))
                .collect();
            let active_control_index = slot
                .active_control_index
                .filter(|index| (*index as usize) < linked.len());
            let place = [output.x as f32, output.y as f32];
            for display in facts
                .displays
                .iter()
                .filter(|display| display.bounds[..2] == place)
            {
                if told.len() >= MAX_WORLD_CHROME_SLOTS {
                    return told;
                }
                let local = |rect: Rect| {
                    [
                        rect.x as f32 - display.bounds[0],
                        rect.y as f32 - display.bounds[1],
                        rect.width.max(0) as f32,
                        rect.height.max(0) as f32,
                    ]
                };
                told.push(WireChromeSlot {
                    slot_id: ((kind as u64 + 1) << 48)
                        | (u64::from(display.output_id & 0xFFFF) << 32)
                        | u64::from(target_name),
                    kind,
                    output_id: display.output_id,
                    target_group_id,
                    anonymized_target_id: u64::from(target_name),
                    edge_flags: u32::from(slot.edge),
                    bounds: local(slot.bounds),
                    anchor: local(slot.anchor),
                    visible_clips: slot
                        .visible_clips
                        .iter()
                        .take(MAX_CHROME_SLOT_CLIPS)
                        .map(|clip| local(*clip))
                        .collect(),
                    linked_controls: linked.clone(),
                    active_control_index,
                });
            }
        }
        told
    }

    fn told_windows(&self, windows: &[WorldWindow]) -> Vec<WireWindowRect> {
        let told = windows.iter().filter(|w| w.shown || w.minimized);
        let mut excess = told.clone().count().saturating_sub(MAX_WORLD_STEP_WINDOWS);
        told.filter(|window| {
            let left_out = excess > 0 && !window.focused;
            excess -= usize::from(left_out);
            !left_out
        })
        .take(MAX_WORLD_STEP_WINDOWS)
        .filter_map(|window| {
            let known = self.windows.as_ref()?.get(&window.id)?;
            Some(WireWindowRect {
                id: u64::from(known.name),
                rect: window.rect,
                focused: window.focused,
                minimized: window.minimized,
                // Virtual desktops are the generation's alone: windows on
                // another one are left out instead.
                workspace_idx: 0,
            })
        })
        .collect()
    }
}

impl Known {
    /// No button is held at `now`: a window dragged or resized until then
    /// begins to settle, and one that has for `settles_for` stands flat.
    fn settle(&mut self, now: f64, settles_for: f64) {
        let Some(gesture) = &mut self.gesture else {
            return;
        };
        gesture.intensity = 0.0;
        let released = *gesture.released_ms.get_or_insert(now);
        if now - released >= settles_for {
            self.gesture = None;
        }
    }

    /// What the transition shown now is for, decided when it begins, how far
    /// it has come and where it leads, while it runs.
    ///
    /// A morph the desktop hands on a new track midway, once the window's
    /// program has drawn at its new size, goes on as the morph it was.
    fn follow(
        &mut self,
        transition: Option<WorldTransition>,
        now: f64,
    ) -> Option<(WireWindowLatticeMode, f32, Option<[f32; 2]>)> {
        let Some(shown) = transition else {
            self.transition = None;
            return None;
        };
        let mut followed = match self.transition {
            Some(followed) if followed.track == shown.track => followed,
            before => {
                let changed = self
                    .changed
                    .take()
                    .filter(|(_, at)| now - at <= TRANSITION_FOLLOWS_WITHIN_MS)
                    .map(|(mode, _)| mode);
                let goes_on = before.filter(|before| {
                    changed.is_none()
                        && before.mode.is_some_and(is_morph)
                        && before.progress < 1.0
                        && !shown.fades_out
                        && shown.morph.is_some()
                });
                Followed {
                    track: shown.track,
                    mode: goes_on.map_or_else(
                        || changed.or(shown.fades_out.then_some(WireWindowLatticeMode::Close)),
                        |before| before.mode,
                    ),
                    progress: 0.0,
                    hold_share: goes_on.and_then(|before| before.hold_share),
                }
            }
        };
        followed.progress = shown.progress;
        let mode = followed.mode;
        let morph = shown.morph.filter(|_| mode.is_some_and(is_morph));
        if let Some(told) = morph.and_then(|morph| morph.hold_share) {
            followed.hold_share.get_or_insert(told);
        }
        self.transition = Some(followed);
        let mode = mode.filter(|_| shown.progress < 1.0)?;
        // A morph that has told no hold of its own holds for none.
        let progress = morph.map_or(shown.progress, |morph| {
            morph.progress(followed.hold_share.unwrap_or(0.0))
        });
        Some((mode, progress, shown.toward))
    }
}

fn is_live(mode: WireWindowLatticeMode) -> bool {
    matches!(
        mode,
        WireWindowLatticeMode::Drag | WireWindowLatticeMode::Resize
    )
}

fn window_hash(id: u64) -> u32 {
    let mixed = id.wrapping_mul(0x9e37_79b9_7f4a_7c15);
    (mixed >> 32) as u32
}

/// When a daemon's world next wants a frame, over every display it draws, and
/// the one timer that waits for it.
///
/// Each display's last answer counts, because a display showing something
/// protected answers that nothing waits while another still counts down.
#[derive(Debug, Default)]
pub(in crate::compositor) struct WorldWakes {
    wanted: BTreeMap<u32, Instant>,
    armed: Option<Instant>,
}

/// What becomes of the one timer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::compositor) enum WakeTimer {
    Keep,
    Cancel,
    /// Replaces the one that waits, if any.
    Arm(Duration),
}

impl WorldWakes {
    /// Takes in what `output_id`'s frame said, from a daemon that `runs_world`
    /// or no longer does.
    pub(in crate::compositor) fn answered(
        &mut self,
        runs_world: bool,
        output_id: u32,
        wake_after_ms: Option<u32>,
        now: Instant,
    ) -> WakeTimer {
        if !runs_world {
            return self.clear();
        }
        match wake_after_ms {
            // The next frame is asked for at once and needs no timer.
            None | Some(0) => self.wanted.remove(&output_id),
            Some(ms) => {
                let wait = Duration::from_millis(u64::from(ms.min(MAX_WORLD_WAKE_AFTER_MS)));
                self.wanted.insert(output_id, now + wait)
            }
        };
        self.settle(now)
    }

    pub(in crate::compositor) fn output_gone(&mut self, output_id: u32, now: Instant) -> WakeTimer {
        self.wanted.remove(&output_id);
        self.settle(now)
    }

    pub(in crate::compositor) fn clear(&mut self) -> WakeTimer {
        self.wanted.clear();
        self.armed
            .take()
            .map_or(WakeTimer::Keep, |_| WakeTimer::Cancel)
    }

    /// The timer fired: every display that waited is answered by one frame.
    pub(in crate::compositor) fn fired(&mut self) {
        self.wanted.clear();
        self.armed = None;
    }

    fn settle(&mut self, now: Instant) -> WakeTimer {
        let due = self.wanted.values().min().copied();
        if due == self.armed {
            return WakeTimer::Keep;
        }
        self.armed = due;
        due.map_or(WakeTimer::Cancel, |due| {
            WakeTimer::Arm(due.saturating_duration_since(now))
        })
    }
}

#[cfg(test)]
#[path = "world_feed_tests.rs"]
mod tests;
