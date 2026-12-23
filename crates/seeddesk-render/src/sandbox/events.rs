//! The bounded queue that carries input to a session's world module.
//!
//! Frames may be skipped; events may not, so they reach `world_step` through
//! this queue and never through a render request. A stream is delivered
//! either as its newest state or as its history of samples
//! ([`EventDeliveryMode`]). A push takes bounded time, allocates nothing and
//! never waits for the module: a full queue first thins samples that lie on
//! the way between their neighbours, then drops superseded ones and says so
//! with [`WorldEvent::OverflowResync`].

use std::collections::VecDeque;

/// The most events one `world_step` receives, and the most ever held.
pub const MAX_QUEUED_EVENTS: usize = 256;

/// The most buttons the module is told are down at once. Further presses
/// count as dropped, so a held button can always be released.
pub const MAX_HELD_BUTTONS: usize = 32;

/// The squared cosine of 30 degrees: a path turning less counts as straight.
const STRAIGHT_COS_SQUARED: f64 = 0.75;

/// One input to the world. Windows and controls carry only a number the host
/// made up: there is deliberately no field for a title, an application or
/// anything a window shows.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum WorldEvent {
    WindowMoved {
        window_id: u64,
        /// `[x, y, width, height]` in the session's logical coordinates.
        rect: [f32; 4],
        velocity: [f32; 2],
        timestamp_ms: f64,
    },
    WindowOpened {
        window_id: u64,
        rect: [f32; 4],
        timestamp_ms: f64,
    },
    WindowClosed {
        window_id: u64,
        timestamp_ms: f64,
    },
    PointerMoved {
        pos: [f32; 2],
        vel: [f32; 2],
        timestamp_ms: f64,
    },
    PointerButton {
        button: u32,
        pressed: bool,
        pos: [f32; 2],
        timestamp_ms: f64,
    },
    ControlStateChanged {
        control_id: u64,
        value: f32,
    },
    DisplayLayoutChanged {
        output_id: u32,
        bounds: [f32; 4],
        scale: f32,
    },
    /// Samples were dropped before the events that follow: whatever the
    /// module concluded from earlier ones may have gaps.
    OverflowResync {
        dropped_count: u32,
    },
}

/// What an event is about. Two events with one subject supersede or continue
/// each other.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Subject {
    Window(u64),
    Pointer,
    Control(u64),
    Output(u32),
    Queue,
}

impl WorldEvent {
    /// The number `host_event_kind` answers; part of the module interface.
    pub const fn kind_code(&self) -> i32 {
        match self {
            Self::WindowMoved { .. } => 1,
            Self::WindowOpened { .. } => 2,
            Self::WindowClosed { .. } => 3,
            Self::PointerMoved { .. } => 4,
            Self::PointerButton { .. } => 5,
            Self::ControlStateChanged { .. } => 6,
            Self::DisplayLayoutChanged { .. } => 7,
            Self::OverflowResync { .. } => 8,
        }
    }

    /// What `host_event_id` answers: the window, control, output or button,
    /// or how many events an overflow dropped.
    pub const fn id(&self) -> u64 {
        match *self {
            Self::WindowMoved { window_id, .. }
            | Self::WindowOpened { window_id, .. }
            | Self::WindowClosed { window_id, .. } => window_id,
            Self::PointerMoved { .. } => 0,
            Self::PointerButton { button, .. } => button as u64,
            Self::ControlStateChanged { control_id, .. } => control_id,
            Self::DisplayLayoutChanged { output_id, .. } => output_id as u64,
            Self::OverflowResync { dropped_count } => dropped_count as u64,
        }
    }

