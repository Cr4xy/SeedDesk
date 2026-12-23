//! What **Power & Battery** shows for one report of the desktop. A part of the computer that is
//! not there has no rows; the battery and the brightness, which people look for, say so instead.

use super::wire::{
    BatteryStatus, Change, ChargeLimit, CriticalAction, IdleStep, IdleTimes, LidAction, LidOwner,
    LidPlace, Light, LightKind, Profile, SensorDisplay, SensorStatus, Snapshot, Supply,
};
use crate::localization::{message, plural, text as t};
use crate::pages::displays::connector_label;
use seeddesk_app_services::regional;
use seeddesk_control_ui::{DropdownOption, Row};
use std::collections::BTreeMap;

/// Brightness is offered in steps of this many percent, as the desktop's own panel takes them.
const PERCENT_STEP: u32 = 5;
/// A light with at most this many levels offers each of them.
const FEW_LEVELS: u32 = 10;

/// The most apps named as keeping the screen on.
const MOST_NAMED: usize = 8;

#[derive(Default)]
pub struct Rows {
    pub rows: Vec<Row>,
    /// What each control asks the desktop for, by the id a press on it carries, in order.
    pub changes: BTreeMap<String, Vec<Change>>,
}

impl Rows {
    pub fn of(snapshot: &Snapshot) -> Self {
        let mut rows = Self::default();
        rows.battery(snapshot);
        rows.lock(snapshot);
        rows.idle(snapshot);
        rows.lid(snapshot);
        rows.brightness(snapshot);
        rows
    }

    fn group(&mut self, id: &str, label: &'static str) {
        self.rows.push(Row::group_heading(id, t(label)));
    }

    fn heading(&mut self, id: &str, label: &'static str) {
        self.rows.push(Row::heading(id, t(label)));
    }

    fn text(&mut self, id: &str, words: impl Into<String>) {
        self.rows.push(Row::text(id, words));
    }

    fn check(&mut self, id: String, label: String, on: bool, enabled: bool, changes: Vec<Change>) {
        self.rows.push(Row::check(id.clone(), label, on, enabled));
        self.changes.insert(id, changes);
    }

    /// A dropdown whose answers each make one change. An answer's id names its value, so a press
    /// asks for what it showed whatever the page has read since.
    fn dropdown(
        &mut self,
        id: &str,
        label: impl Into<String>,
        answers: Vec<(String, String, Change)>,
        chosen: Option<usize>,
        enabled: bool,
    ) {
        let options = answers
            .into_iter()
            .map(|(value, label, change)| {
                let answer = format!("{id}:{value}");
                self.changes.insert(answer.clone(), vec![change]);
                DropdownOption::new(answer, label)
            })
            .collect();
        self.rows
            .push(Row::dropdown(id, label, options, chosen, enabled));
    }

    /// A dropdown of times. The time in use is offered too where the desktop's list lacks it.
    fn times(
        &mut self,
        id: &str,
        label: &'static str,
        offered: &[u64],
        kept: u64,
        words: fn(u64) -> String,
        change: impl Fn(u64) -> Change,
    ) {
        let mut times = offered.to_vec();
        times.push(kept);
        // Never is the longest wait.
        times.sort_by_key(|seconds| (*seconds == 0, *seconds));
        times.dedup();
        let chosen = times.iter().position(|seconds| *seconds == kept);
        let answers = times
            .into_iter()
            .map(|seconds| (seconds.to_string(), words(seconds), change(seconds)))
            .collect();
        self.dropdown(id, t(label), answers, chosen, true);
    }

