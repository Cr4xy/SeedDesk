//! A fixed-timestep clock for simulations run as ping-pong passes: how many steps a frame
//! runs, and how far between the last two states it is shown.
//!
//! Steps are counted on the presentation clock itself rather than summed from frame to frame,
//! so a simulation reaches the same step at the same moment whatever the display's refresh.

const SECOND_NS: u128 = 1_000_000_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SimClockConfig {
    /// Steps a second, held in 1 to [`SimClock::MAX_STEP_HZ`].
    pub step_hz: u32,
    /// The longest stretch of time one frame simulates. A longer gap between frames is cut to
    /// it and the rest never simulated. Below one refresh interval it slows the simulation.
    pub max_catchup_ns: u64,
    /// How long after its last disturbance a simulation is taken to have come to rest, and
    /// stops asking for frames; `None` keeps it running.
    pub settle_after_ns: Option<u64>,
}

impl SimClockConfig {
    /// `step_hz` steps a second, catching up at most 100 ms and never settling.
    pub const fn new(step_hz: u32) -> Self {
        Self {
            step_hz,
            max_catchup_ns: 100_000_000,
            settle_after_ns: None,
        }
    }
}

/// What one frame does with its simulation.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SimFrame {
    /// How many steps to run before showing it.
    pub step_count: u32,
    /// How far from the state before the last step (0) to the last one (1) the frame's moment
    /// is, for a display pass to mix the two by.
    pub interpolation_alpha: f32,
    /// Whether the simulation is still moving and wants another frame.
    pub active: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SimClock {
    config: SimClockConfig,
    /// The step the simulation stands at, counted from the presentation clock's zero; `None`
    /// before its first frame.
    step: Option<u64>,
    disturbed_ns: u64,
    /// The time of the last frame, and whether something acted on the simulation since.
    shown_ns: u64,
    disturbed_since: bool,
    active: bool,
}

impl SimClock {
    pub const MAX_STEP_HZ: u32 = 1000;

    pub fn new(config: SimClockConfig) -> Self {
        Self {
            config: SimClockConfig {
                step_hz: config.step_hz.clamp(1, Self::MAX_STEP_HZ),
                ..config
            },
            step: None,
            disturbed_ns: 0,
            shown_ns: 0,
            disturbed_since: false,
            active: true,
        }
    }

    pub fn config(&self) -> SimClockConfig {
        self.config
    }

    pub fn is_active(&self) -> bool {
        self.active
    }

    /// Sets the simulation moving (again) from `now_ns`, as something acts on it. Called before
    /// [`Self::advance`] in the frame that first shows it.
    pub fn disturb(&mut self, now_ns: u64) {
        if !self.active {
            // The time it rested is not caught up on.
            self.step = Some(self.position(now_ns).0);
            self.active = true;
        }
        // An event may come in late; it never takes back a later one.
        self.disturbed_ns = self.disturbed_ns.max(now_ns);
        self.disturbed_since = true;
    }

    /// Moves on to the frame shown at `now_ns` on the presentation clock. The first frame runs
    /// no step, and neither does one whose time is before the last one's, from where the clock
    /// then goes on: the simulation has rested as long as it had.
    pub fn advance(&mut self, now_ns: u64) -> SimFrame {
        let (step, alpha) = self.position(now_ns);
        let before = match self.step.replace(step) {
            Some(before) => before,
            None => {
                self.disturbed_ns = self.disturbed_ns.max(now_ns);
                step
            }
        };
        if now_ns < self.shown_ns {
            let rested = if self.disturbed_since {
                0
            } else {
                self.shown_ns.saturating_sub(self.disturbed_ns)
            };
            self.disturbed_ns = now_ns.saturating_sub(rested);
        }
        self.shown_ns = now_ns;
        self.disturbed_since = false;
        if !self.active {
            return Self::at_rest(0);
        }
        let most = u128::from(self.config.max_catchup_ns) * u128::from(self.config.step_hz);
        let most = u32::try_from(most / SECOND_NS).unwrap_or(u32::MAX).max(1);
        let step_count =
            u32::try_from(step.saturating_sub(before)).map_or(most, |count| count.min(most));
        let resting = now_ns.saturating_sub(self.disturbed_ns);
        if self
            .config
            .settle_after_ns
            .is_some_and(|settle| resting >= settle)
        {
            self.active = false;
            return Self::at_rest(step_count);
        }
        SimFrame {
            step_count,
            interpolation_alpha: alpha,
            active: true,
        }
    }

    fn at_rest(step_count: u32) -> SimFrame {
        SimFrame {
            step_count,
            interpolation_alpha: 1.0,
            active: false,
        }
    }

    /// The step `now_ns` falls in, and how far into it. Timestamps are cut to whole
    /// nanoseconds, so one a nanosecond short of a step counts as on it: frames at 60 Hz run
    /// ten steps of 600 Hz each rather than now nine, now eleven.
    fn position(&self, now_ns: u64) -> (u64, f32) {
        let scaled = (u128::from(now_ns) + 1) * u128::from(self.config.step_hz);
        let step = u64::try_from(scaled / SECOND_NS).unwrap_or(u64::MAX);
        (step, (scaled % SECOND_NS) as f32 / SECOND_NS as f32)
    }
}