    /// What `host_event_value` answers, by field: a rectangle or position
    /// first, then a velocity, scale or pressed state. Absent fields are 0.
    pub fn values(&self) -> [f32; 6] {
        match *self {
            Self::WindowMoved {
                rect: [x, y, w, h],
                velocity: [vx, vy],
                ..
            } => [x, y, w, h, vx, vy],
            Self::WindowOpened {
                rect: [x, y, w, h], ..
            } => [x, y, w, h, 0.0, 0.0],
            Self::PointerMoved {
                pos: [x, y],
                vel: [vx, vy],
                ..
            } => [x, y, vx, vy, 0.0, 0.0],
            Self::PointerButton {
                pressed,
                pos: [x, y],
                ..
            } => [x, y, f32::from(u8::from(pressed)), 0.0, 0.0, 0.0],
            Self::ControlStateChanged { value, .. } => [value, 0.0, 0.0, 0.0, 0.0, 0.0],
            Self::DisplayLayoutChanged {
                bounds: [x, y, w, h],
                scale,
                ..
            } => [x, y, w, h, scale, 0.0],
            Self::WindowClosed { .. } | Self::OverflowResync { .. } => [0.0; 6],
        }
    }

    /// When it happened, or 0 for an event that carries no time.
    pub const fn timestamp_ms(&self) -> f64 {
        match *self {
            Self::WindowMoved { timestamp_ms, .. }
            | Self::WindowOpened { timestamp_ms, .. }
            | Self::WindowClosed { timestamp_ms, .. }
            | Self::PointerMoved { timestamp_ms, .. }
            | Self::PointerButton { timestamp_ms, .. } => timestamp_ms,
            Self::ControlStateChanged { .. }
            | Self::DisplayLayoutChanged { .. }
            | Self::OverflowResync { .. } => 0.0,
        }
    }

    pub(crate) const fn is_window_geometry(&self) -> bool {
        matches!(
            self,
            Self::WindowMoved { .. } | Self::WindowOpened { .. } | Self::WindowClosed { .. }
        )
    }

    /// Whether this tells what the person does with the pointer.
    pub(crate) const fn is_pointer_input(&self) -> bool {
        matches!(self, Self::PointerMoved { .. } | Self::PointerButton { .. })
    }

    /// Whether this tells a control of SeedDesk's own changing: a bar button
    /// switching, minimising or restoring its window. It says nothing of where
    /// the pointer is, so it is withheld only where the world may not link
    /// controls ([`super::WorldPolicy::allow_link_controls`]), never merely
    /// because the pointer is.
    pub(crate) const fn is_control_input(&self) -> bool {
        matches!(self, Self::ControlStateChanged { .. })
    }

    fn is_finite(&self) -> bool {
        self.timestamp_ms().is_finite() && self.values().iter().all(|v| v.is_finite())
    }

    const fn subject(&self) -> Subject {
        match *self {
            Self::WindowMoved { window_id, .. }
            | Self::WindowOpened { window_id, .. }
            | Self::WindowClosed { window_id, .. } => Subject::Window(window_id),
            Self::PointerMoved { .. } | Self::PointerButton { .. } => Subject::Pointer,
            Self::ControlStateChanged { control_id, .. } => Subject::Control(control_id),
            Self::DisplayLayoutChanged { output_id, .. } => Subject::Output(output_id),
            Self::OverflowResync { .. } => Subject::Queue,
        }
    }

    /// The sampled place of a motion event: one sample of something that
    /// moves continuously, which a full queue may give up. Everything else
    /// is discrete.
    fn sample(&self) -> Option<[f32; 4]> {
        match *self {
            Self::WindowMoved { rect, .. } => Some(rect),
            Self::PointerMoved { pos: [x, y], .. } => Some([x, y, 0.0, 0.0]),
            Self::ControlStateChanged { value, .. } => Some([value, 0.0, 0.0, 0.0]),
            _ => None,
        }
    }
}

/// How one stream of motion samples reaches the module.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum EventDeliveryMode {
    /// Only the newest sample of each window, pointer or control.
    #[default]
    State,
    /// Every sample in order, so a movement there and back within one frame
    /// is still seen.
    History,
}

/// The delivery mode of each stream that has samples to coalesce. Discrete
/// events always arrive one by one, and a display layout always as its
/// newest state.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct EventModes {
    pub window_motion: EventDeliveryMode,
    pub pointer_motion: EventDeliveryMode,
    pub control_values: EventDeliveryMode,
}

impl EventModes {
    pub const HISTORY: Self = Self {
        window_motion: EventDeliveryMode::History,
        pointer_motion: EventDeliveryMode::History,
        control_values: EventDeliveryMode::History,
    };

