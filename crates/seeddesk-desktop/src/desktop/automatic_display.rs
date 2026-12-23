//! Optional automatic display policy. Every sample/filter is memory-only;
//! only explicit human choices and a manual override change preferences.
use super::*;
use seeddesk_core::desktop_protocol::{
    validate_sensor_target, AmbientLightSample, AmbientLightUnit, PanelBacklight,
    PhysicalOutputTarget, PowerOperation, PowerOutcome, PowerResult, SensorClaim,
    SensorServiceStatus, SensorState, SensorSubscriptions,
};

const ROTATION_STABLE_MICROS: u64 = 500_000;
const BRIGHTNESS_COALESCE_MICROS: u64 = 750_000;

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub(super) struct AutomaticDisplayPreferences {
    pub rotation_enabled: bool,
    pub rotation_locked: bool,
    pub ambient_enabled: bool,
    pub manual_override: bool,
    pub target: Option<AutomaticDisplayTarget>,
    #[serde(flatten)]
    pub carried: BTreeMap<String, serde_json::Value>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct AutomaticDisplayTarget {
    pub connector: String,
    pub monitor_fingerprint: String,
}

impl AutomaticDisplayTarget {
    /// The lasting identity of a display, where it has one.
    pub(super) fn of(target: &PhysicalOutputTarget) -> Option<Self> {
        Some(Self {
            connector: target.name.clone(),
            monitor_fingerprint: target.monitor_fingerprint.clone()?,
        })
    }

    pub(super) fn matches(&self, target: &PhysicalOutputTarget) -> bool {
        self.connector == target.name
            && Some(&self.monitor_fingerprint) == target.monitor_fingerprint.as_ref()
            && validate_sensor_target(target).is_ok()
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
struct Wait {
    remaining: u64,
    started: bool,
}
impl Wait {
    fn new(remaining: u64) -> Self {
        Self {
            remaining,
            started: false,
        }
    }
    fn advance(&mut self, elapsed: u64) {
        if self.started {
            self.remaining = self.remaining.saturating_sub(elapsed);
        }
        self.started = true;
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct AmbientFilter {
    unit: AmbientLightUnit,
    anchor_light: f64,
    anchor_level: u32,
    filtered: f64,
    desired: u32,
    wait: Wait,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(super) enum AutomaticDisplayFailure {
    Rotation,
    Brightness,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub(super) struct AutomaticDisplayPolicy {
    subscription: Option<SensorSubscriptions>,
    target: Option<PhysicalOutputTarget>,
    epoch: u64,
    sample_serial: u64,
    manual: Option<(String, u64)>,
    candidate: Option<DisplayOrientation>,
    attempted: Option<DisplayOrientation>,
    rotation_wait: Wait,
    filter: Option<AmbientFilter>,
    rotation_request: Option<u64>,
    brightness_request: Option<u64>,
    /// A failed native write waits for a new sample or explicit Resume.
    brightness_failed_sample: Option<u64>,
    pub failure: Option<AutomaticDisplayFailure>,
}

struct Input<'a> {
    target: Option<PhysicalOutputTarget>,
    orientation: Option<DisplayOrientation>,
    awake: bool,
    sensor: &'a SensorState,
    panel: Option<&'a PanelBacklight>,
}

#[derive(Default)]
struct Decision {
    subscription: Option<SensorSubscriptions>,
    rotate: Option<(PhysicalOutputTarget, DisplayOrientation)>,
    brightness: Option<(PanelBacklight, u32)>,
    manual_override: bool,
}

impl AutomaticDisplayPolicy {
    fn reset_samples(&mut self) {
        self.sample_serial = 0;
        self.candidate = None;
        self.attempted = None;
        self.filter = None;
        self.brightness_failed_sample = None;
    }

    fn step(&mut self, preferences: &AutomaticDisplayPreferences, input: Input<'_>) -> Decision {
        let mut decision = Decision::default();
        let target = input.target.filter(|target| {
            preferences
                .target
                .as_ref()
                .is_some_and(|selected| selected.matches(target))
        });
        let panel = input
            .panel
            .filter(|panel| Some(&panel.target) == target.as_ref());
        if self.target != target {
            self.reset_samples();
            self.target = target.clone();
            self.manual = None;
        }
        if self.epoch != input.sensor.epoch {
            self.reset_samples();
            self.epoch = input.sensor.epoch;
        }
        let manual = panel.map(|panel| (panel.id.clone(), panel.manual_serial));
        if preferences.ambient_enabled
            && !preferences.manual_override
            && self.manual.as_ref().is_some_and(|old| {
                manual
                    .as_ref()
                    .is_some_and(|new| old.0 == new.0 && old.1 != new.1)
            })
        {
            decision.manual_override = true;
        }
        self.manual = manual;
        let accelerometer = input.awake
            && target.is_some()
            && preferences.rotation_enabled
            && !preferences.rotation_locked;
        let ambient_light = input.awake
            && target.is_some()
            && preferences.ambient_enabled
            && !preferences.manual_override
            && !decision.manual_override
            && panel.is_some_and(|panel| panel.writable);
        let subscription = SensorSubscriptions {
            target: (accelerometer || ambient_light)
                .then(|| target.clone())
                .flatten(),
            accelerometer,
            ambient_light,
        };
        if self.subscription.as_ref() != Some(&subscription) {
            let notify = self
                .subscription
                .as_ref()
                .is_some_and(SensorSubscriptions::requested)
                || subscription.requested();
            self.reset_samples();
            self.subscription = Some(subscription.clone());
            if notify {
                decision.subscription = Some(subscription.clone());
            }
        }
        let observed = input.sensor.service == SensorServiceStatus::Connected
            && input.sensor.target == subscription.target;
        if !accelerometer || !observed || input.sensor.accelerometer != SensorClaim::Claimed {
            self.candidate = None;
        }
        if !ambient_light || !observed || input.sensor.ambient_light != SensorClaim::Claimed {
            self.filter = None;
        }
        let new_sample = self.sample_serial != input.sensor.sample_serial;
        if observed && new_sample {
            self.sample_serial = input.sensor.sample_serial;
            if accelerometer
                && input.sensor.accelerometer == SensorClaim::Claimed
                && self.candidate != input.sensor.orientation
            {
                self.candidate = input.sensor.orientation;
                self.attempted = None;
                self.rotation_wait = Wait::new(ROTATION_STABLE_MICROS);
            }
            if ambient_light && input.sensor.ambient_light == SensorClaim::Claimed {
                if let (Some(sample), Some(panel)) =
                    (input.sensor.light.filter(|sample| sample.valid()), panel)
                {
                    self.observe_light(sample, panel);
                } else {
                    self.filter = None;
                }
            }
        }
        if accelerometer
            && observed
            && input.sensor.accelerometer == SensorClaim::Claimed
            && self.rotation_request.is_none()
            && self.rotation_wait.remaining == 0
        {
            if let Some(orientation) = self.candidate.filter(|orientation| {
                Some(*orientation) != input.orientation && Some(*orientation) != self.attempted
            }) {
                if let Some(target) = target {
                    self.attempted = Some(orientation);
                    decision.rotate = Some((target, orientation));
                }
            }
        }
        if ambient_light
            && observed
            && self.brightness_request.is_none()
            && self.brightness_failed_sample != Some(input.sensor.sample_serial)
        {
            if let (Some(filter), Some(panel)) = (&mut self.filter, panel) {
                let hysteresis = (panel.maximum / 50).max(1);
                if filter.wait.remaining == 0 && panel.level.abs_diff(filter.desired) >= hysteresis
                {
                    let step = (panel.maximum / 10).max(1);
                    let level = filter.desired.clamp(
                        panel.level.saturating_sub(step).max(1),
                        panel.level.saturating_add(step).min(panel.maximum),
                    );
                    if level != panel.level {
                        decision.brightness = Some((panel.clone(), level));
                        filter.wait = Wait::new(BRIGHTNESS_COALESCE_MICROS);
                    }
                }
            }
        }
        decision
    }

    fn observe_light(&mut self, sample: AmbientLightSample, panel: &PanelBacklight) {
        if self
            .filter
            .as_ref()
            .is_none_or(|filter| filter.unit != sample.unit)
        {
            self.filter = Some(AmbientFilter {
                unit: sample.unit,
                anchor_light: sample.level + 1.0,
                anchor_level: panel.level.max(1),
                filtered: sample.level,
                desired: panel.level,
                wait: Wait::new(BRIGHTNESS_COALESCE_MICROS),
            });
            return;
        }
        let filter = self.filter.as_mut().expect("ambient anchor established");
        filter.filtered = filter.filtered * 0.75 + sample.level * 0.25;
        // A relative curve anchored at the person's current native level.
        // It makes no lux calibration claim about another sensor or panel.
        let gain = ((filter.filtered + 1.0) / filter.anchor_light).sqrt();
        let floor = (panel.maximum / 20).max(1);
        filter.desired = ((f64::from(filter.anchor_level) * gain)
            .round()
            .clamp(f64::from(floor), f64::from(panel.maximum))) as u32;
    }

    fn advance(&mut self, elapsed: u64) {
        self.rotation_wait.advance(elapsed);
        if let Some(filter) = &mut self.filter {
            filter.wait.advance(elapsed);
        }
    }
    fn wake(&self) -> Option<u64> {
        self.candidate
            .filter(|candidate| Some(*candidate) != self.attempted)
            .and((self.rotation_wait.remaining > 0).then_some(self.rotation_wait.remaining))
            .into_iter()
            .chain(
                self.filter.as_ref().and_then(|filter| {
                    (filter.wait.remaining > 0).then_some(filter.wait.remaining)
                }),
            )
            .min()
    }
}

/// Non-GUI commands. Target choices carry the physical object a press began
/// on; a stale selection is refused without replacing the stored choice.
pub(super) enum AutomaticDisplayCommand {
    Select(PhysicalOutputTarget),
    Rotation(bool),
    RotationLock(bool),
    Ambient(bool),
    ResumeAmbient,
}

pub(super) fn automatic_display_command(
    state: &mut DesktopState,
    command: AutomaticDisplayCommand,
) -> DesktopAction {
    let reset_manual_baseline = matches!(
        &command,
        AutomaticDisplayCommand::Select(_)
            | AutomaticDisplayCommand::ResumeAmbient
            | AutomaticDisplayCommand::Ambient(true)
    );
    let selection = match &command {
        AutomaticDisplayCommand::Select(target) => {
            if validate_sensor_target(target).is_err()
                || !state
                    .displays
                    .iter()
                    .chain(&state.disabled_displays)
                    .any(|display| target.matches_display(display))
            {
                return DesktopAction::None;
            }
            Some(AutomaticDisplayTarget::of(target).expect("validated fingerprint"))
        }
        _ => None,
    };
    update_persistent_state(state, |persistent| {
        let preferences = &mut persistent.automatic_display;
        match command {
            AutomaticDisplayCommand::Select(_) => preferences.target = selection,
            AutomaticDisplayCommand::Rotation(enabled) => preferences.rotation_enabled = enabled,
            AutomaticDisplayCommand::RotationLock(locked) => preferences.rotation_locked = locked,
            AutomaticDisplayCommand::Ambient(enabled) => {
                preferences.ambient_enabled = enabled;
            }
            AutomaticDisplayCommand::ResumeAmbient => preferences.manual_override = false,
        }
    });
    update_generation_state(state, |generation| {
        generation.automatic_display.reset_samples();
        generation.automatic_display.subscription = None;
        if reset_manual_baseline {
            generation.automatic_display.manual = None;
        }
        generation.automatic_display.rotation_request = None;
        generation.automatic_display.brightness_request = None;
        generation.automatic_display.failure = None;
    });
    desktop_actions([
        DesktopAction::Power {
            operation: PowerOperation::Sensors {
                subscription: SensorSubscriptions::default(),
            },
        },
        DesktopAction::SavePersistentState { request: None },
        settle_automatic_display(state),
    ])
}

pub(super) fn advance_automatic_display(state: &mut DesktopState, elapsed: u64) {
    update_generation_state(state, |generation| {
        generation.automatic_display.advance(elapsed)
    });
}

pub(super) fn automatic_display_wake_pending(state: &DesktopState) -> bool {
    generation_state(state).automatic_display.wake().is_some()
}

pub(super) fn schedule_automatic_display_wake(state: &mut DesktopState) {
    if let Some(micros) = generation_state(state).automatic_display.wake() {
        request_wake(state, micros.max(1));
    }
}

pub(super) fn complete_automatic_display(state: &mut DesktopState, result: PowerResult) {
    let sample = state.power.sensors.sample_serial;
    update_generation_state(state, |generation| {
        let policy = &mut generation.automatic_display;
        if policy.rotation_request == Some(result.request) {
            policy.rotation_request = None;
            if result.outcome != PowerOutcome::Accepted {
                policy.failure = Some(AutomaticDisplayFailure::Rotation);
            }
        }
        if policy.brightness_request == Some(result.request) {
            policy.brightness_request = None;
            if result.outcome == PowerOutcome::Accepted {
                if let Some(filter) = &mut policy.filter {
                    filter.wait = Wait::new(BRIGHTNESS_COALESCE_MICROS);
                }
            }
            if result.outcome != PowerOutcome::Accepted {
                policy.brightness_failed_sample = Some(sample);
                policy.failure = Some(AutomaticDisplayFailure::Brightness);
            }
        }
    });
}

pub(super) fn settle_automatic_display(state: &mut DesktopState) -> DesktopAction {
    let generation = generation_state(state);
    let preferences = persistent_state(state).automatic_display.clone();
    let target = preferences.target.as_ref().and_then(|selected| {
        state
            .displays
            .iter()
            .filter_map(DesktopDisplay::physical_target)
            .find(|target| selected.matches(target))
    });
    let panel = state
        .power
        .panel_backlights
        .iter()
        .find(|panel| Some(&panel.target) == target.as_ref());
    let input = Input {
        orientation: target
            .as_ref()
            .and_then(|target| {
                state
                    .displays
                    .iter()
                    .find(|display| target.matches_display(display))
            })
            .map(|display| display.orientation),
        target,
        awake: state.power.session_active
            && !state.power.preparing
            && state.power.display_power == seeddesk_core::desktop_protocol::DisplayPower::On
            && !generation.locked()
            && generation.shutdown.is_none()
            && !matches!(
                state.display_change,
                seeddesk_core::desktop_protocol::DisplayChange::Pending { .. }
                    | seeddesk_core::desktop_protocol::DisplayChange::Saving { .. }
            ),
        sensor: &state.power.sensors,
        panel,
    };
    let mut policy = generation.automatic_display.clone();
    let decision = policy.step(&preferences, input);
    let mut actions = Vec::new();
    if let Some(subscription) = decision.subscription {
        actions.push(DesktopAction::Power {
            operation: PowerOperation::Sensors { subscription },
        });
    }
    if decision.manual_override {
        update_persistent_state(state, |persistent| {
            persistent.automatic_display.manual_override = true
        });
        actions.push(DesktopAction::SavePersistentState { request: None });
    }
    let mut next = generation
        .power
        .next_request
        .max(state.power.last_result.map_or(0, |result| result.request));
    if let Some((target, orientation)) = decision.rotate {
        next = next.saturating_add(1).max(1);
        policy.rotation_request = Some(next);
        actions.push(DesktopAction::OrientDisplay {
            request: next,
            target,
            orientation,
        });
    }
    if let Some((panel, level)) = decision.brightness {
        next = next.saturating_add(1).max(1);
        policy.brightness_request = Some(next);
        actions.push(DesktopAction::Power {
            operation: PowerOperation::PanelBrightness {
                request: next,
                target: panel.target,
                device: panel.id,
                level,
                manual_serial: panel.manual_serial,
            },
        });
    }
    update_generation_state(state, |generation| {
        generation.automatic_display = policy;
        generation.power.next_request = next;
    });
    schedule_automatic_display_wake(state);
    desktop_actions(actions)
}

/// Call for manual UI/key brightness actions before settling automation.
pub(super) fn manual_brightness_action(state: &mut DesktopState, action: &DesktopAction) -> bool {
    let preferences = persistent_state(state).automatic_display.clone();
    if !preferences.ambient_enabled || preferences.manual_override {
        return false;
    }
    let selected = |panel: &&PanelBacklight| {
        preferences
            .target
            .as_ref()
            .is_some_and(|selected| selected.matches(&panel.target))
    };
    let manual = match action {
        DesktopAction::Power {
            operation: PowerOperation::Brightness { device, .. },
        } => state
            .power
            .panel_backlights
            .iter()
            .filter(selected)
            .any(|panel| panel.legacy_id == *device),
        DesktopAction::Power {
            operation: PowerOperation::DeviceBrightness { device, .. },
        } => state
            .power
            .panel_backlights
            .iter()
            .filter(selected)
            .any(|panel| panel.id == *device),
        DesktopAction::Batch { actions } => {
            let mut changed = false;
            for action in actions {
                changed |= manual_brightness_action(state, action);
            }
            return changed;
        }
        _ => false,
    };
    if manual {
        update_persistent_state(state, |persistent| {
            persistent.automatic_display.manual_override = true
        });
    }
    manual
}

pub(super) fn settle_automatic_display_action(
    state: &mut DesktopState,
    action: DesktopAction,
) -> DesktopAction {
    let manual = manual_brightness_action(state, &action);
    let automatic = settle_automatic_display(state);
    desktop_actions([
        action,
        if manual {
            DesktopAction::SavePersistentState { request: None }
        } else {
            DesktopAction::None
        },
        automatic,
    ])
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum AutomaticFeatureStatus {
    Off,
    NoTarget,
    TargetUnavailable,
    Paused,
    RotationLocked,
    ManualOverride,
    NoNativeBacklight,
    Connecting,
    ServiceUnavailable,
    SensorMissing,
    ClaimPending,
    ClaimRefused,
    WaitingForReading,
    Applying,
    Active,
    Failed,
}

/// Typed GUI handoff, with no painter, labels or interaction layout here.
pub(super) struct AutomaticDisplayView {
    pub preferences: AutomaticDisplayPreferences,
    pub candidates: Vec<PhysicalOutputTarget>,
    pub rotation: AutomaticFeatureStatus,
    pub ambient: AutomaticFeatureStatus,
    pub orientation: Option<DisplayOrientation>,
    pub light: Option<AmbientLightSample>,
}

pub(super) fn automatic_display_view(state: &DesktopState) -> AutomaticDisplayView {
    let preferences = persistent_state(state).automatic_display.clone();
    let generation = generation_state(state);
    let policy = &generation.automatic_display;
    let sensor = &state.power.sensors;
    let candidates: Vec<_> = state
        .displays
        .iter()
        .chain(&state.disabled_displays)
        .filter_map(DesktopDisplay::physical_target)
        .filter(|target| validate_sensor_target(target).is_ok())
        .collect();
    let target = preferences.target.as_ref().and_then(|selected| {
        state
            .displays
            .iter()
            .filter_map(DesktopDisplay::physical_target)
            .find(|target| selected.matches(target))
    });
    let paused = !state.power.session_active
        || state.power.preparing
        || state.power.display_power != seeddesk_core::desktop_protocol::DisplayPower::On
        || generation.locked()
        || generation.shutdown.is_some()
        || matches!(
            state.display_change,
            seeddesk_core::desktop_protocol::DisplayChange::Pending { .. }
                | seeddesk_core::desktop_protocol::DisplayChange::Saving { .. }
        );
    let status = |rotation: bool| {
        use AutomaticFeatureStatus::*;
        if !(if rotation {
            preferences.rotation_enabled
        } else {
            preferences.ambient_enabled
        }) {
            return Off;
        }
        if preferences.target.is_none() {
            return NoTarget;
        }
        if target.is_none() {
            return TargetUnavailable;
        }
        if rotation && preferences.rotation_locked {
            return RotationLocked;
        }
        if !rotation && preferences.manual_override {
            return ManualOverride;
        }
        if paused {
            return Paused;
        }
        if !rotation
            && !state
                .power
                .panel_backlights
                .iter()
                .any(|panel| panel.writable && Some(&panel.target) == target.as_ref())
        {
            return NoNativeBacklight;
        }
        match sensor.service {
            SensorServiceStatus::Idle | SensorServiceStatus::Connecting => return Connecting,
            SensorServiceStatus::Unavailable => return ServiceUnavailable,
            SensorServiceStatus::Connected => {}
        }
        if sensor.target != target {
            return Connecting;
        }
        let (has, claim, reading, pending, failed) = if rotation {
            (
                sensor.has_accelerometer,
                sensor.accelerometer,
                sensor.orientation.is_some(),
                policy.rotation_request.is_some(),
                policy.failure == Some(AutomaticDisplayFailure::Rotation),
            )
        } else {
            (
                sensor.has_ambient_light,
                sensor.ambient_light,
                sensor.light.is_some(),
                policy.brightness_request.is_some(),
                policy.failure == Some(AutomaticDisplayFailure::Brightness),
            )
        };
        if !has {
            return SensorMissing;
        }
        match claim {
            SensorClaim::Idle | SensorClaim::Pending => return ClaimPending,
            SensorClaim::Refused => return ClaimRefused,
            SensorClaim::Claimed => {}
        }
        if pending {
            Applying
        } else if failed {
            Failed
        } else if !reading {
            WaitingForReading
        } else {
            Active
        }
    };
    let rotation = status(true);
    let ambient = status(false);
    let current = sensor.service == SensorServiceStatus::Connected && sensor.target == target;
    AutomaticDisplayView {
        preferences,
        candidates,
        rotation,
        ambient,
        orientation: current.then_some(sensor.orientation).flatten(),
        light: current.then_some(sensor.light).flatten(),
    }
}

#[cfg(test)]
#[path = "automatic_display_tests.rs"]
mod tests;
