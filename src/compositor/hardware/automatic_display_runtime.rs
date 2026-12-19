//! Broker custody for optional sensors and exact native panel operations.
//! Smoothing, preferences, lock choices and orientation decisions live in the
//! replaceable desktop; only live resource admission happens here.
use super::*;
use super::{panel_brightness::PanelBrightness, sensor_service::SensorMonitor};
use crate::desktop_protocol::{
    validate_sensor_target, PanelBacklight, SensorState, SensorSubscriptions,
};

pub(super) struct AutomaticDisplayRuntime {
    sensors: SensorMonitor,
    panels: PanelBrightness,
    wanted: SensorSubscriptions,
}

impl AutomaticDisplayRuntime {
    pub fn new() -> Self {
        Self {
            sensors: SensorMonitor::start(),
            panels: PanelBrightness::start(),
            wanted: SensorSubscriptions::default(),
        }
    }
    #[cfg(test)]
    pub fn inert() -> Self {
        Self {
            sensors: SensorMonitor::inert(),
            panels: PanelBrightness::inert(),
            wanted: SensorSubscriptions::default(),
        }
    }
    pub fn deactivate(&self) {
        self.sensors.subscribe(SensorSubscriptions::default());
        self.panels.permit_automatic(None);
        self.panels.pause();
    }
    pub fn publications(&self) -> [Arc<seeddesk_wait::Wake>; 2] {
        [self.sensors.publications(), self.panels.publications()]
    }
    pub fn sensor_state(&self) -> SensorState {
        self.sensors.snapshot()
    }
    pub fn panel_state(&self) -> Vec<PanelBacklight> {
        self.panels.snapshot()
    }
    pub fn results(&self) -> Vec<crate::desktop_protocol::PowerResult> {
        self.panels.take_results()
    }
    pub fn submit_panel(&self, operation: &crate::desktop_protocol::PowerOperation) -> bool {
        self.panels.submit(operation)
    }
}

impl Runtime {
    pub(super) fn refresh_automatic_display_resources(&mut self, awake: bool) {
        let displays = self.display_inventory();
        let usable = awake
            && self.desktop_restored
            && self.wayland.desktop_error.is_none()
            && self.session.is_active()
            && !self.input_suspended
            && self.display_trial.is_none()
            && self.display_save.is_none()
            && self.wayland.desktop_appearance.scene_plane
                != crate::desktop_protocol::ScenePlane::Exclusive;
        let automatic = &self.power.automatic;
        // Native manual controls remain usable under the lock curtain. Only
        // automatic subscriptions are forbidden during exclusive policy.
        automatic.panels.configure(awake, &displays);
        let mut subscription = automatic.wanted.clone();
        if !usable
            || !subscription.target.as_ref().is_some_and(|target| {
                validate_sensor_target(target).is_ok()
                    && displays
                        .iter()
                        .any(|display| target.matches_display(display))
            })
        {
            subscription = SensorSubscriptions::default();
        }
        if subscription.ambient_light
            && !automatic
                .panels
                .snapshot()
                .iter()
                .any(|panel| panel.writable && Some(&panel.target) == subscription.target.as_ref())
        {
            subscription.ambient_light = false;
        }
        if !subscription.accelerometer && !subscription.ambient_light {
            subscription.target = None;
        }
        automatic.panels.permit_automatic(
            subscription
                .target
                .clone()
                .filter(|_| subscription.ambient_light),
        );
        automatic.sensors.subscribe(subscription);
    }

    pub(super) fn subscribe_display_sensors(&mut self, subscription: SensorSubscriptions) {
        if crate::desktop_protocol::validate_sensor_subscriptions(&subscription).is_err() {
            return;
        }
        self.power.automatic.wanted = subscription;
        // A standing-subscription command is a choice/retry or a resource
        // transition, never a sample. Retry native discovery at that boundary.
        self.power.automatic.panels.refresh();
        let awake = self.session.is_active()
            && !self.input_suspended
            && !self.wayland.desktop_power.preparing
            && self.wayland.desktop_power.display_power
                == crate::desktop_protocol::DisplayPower::On;
        self.refresh_automatic_display_resources(awake);
    }

    pub(super) fn orient_display(
        &mut self,
        request: u64,
        target: &crate::desktop_protocol::PhysicalOutputTarget,
        orientation: crate::desktop_protocol::DisplayOrientation,
    ) {
        if request == 0 || validate_sensor_target(target).is_err() {
            return;
        }
        if !self.power.direct_results.reserve(request) {
            return;
        }
        let outcome = self.apply_automatic_orientation(target, orientation);
        self.power
            .direct_results
            .complete(crate::desktop_protocol::PowerResult { request, outcome });
    }
}