    fn keeps_only_newest(&self, event: &WorldEvent) -> bool {
        let mode = match event {
            WorldEvent::WindowMoved { .. } => self.window_motion,
            WorldEvent::PointerMoved { .. } => self.pointer_motion,
            WorldEvent::ControlStateChanged { .. } => self.control_values,
            WorldEvent::DisplayLayoutChanged { .. } => EventDeliveryMode::State,
            _ => EventDeliveryMode::History,
        };
        mode == EventDeliveryMode::State
    }
}

/// Events waiting for the next `world_step`, oldest first.
#[derive(Debug)]
pub struct WorldEventQueue {
    events: VecDeque<WorldEvent>,
    modes: EventModes,
    dropped: u32,
    /// The buttons whose press was delivered and whose release was not.
    held: Vec<u32>,
    /// Set to a time while the next batch owes a release of every held button.
    release_held_at: Option<f64>,
}

impl WorldEventQueue {
    pub fn new(modes: EventModes) -> Self {
        Self {
            events: VecDeque::with_capacity(MAX_QUEUED_EVENTS),
            modes,
            dropped: 0,
            held: Vec::with_capacity(MAX_HELD_BUTTONS),
            release_held_at: None,
        }
    }

    /// Queues `event`. Refuses one with a number that is not finite, and the
    /// release of a button the module does not believe is down.
    pub fn push(&mut self, event: WorldEvent) -> bool {
        if !event.is_finite() {
            return false;
        }
        if let WorldEvent::OverflowResync { dropped_count } = event {
            self.dropped = self.dropped.saturating_add(dropped_count);
            self.shrink_to_limit();
            return true;
        }
        if let WorldEvent::PointerButton {
            button,
            pressed: false,
            ..
        } = event
        {
            if !self.is_down(button) {
                return false;
            }
        }
        if self.modes.keeps_only_newest(&event) {
            // At most one earlier sample of a subject is ever queued.
            let superseded = self.events.iter().position(|queued| {
                queued.kind_code() == event.kind_code() && queued.subject() == event.subject()
            });
            if let Some(index) = superseded {
                self.events.remove(index);
            }
        }
        if self.events.len() >= self.limit() {
            self.thin_samples();
        }
        while self.events.len() >= self.limit() {
            if event.sample().is_some() && self.events.iter().all(|e| e.sample().is_none()) {
                // Only discrete events are queued, and they outrank a sample.
                self.dropped = self.dropped.saturating_add(1);
                self.shrink_to_limit();
                return true;
            }
            self.drop_one();
        }
        self.events.push_back(event);
        true
    }

    pub fn is_empty(&self) -> bool {
        self.events.is_empty() && self.dropped == 0 && self.release_held_at.is_none()
    }

    /// How many events the next step would receive.
    pub fn len(&self) -> usize {
        self.events.len() + MAX_QUEUED_EVENTS - self.limit()
    }

    /// Moves everything queued into `batch`, led by an
    /// [`WorldEvent::OverflowResync`] if any event was dropped and then by
    /// the releases [`Self::release_buttons`] owes.
    pub fn drain_into(&mut self, batch: &mut Vec<WorldEvent>) {
        batch.clear();
        let dropped_count = std::mem::take(&mut self.dropped);
        if dropped_count > 0 {
            batch.push(WorldEvent::OverflowResync { dropped_count });
        }
        if let Some(timestamp_ms) = self.release_held_at.take() {
            batch.extend(self.held.drain(..).map(|button| WorldEvent::PointerButton {
                button,
                pressed: false,
                pos: [0.0; 2],
                timestamp_ms,
            }));
        }
        for event in self.events.drain(..) {
            if let WorldEvent::PointerButton {
                button, pressed, ..
            } = event
            {
                if !pressed {
                    self.held.retain(|held| *held != button);
                } else if !self.held.contains(&button) {
                    if self.held.len() == MAX_HELD_BUTTONS {
                        self.dropped = self.dropped.saturating_add(1);
                        continue;
                    }
                    self.held.push(button);
                }
            }
            batch.push(event);
        }
    }