    fn battery(&mut self, snapshot: &Snapshot) {
        let battery = &snapshot.battery;
        self.group("power-group", "Battery & power");
        self.heading("battery-heading", "Battery");
        self.text(
            "battery-status",
            battery_label(battery.status, battery.percent),
        );
        if battery.status != BatteryStatus::Absent {
            if let Some(action) = critical_label(battery.critical_action) {
                self.text("battery-critical", t(action));
            }
        }
        let limits: Vec<_> = snapshot
            .charge
            .batteries
            .iter()
            .filter(|limit| limit.supported)
            .collect();
        if !limits.is_empty() {
            self.heading("charge-heading", "Charge limit");
            for limit in &limits {
                let on = limit.enabled.unwrap_or(false);
                self.check(
                    format!("charge-limit:{}", limit.id),
                    charge_label(limit, limits.len() > 1),
                    on,
                    limit.enabled.is_some() && snapshot.charge.changing.is_none(),
                    vec![Change::ChargeLimit {
                        battery: limit.id.clone(),
                        on: !on,
                    }],
                );
            }
            self.text(
                "charge-about",
                t("A battery that is not kept full all the time lasts for more years."),
            );
        }
        if let Some(profiles) = &snapshot.profiles {
            self.heading("profile-heading", "Power profile");
            for (id, label, profile) in [
                ("profile-saver", "Power saver", Profile::PowerSaver),
                ("profile-balanced", "Balanced", Profile::Balanced),
                ("profile-performance", "Performance", Profile::Performance),
            ] {
                if profiles.available.contains(&profile) {
                    self.rows.push(
                        Row::choice(id, t(label), profiles.active == profile, true)
                            .in_group("power-profile"),
                    );
                    self.changes
                        .insert(id.into(), vec![Change::PowerProfile { profile }]);
                }
            }
            if profiles.performance_degraded.is_some() {
                self.text(
                    "profile-degraded",
                    t("The computer is holding its speed back at the moment, for example because it is hot."),
                );
            }
            for (index, hold) in profiles.holds.iter().enumerate() {
                let key = match hold.profile {
                    Profile::PowerSaver => "power-hold-saver",
                    Profile::Balanced => "power-hold-balanced",
                    Profile::Performance => "power-hold-performance",
                };
                self.text(
                    &format!("profile-hold-{index}"),
                    message(key, &[("app", &hold.application), ("reason", &hold.reason)]),
                );
            }
        }
    }

    fn lock(&mut self, snapshot: &Snapshot) {
        let lock = &snapshot.lock;
        self.group("lock-group", "Automatic screen lock");
        self.times(
            "lock-after",
            "Lock after",
            &lock.choices,
            lock.after_seconds,
            wait_label,
            |seconds| Change::LockAfter { seconds },
        );
        self.text(
            "lock-about",
            t("The time counts from your last key press, touch or pointer movement."),
        );
        self.heading("awake-heading", "Keep awake");
        let held = &lock.keep_awake;
        let words = if !held.active {
            t("No app is keeping the screen on.").to_owned()
        } else if held.sources.is_empty() {
            t("Something on this computer is keeping the screen on, so it does not lock by itself.")
                .to_owned()
        } else {
            let mut apps = held.sources[..held.sources.len().min(MOST_NAMED)].join(", ");
            if held.sources.len() > MOST_NAMED {
                apps.push('…');
            }
            message("power-kept-awake", &[("apps", &apps)])
        };
        self.text("awake-status", words);
    }

    fn idle(&mut self, snapshot: &Snapshot) {
        let idle = &snapshot.idle;
        let has_battery = snapshot.battery.status != BatteryStatus::Absent;
        self.group("idle-group", "Idle & sleep");
        if has_battery {
            self.heading("idle-battery-heading", "On battery");
            self.idle_times("battery", Supply::Battery, &idle.choices, idle.battery);
            self.heading("idle-ac-heading", "Plugged in");
        }
        self.idle_times("ac", Supply::Ac, &idle.choices, idle.ac);
        self.text(
            "idle-about",
            t("SeedDesk locks the screen before it goes dark or the computer sleeps."),
        );
        if !idle.can_suspend {
            self.text(
                "idle-no-sleep",
                t("This computer cannot sleep at the moment, so it stays on whatever is chosen for Sleep."),
            );
        }
    }

    fn idle_times(&mut self, id: &str, supply: Supply, offered: &[u64], kept: IdleTimes) {
        for (name, label, step, seconds) in [
            ("blank", "Blank the screen", IdleStep::Blank, kept.blank),
            ("off", "Turn the screen off", IdleStep::Off, kept.off),
            ("suspend", "Sleep", IdleStep::Suspend, kept.suspend),
        ] {
            self.times(
                &format!("idle-{id}-{name}"),
                label,
                offered,
                seconds,
                after_label,
                |seconds| Change::Idle {
                    supply,
                    step,
                    seconds,
                },
            );
        }
    }

