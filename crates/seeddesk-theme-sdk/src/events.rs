//! The events a step receives. They stay readable, by index, until the step
//! returns.

use crate::ffi;

/// One input to the world, as the sandbox's queue delivers it.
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
    /// Samples were dropped before the events that follow.
    OverflowResync {
        dropped_count: u32,
    },
}

impl WorldEvent {
    /// Builds the event from what `host_event_kind`, `host_event_id`,
    /// `host_event_value` (by field) and `host_event_time_ms` answer, or none
    /// for a kind this SDK does not know.
    #[must_use]
    pub fn from_wire(kind: i32, id: u64, values: [f32; 6], timestamp_ms: f64) -> Option<Self> {
        let [a, b, c, d, e, f] = values;
        Some(match kind {
            1 => Self::WindowMoved {
                window_id: id,
                rect: [a, b, c, d],
                velocity: [e, f],
                timestamp_ms,
            },
            2 => Self::WindowOpened {
                window_id: id,
                rect: [a, b, c, d],
                timestamp_ms,
            },
            3 => Self::WindowClosed {
                window_id: id,
                timestamp_ms,
            },
            4 => Self::PointerMoved {
                pos: [a, b],
                vel: [c, d],
                timestamp_ms,
            },
            5 => Self::PointerButton {
                button: id as u32,
                pressed: c != 0.0,
                pos: [a, b],
                timestamp_ms,
            },
            6 => Self::ControlStateChanged {
                control_id: id,
                value: a,
            },
            7 => Self::DisplayLayoutChanged {
                output_id: id as u32,
                bounds: [a, b, c, d],
                scale: e,
            },
            8 => Self::OverflowResync {
                dropped_count: id as u32,
            },
            _ => return None,
        })
    }

    /// What `host_event_kind` answers.
    #[must_use]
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

    /// What `host_event_id` answers: the window, control, output or button, or
    /// how many events an overflow dropped.
    #[must_use]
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

    /// What `host_event_value` answers, by field.
    #[must_use]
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

    /// What `host_event_time_ms` answers: 0 for an event that carries no time.
    #[must_use]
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
}

/// How many events this step received; 0 outside `world_step`.
#[must_use]
pub fn event_count() -> usize {
    // SAFETY: takes no pointer.
    usize::try_from(unsafe { ffi::host_event_count() }).unwrap_or(0)
}

/// The event at `index`, or none past the end or for a kind newer than this
/// SDK.
#[must_use]
pub fn event(index: usize) -> Option<WorldEvent> {
    let index = i32::try_from(index).ok()?;
    // SAFETY: takes no pointer.
    let kind = unsafe { ffi::host_event_kind(index) };
    // Every call costs fuel, so only what the kind carries is asked for: how
    // many values, whether an id and whether a time.
    let (fields, has_id, has_time) = match kind {
        1 => (6, true, true),
        2 => (4, true, true),
        3 => (0, true, true),
        4 => (4, false, true),
        5 => (3, true, true),
        6 => (1, true, false),
        7 => (5, true, false),
        8 => (0, true, false),
        _ => return None,
    };
    let mut values = [0.0; 6];
    for (field, value) in (0..fields).zip(&mut values) {
        // SAFETY: takes no pointer.
        *value = unsafe { ffi::host_event_value(index, field) };
    }
    let (mut id, mut timestamp_ms) = (0, 0.0);
    if has_id {
        // SAFETY: takes no pointer.
        id = unsafe { ffi::host_event_id(index) } as u64;
    }
    if has_time {
        // SAFETY: takes no pointer.
        timestamp_ms = unsafe { ffi::host_event_time_ms(index) };
    }
    WorldEvent::from_wire(kind, id, values, timestamp_ms)
}

/// The events of this step from the first on, oldest first.
#[must_use]
pub fn events() -> Events {
    Events {
        next: 0,
        count: event_count(),
    }
}

/// The step's events in order; see [`events`].
#[derive(Clone, Debug)]
pub struct Events {
    next: usize,
    count: usize,
}

impl Events {
    /// The next event, passing over kinds newer than this SDK.
    pub fn next_event(&mut self) -> Option<WorldEvent> {
        while self.next < self.count {
            let index = self.next;
            self.next += 1;
            if let Some(event) = event(index) {
                return Some(event);
            }
        }
        None
    }
}

impl Iterator for Events {
    type Item = WorldEvent;

    fn next(&mut self) -> Option<WorldEvent> {
        self.next_event()
    }
}