    /// Lets go of every button the module believes is down: the next batch
    /// releases them at the origin, at `timestamp_ms`. Their real releases
    /// are refused from here on.
    pub(crate) fn release_buttons(&mut self, timestamp_ms: f64) {
        if !self.held.is_empty() && self.release_held_at.is_none() {
            self.release_held_at = Some(timestamp_ms);
            self.shrink_to_limit();
        }
    }

    /// Whether `button` is down once everything queued is delivered.
    fn is_down(&self, button: u32) -> bool {
        let queued = self.events.iter().rev().find_map(|event| match *event {
            WorldEvent::PointerButton {
                button: queued,
                pressed,
                ..
            } if queued == button => Some(pressed),
            _ => None,
        });
        queued.unwrap_or_else(|| self.release_held_at.is_none() && self.held.contains(&button))
    }

    /// Forgets the queued events `withheld` picks, as if they had never been
    /// pushed: the module is not told how many there were.
    pub(crate) fn withhold(&mut self, withheld: impl Fn(&WorldEvent) -> bool) {
        self.events.retain(|event| !withheld(event));
    }

    /// How many events fit. The resync marker and each owed release take one
    /// of the [`MAX_QUEUED_EVENTS`] places.
    fn limit(&self) -> usize {
        let releases = self.release_held_at.map_or(0, |_| self.held.len());
        MAX_QUEUED_EVENTS - usize::from(self.dropped > 0) - releases
    }

    fn shrink_to_limit(&mut self) {
        while self.events.len() > self.limit() {
            self.drop_one();
        }
    }

    /// Removes about every second sample that its subject merely passed
    /// through, halving the resolution of a straight movement. Turning
    /// points and corners, the samples around a discrete event and each
    /// subject's newest sample all stay, so no loss is counted.
    fn thin_samples(&mut self) {
        let mut passed_through = [false; MAX_QUEUED_EVENTS];
        for index in 1..self.events.len() {
            let Some(here) = self.events[index].sample() else {
                continue;
            };
            let subject = self.events[index].subject();
            // The nearest event of the subject on each side. A neighbour
            // removed by this pass keeps this sample in its place.
            let before = (0..index)
                .rev()
                .find(|&at| self.events[at].subject() == subject);
            let after = (index + 1..self.events.len())
                .map(|at| &self.events[at])
                .find(|event| event.subject() == subject);
            let (Some(before), Some(after)) = (before, after.and_then(WorldEvent::sample)) else {
                continue;
            };
            if passed_through[before] {
                continue;
            }
            let Some(before) = self.events[before].sample() else {
                continue;
            };
            passed_through[index] = lies_on_the_way(before, here, after);
        }
        let mut index = 0;
        self.events.retain(|_| {
            let keep = !passed_through[index];
            index += 1;
            keep
        });
    }

    /// Drops the oldest sample that a later event of its subject supersedes,
    /// else the oldest sample, else the oldest event.
    fn drop_one(&mut self) {
        let superseded = (0..self.events.len()).find(|&index| {
            let event = &self.events[index];
            event.sample().is_some()
                && self
                    .events
                    .range(index + 1..)
                    .any(|later| later.subject() == event.subject())
        });
        let index = superseded
            .or_else(|| self.events.iter().position(|e| e.sample().is_some()))
            .unwrap_or(0);
        self.events.remove(index);
        self.dropped = self.dropped.saturating_add(1);
    }
}

/// Whether going from `a` over `b` to `c` keeps its direction: `b` is the
/// farthest point on no axis, and the path turns less than 30 degrees there.
fn lies_on_the_way(a: [f32; 4], b: [f32; 4], c: [f32; 4]) -> bool {
    // Squared lengths, so in f64, where no finite f32 overflows them.
    let (mut along, mut first, mut second) = (0.0f64, 0.0f64, 0.0f64);
    for axis in 0..b.len() {
        let [a, b, c] = [a, b, c].map(|point| f64::from(point[axis]));
        if (b > a && b > c) || (b < a && b < c) {
            return false;
        }
        along += (b - a) * (c - b);
        first += (b - a) * (b - a);
        second += (c - b) * (c - b);
    }
    along * along >= STRAIGHT_COS_SQUARED * first * second
}