    fn lid(&mut self, snapshot: &Snapshot) {
        let lid = &snapshot.lid;
        if !lid.present {
            return;
        }
        self.group("lid-group", "When the lid closes");
        self.check(
            "lid-manage".into(),
            t("Let SeedDesk answer when the lid closes").into(),
            lid.manage,
            true,
            vec![Change::ManageLid { on: !lid.manage }],
        );
        let has_battery = snapshot.battery.status != BatteryStatus::Absent;
        for (id, label, place, kept) in [
            ("lid-battery", "On battery", LidPlace::Battery, lid.battery),
            ("lid-ac", "Plugged in", LidPlace::Ac, lid.ac),
            (
                "lid-docked",
                "With another screen or a dock",
                LidPlace::Docked,
                lid.docked,
            ),
        ] {
            if place == LidPlace::Battery && !has_battery {
                continue;
            }
            let answers = lid
                .choices
                .iter()
                .map(|action| {
                    let (value, label) = lid_label(*action);
                    let change = Change::Lid {
                        place,
                        action: *action,
                    };
                    (value.to_owned(), t(label).to_owned(), change)
                })
                .collect();
            let chosen = lid.choices.iter().position(|action| *action == kept);
            self.dropdown(id, t(label), answers, chosen, lid.manage);
        }
        if let Some(words) = match lid.owner {
            LidOwner::Host => {
                Some("The computer's own settings decide what closing the lid does.")
            }
            LidOwner::OtherDesktop => {
                Some("Another desktop on this computer answers the lid at the moment. Your choices apply once it stops.")
            }
            LidOwner::ServiceUnavailable | LidOwner::Waiting => {
                Some("SeedDesk is not in charge of the lid at the moment, so these choices may not apply.")
            }
            LidOwner::NoLid | LidOwner::SeedDesk => None,
        } {
            self.text("lid-owner", t(words));
        }
    }

    fn brightness(&mut self, snapshot: &Snapshot) {
        self.group("brightness-group", "Brightness & rotation");
        let before = self.rows.len();
        self.panel(snapshot);
        self.lights(snapshot, LightKind::Monitor, "monitor", "External monitors");
        self.lights(
            snapshot,
            LightKind::Keyboard,
            "keyboard",
            "Keyboard backlight",
        );
        if self.rows.len() == before {
            self.text(
                "brightness-none",
                t("SeedDesk found no screen or keyboard light here whose brightness it can change."),
            );
        }
    }

    fn panel(&mut self, snapshot: &Snapshot) {
        let panels = &snapshot.backlights;
        let sensors = &snapshot.sensors;
        let has_sensors = !sensors.displays.is_empty() || sensors.chosen.is_some();
        if panels.devices.is_empty() && panels.chosen.is_none() && !has_sensors {
            return;
        }
        self.heading("panel-heading", "Built-in screen");
        let selected = panels
            .devices
            .iter()
            .find(|panel| Some(&panel.id) == panels.selected.as_ref());
        if let Some(panel) = selected {
            self.percents(
                "panel-brightness",
                t("Brightness"),
                u32::from(panel.percent),
                1,
                panels.writable,
                |percent| Change::PanelBrightness {
                    device: panel.id.clone(),
                    percent: u8::try_from(percent).unwrap_or(100),
                },
            );
        }
        let chosen_is_gone = panels.chosen.is_some() && selected.is_none();
        if panels.devices.len() > 1 || chosen_is_gone {
            let mut answers = vec![(
                "automatic".to_owned(),
                t("Chosen by SeedDesk").to_owned(),
                Change::Backlight { device: None },
            )];
            answers.extend(panels.devices.iter().map(|panel| {
                let device = Some(panel.id.clone());
                (
                    format!("device:{}", panel.id),
                    panel.name.clone(),
                    Change::Backlight { device },
                )
            }));
            let chosen = match &panels.chosen {
                None => Some(0),
                Some(id) => panels
                    .devices
                    .iter()
                    .position(|panel| panel.id == *id)
                    .map(|index| index + 1),
            };
            self.dropdown("panel-device", t("Screen light"), answers, chosen, true);
            self.placeholder("The chosen light is not connected");
        }
        if has_sensors {
            self.sensors(snapshot);
        }
    }

    fn placeholder(&mut self, words: &'static str) {
        if let Some(row) = self.rows.pop() {
            self.rows.push(row.with_placeholder(t(words)));
        }
    }

    /// Automatic brightness and rotation follow the sensors of one display, which the person
    /// chooses. Where there is only one to choose, switching either on chooses it.
    fn sensors(&mut self, snapshot: &Snapshot) {
        let sensors = &snapshot.sensors;
        let connected = sensors
            .chosen
            .as_ref()
            .and_then(|chosen| sensors.displays.iter().position(|one| one == chosen));
        let only: Option<&SensorDisplay> = match sensors.displays.as_slice() {
            [only] if connected.is_none() => Some(only),
            _ => None,
        };
        if sensors.displays.len() > 1 {
            let answers = sensors
                .displays
                .iter()
                .map(|display| {
                    (
                        format!("{}:{}", display.connector, display.monitor_fingerprint),
                        connector_label(&display.connector).to_owned(),
                        Change::SensorDisplay {
                            display: display.clone(),
                        },
                    )
                })
                .collect();
            self.dropdown(
                "sensor-display",
                t("Follow the sensors of"),
                answers,
                connected,
                true,
            );
            self.placeholder("Not chosen");
        }
        let switched = |on: bool, change: Change| {
            only.filter(|_| on)
                .map(|display| Change::SensorDisplay {
                    display: display.clone(),
                })
                .into_iter()
                .chain([change])
                .collect::<Vec<_>>()
        };
        let usable = !sensors.displays.is_empty();
        let on = !sensors.brightness;
        self.check(
            "automatic-brightness".into(),
            t("Automatic brightness").into(),
            sensors.brightness,
            usable || sensors.brightness,
            switched(on, Change::AutomaticBrightness { on }),
        );
        if sensors.brightness {
            if let Some(words) = sensor_label(sensors.brightness_status, false) {
                self.text("automatic-brightness-status", t(words));
            }
            self.rows.push(Row::button(
                "automatic-brightness-resume",
                t("Adjust the brightness automatically again"),
                sensors.brightness_paused,
            ));
            self.changes.insert(
                "automatic-brightness-resume".into(),
                vec![Change::ResumeAutomaticBrightness],
            );
        }
        let on = !sensors.rotation;
        self.check(
            "automatic-rotation".into(),
            t("Turn the picture with the screen").into(),
            sensors.rotation,
            usable || sensors.rotation,
            switched(on, Change::AutomaticRotation { on }),
        );
        if sensors.rotation {
            if let Some(words) = sensor_label(sensors.rotation_status, true) {
                self.text("automatic-rotation-status", t(words));
            }
        }
        let on = !sensors.rotation_locked;
        self.check(
            "rotation-lock".into(),
            t("Rotation lock").into(),
            sensors.rotation_locked,
            sensors.rotation,
            vec![Change::RotationLock { on }],
        );
        if let Some(row) = self.rows.last_mut() {
            row.indent = 1;
        }
    }

    fn lights(&mut self, snapshot: &Snapshot, kind: LightKind, id: &str, heading: &'static str) {
        let lights: Vec<_> = snapshot
            .lights
            .iter()
            .filter(|light| light.kind == kind)
            .collect();
        if lights.is_empty() {
            return;
        }
        self.heading(&format!("{id}-heading"), heading);
        for light in &lights {
            let label = if kind == LightKind::Keyboard && lights.len() == 1 {
                t("Brightness").to_owned()
            } else {
                light.name.clone()
            };
            self.light(&format!("{id}-brightness:{}", light.id), label, light);
        }
    }

    /// Few levels are offered one by one, so that a keyboard light of two steps reads as that.
    fn light(&mut self, id: &str, label: String, light: &Light) {
        let change = |level| Change::DeviceBrightness {
            device: light.id.clone(),
            level,
        };
        if light.maximum > FEW_LEVELS {
            let whole = u64::from(light.maximum);
            let percent = u64::from(light.level) * 100;
            let percent = u32::try_from((percent + whole / 2) / whole).unwrap_or(100);
            self.percents(id, label, percent, 0, light.writable, |percent| {
                change(u32::try_from((u64::from(percent) * whole + 50) / 100).unwrap_or(u32::MAX))
            });
            return;
        }
        let answers = (0..=light.maximum)
            .map(|level| {
                let words = if level == 0 {
                    t("Off").to_owned()
                } else {
                    message(
                        "power-light-level",
                        &[
                            ("level", &regional::integer(level)),
                            ("maximum", &regional::integer(light.maximum)),
                        ],
                    )
                };
                (level.to_string(), words, change(level))
            })
            .collect();
        self.dropdown(
            id,
            label,
            answers,
            usize::try_from(light.level).ok(),
            light.writable,
        );
    }

    /// Steps of [`PERCENT_STEP`] from `lowest` up, and the level in use where it lies between.
    fn percents(
        &mut self,
        id: &str,
        label: impl Into<String>,
        kept: u32,
        lowest: u32,
        enabled: bool,
        change: impl Fn(u32) -> Change,
    ) {
        let mut percents: Vec<u32> = (0..=100 / PERCENT_STEP)
            .map(|step| (step * PERCENT_STEP).max(lowest))
            .chain([kept])
            .collect();
        percents.sort_unstable();
        percents.dedup();
        let chosen = percents.iter().position(|percent| *percent == kept);
        let answers = percents
            .into_iter()
            .map(|percent| (percent.to_string(), percent_label(percent), change(percent)))
            .collect();
        self.dropdown(id, label, answers, chosen, enabled);
    }
}

fn percent_label(percent: u32) -> String {
    message("power-percent", &[("percent", &regional::integer(percent))])
}

/// "After 5 minutes", under what happens then.
fn after_label(seconds: u64) -> String {
    time_label(seconds, "power-after-minutes", "power-after-seconds")
}

/// "5 minutes", under words that end in "after" already.
fn wait_label(seconds: u64) -> String {
    time_label(seconds, "power-minutes", "power-seconds")
}

fn time_label(seconds: u64, in_minutes: &str, in_seconds: &str) -> String {
    if seconds == 0 {
        return t("Never").to_owned();
    }
    let (key, count) = if seconds.is_multiple_of(60) {
        (in_minutes, seconds / 60)
    } else {
        (in_seconds, seconds)
    };
    plural(key, count, &[("count", &regional::integer(count))])
}

fn battery_label(status: BatteryStatus, percent: Option<u8>) -> String {
    let words = match status {
        BatteryStatus::Absent => return t("No battery detected.").to_owned(),
        BatteryStatus::Unknown => "The battery's state is not known at the moment.",
        BatteryStatus::Charging => "Charging",
        BatteryStatus::Discharging => "On battery",
        BatteryStatus::Full => "Fully charged",
        BatteryStatus::Holding => "Plugged in, not charging",
    };
    let Some(percent) = percent else {
        return t(words).to_owned();
    };
    message(
        "power-battery-status",
        &[
            ("percent", &percent_label(u32::from(percent))),
            ("state", t(words)),
        ],
    )
}

fn critical_label(action: CriticalAction) -> Option<&'static str> {
    Some(match action {
        CriticalAction::Unknown => return None,
        CriticalAction::PowerOff => "When the battery is nearly empty, the computer shuts down.",
        CriticalAction::Suspend => {
            "When the battery is nearly empty, the computer sleeps. The battery still drains then, so save your work first."
        }
        CriticalAction::Hibernate | CriticalAction::HybridSleep => {
            "When the battery is nearly empty, the computer hibernates."
        }
        CriticalAction::Ignore => {
            "When the battery is nearly empty, nothing happens by itself. Save your work and plug the computer in."
        }
    })
}

fn charge_label(limit: &ChargeLimit, named: bool) -> String {
    let end = limit.end.map(|end| percent_label(u32::from(end)));
    match (end, named) {
        (Some(end), true) => message(
            "power-charge-limit-named",
            &[("battery", &limit.name), ("percent", &end)],
        ),
        (Some(end), false) => message("power-charge-limit", &[("percent", &end)]),
        (None, true) => message("power-charge-firmware-named", &[("battery", &limit.name)]),
        (None, false) => t("Stop charging before the battery is full").to_owned(),
    }
}

fn lid_label(action: LidAction) -> (&'static str, &'static str) {
    match action {
        LidAction::Suspend => ("suspend", "Sleep"),
        LidAction::Lock => ("lock", "Lock the screen"),
        LidAction::Nothing => ("nothing", "Keep running"),
    }
}

/// Why something switched on does nothing yet, or nothing to say.
fn sensor_label(status: SensorStatus, rotation: bool) -> Option<&'static str> {
    Some(match status {
        SensorStatus::Off
        | SensorStatus::Active
        | SensorStatus::Applying
        | SensorStatus::RotationLocked => return None,
        SensorStatus::NoTarget => "Choose whose sensors to follow.",
        SensorStatus::TargetUnavailable => "The chosen screen is not connected.",
        SensorStatus::Paused => "Paused while the screen is locked, dark or being set up.",
        SensorStatus::ManualOverride => "Paused, because you set the brightness yourself.",
        SensorStatus::NoNativeBacklight => {
            "SeedDesk cannot change the brightness of the chosen screen."
        }
        SensorStatus::SensorMissing if rotation => {
            "This computer has no sensor that tells how the screen is held."
        }
        SensorStatus::SensorMissing => "This computer has no light sensor.",
        SensorStatus::ServiceUnavailable => {
            "The service that reads the computer's sensors is not running."
        }
        SensorStatus::ClaimRefused => "SeedDesk was not allowed to read the sensor.",
        SensorStatus::Connecting | SensorStatus::ClaimPending | SensorStatus::WaitingForReading => {
            "Waiting for the sensor."
        }
        SensorStatus::Failed => "The last change did not work.",
    })
}
