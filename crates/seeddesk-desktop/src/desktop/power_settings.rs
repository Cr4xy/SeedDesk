use super::*;
use seeddesk_core::desktop_protocol::{
    AmbientLightUnit, BrightnessControl, BrightnessKind, PhysicalOutputTarget, PowerProfile,
    SleepMode,
};
use seeddesk_ui::appearance::skin;

type AutomaticPowerControls = (
    Option<(AutomaticDisplayPreferences, Vec<PhysicalOutputTarget>)>,
    u64,
);

thread_local! {
    // Keep exact operands out of the bounded diagnostic ID. A changed snapshot
    // gets a fresh revision, including when an earlier choice comes back.
    static AUTOMATIC_POWER_CONTROLS: std::cell::RefCell<AutomaticPowerControls> =
        const { std::cell::RefCell::new((None, 0)) };
}

fn automatic_power_control_revision(state: &DesktopState) -> Option<u64> {
    let view = automatic_display_view(state);
    let facts = (view.preferences, view.candidates);
    AUTOMATIC_POWER_CONTROLS.with(|slot| {
        let mut slot = slot.borrow_mut();
        if slot.0.as_ref() != Some(&facts) {
            slot.1 = slot.1.checked_add(1)?;
            slot.0 = Some(facts);
        }
        Some(slot.1)
    })
}

fn next_automatic_display(view: &AutomaticDisplayView) -> Option<PhysicalOutputTarget> {
    let current = view.preferences.target.as_ref().and_then(|chosen| {
        view.candidates.iter().position(|candidate| {
            candidate.name == chosen.connector
                && candidate.monitor_fingerprint.as_ref() == Some(&chosen.monitor_fingerprint)
        })
    });
    let next = current.map_or(0, |index| (index + 1) % view.candidates.len().max(1));
    view.candidates.get(next).cloned()
}

fn automatic_status_value(status: AutomaticFeatureStatus, reading: Option<String>) -> String {
    let status = automatic_status_label(status);
    reading.map_or_else(
        || status.to_owned(),
        |reading| {
            ui_format(
                "{status}: {reading}",
                &[("status", status), ("reading", &reading)],
            )
        },
    )
}

/// How wide each of the two page buttons beside the panel's title is: its longest label in any
/// language, leaving the title the rest.
pub(super) const PAGE_TAB_WIDTH: i32 = 116;
/// Where a page button's label starts.
pub(super) const PAGE_TAB_INSET: i32 = 8;

pub(super) fn power_tab(layout: &SettingsLayout) -> Rect {
    Rect {
        x: layout.title.right() - PAGE_TAB_WIDTH,
        width: PAGE_TAB_WIDTH,
        ..layout.title
    }
}

pub(super) fn power_row(layout: &SettingsLayout, index: i32) -> Rect {
    let top = layout.title.bottom() + 8;
    let height = (layout.close.y - top - 8) / 12;
    Rect {
        x: layout.title.x,
        y: top + height * index,
        width: layout.title.width,
        height,
    }
}

#[derive(Clone, Copy)]
enum PowerSetting {
    Status,
    Page(PowerPage),
    Timeout(u8),
    Lid(u8),
    ManageLid,
    PanelBrightness,
    PanelDevice,
    ChargeDevice,
    ChargeLimit,
    Device(BrightnessKind),
    NativeBrightness,
    Refresh,
    Profile(PowerProfile),
    Sleep(SleepMode),
    Details,
    DetailPage(bool),
    /// Which display's sensors the automatic options follow. Nothing is
    /// chosen until the person chooses it.
    AutomaticTarget,
    AutomaticBrightness,
    ResumeAutomaticBrightness,
    AutomaticRotation,
    RotationLock,
    /// Leaves the panel for Settings' own Power & Battery page.
    OpenSettings,
}

struct PowerSettingRow {
    key: &'static str,
    label: String,
    value: String,
    setting: PowerSetting,
    enabled: bool,
}

fn row(
    key: &'static str,
    label: &str,
    value: impl Into<String>,
    setting: PowerSetting,
    enabled: bool,
) -> PowerSettingRow {
    PowerSettingRow {
        key,
        label: ui_text(label),
        value: value.into(),
        setting,
        enabled,
    }
}

fn lid_label(action: LidAction) -> &'static str {
    match action {
        LidAction::Suspend => "Suspend",
        LidAction::Lock => "Lock",
        LidAction::Nothing => "Keep running",
    }
}

/// Who answers a closing lid.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum LidOwner {
    /// The person leaves the lid to the computer's own policy.
    Host,
    ServiceUnavailable,
    /// Nothing reports a lid switch.
    NoLid,
    OtherDesktop,
    SeedDesk,
    Waiting,
}

pub(super) fn lid_owner(state: &DesktopState) -> LidOwner {
    if !persistent_state(state).power.manage_lid {
        LidOwner::Host
    } else if !state.power.connected {
        LidOwner::ServiceUnavailable
    } else if state.power.lid_closed.is_none() {
        LidOwner::NoLid
    } else if state.power.other_lid_owner {
        LidOwner::OtherDesktop
    } else if state.power.lid_owned {
        LidOwner::SeedDesk
    } else {
        LidOwner::Waiting
    }
}

fn lid_owner_label(owner: LidOwner) -> &'static str {
    match owner {
        LidOwner::Host => "Host policy",
        LidOwner::ServiceUnavailable => "Power service unavailable",
        LidOwner::NoLid => "Lid status unavailable",
        LidOwner::OtherDesktop => "Other desktop owns lid",
        LidOwner::SeedDesk => "SeedDesk while active",
        LidOwner::Waiting => "Host policy / waiting",
    }
}

fn cycle_lid(action: LidAction) -> LidAction {
    match action {
        LidAction::Suspend => LidAction::Lock,
        LidAction::Lock => LidAction::Nothing,
        LidAction::Nothing => LidAction::Suspend,
    }
}

fn page_key(page: PowerPage) -> &'static str {
    match page {
        PowerPage::Overview => "overview",
        PowerPage::Idle => "idle",
        PowerPage::Sleep => "sleep",
        PowerPage::Profiles => "profiles",
        PowerPage::Keyboard => "keyboard",
        PowerPage::Monitors => "monitors",
        PowerPage::Panel => "panel",
        PowerPage::Details => "details",
    }
}

pub(super) fn selected_power_device(
    state: &DesktopState,
    kind: BrightnessKind,
) -> Option<&BrightnessControl> {
    let policy = &generation_state(state).power;
    let id = match kind {
        BrightnessKind::Keyboard => &policy.keyboard_device,
        BrightnessKind::Monitor => &policy.monitor_device,
    };
    state
        .power
        .brightness_controls
        .iter()
        .find(|c| Some(&c.id) == id.as_ref() && c.kind == kind)
}

pub(super) fn open_power_page(state: &mut DesktopState, page: PowerPage) {
    let first = |kind| {
        state
            .power
            .brightness_controls
            .iter()
            .find(|c| c.kind == kind)
            .map(|c| c.id.clone())
    };
    let keyboard = first(BrightnessKind::Keyboard);
    let monitor = first(BrightnessKind::Monitor);
    update_generation_state(state, |g| {
        g.power.page = page;
        if g.power.keyboard_device.is_none() && page == PowerPage::Keyboard {
            g.power.keyboard_device = keyboard;
        }
        if g.power.monitor_device.is_none() && page == PowerPage::Monitors {
            g.power.monitor_device = monitor;
        }
        g.power.controls_epoch = g.power.controls_epoch.saturating_add(1);
        g.power.controls_wait_micros = 500_000;
        g.power.controls_clock_started = false;
    });
}

fn full_detail_lines(text: &str, width: i32) -> Vec<String> {
    // Preserve every character, including a long unbroken device name. The
    // ordinary fitted label intentionally abbreviates; this view never does.
    let mut lines = Vec::new();
    let mut line = String::new();
    for character in text.chars() {
        if character == '\n' {
            lines.push(std::mem::take(&mut line));
            continue;
        }
        let mut next = line.clone();
        next.push(character);
        if !line.is_empty() && text_width(detail_font(), &next) > width {
            lines.push(std::mem::take(&mut line));
        }
        line.push(character);
    }
    lines.push(line);
    lines
}

fn power_settings_rows(state: &DesktopState, layout: &SettingsLayout) -> Vec<PowerSettingRow> {
    use PowerSetting::*;
    let policy = &generation_state(state).power;
    let preferences = &persistent_state(state).power;
    let active = state.power.session_active && !state.power.preparing;
    match policy.page {
        PowerPage::Overview => vec![
            row("battery", "Battery", battery_label(state), Status, false),
            row("idle", "Idle and lid", "", Page(PowerPage::Idle), true),
            row(
                "sleep",
                "Sleep actions",
                "Locks first",
                Page(PowerPage::Sleep),
                true,
            ),
            row(
                "profiles",
                "Power profiles",
                "",
                Page(PowerPage::Profiles),
                true,
            ),
            row(
                "keyboard",
                "Keyboard lighting",
                "",
                Page(PowerPage::Keyboard),
                true,
            ),
            row(
                "monitors",
                "Monitor brightness",
                "",
                Page(PowerPage::Monitors),
                true,
            ),
            row(
                "panel",
                "Panel brightness",
                "",
                Page(PowerPage::Panel),
                true,
            ),
            row(
                "critical",
                "Critical battery: host",
                critical_action_label(state.power.critical_action),
                Status,
                false,
            ),
            row(
                "charge-device",
                "Choose battery",
                charge_battery_label(state),
                ChargeDevice,
                policy.charge.pending.is_none() && !charge_controls(state).is_empty(),
            ),
            row(
                "charge-limit",
                "Charge limit",
                charge_limit_label(state),
                ChargeLimit,
                can_change_charge_threshold(state),
            ),
            row(
                "charge-details",
                "Reported charge limits",
                charge_thresholds_label(selected_charge_control(state)),
                Details,
                policy.charge.selected.is_some(),
            ),
            row("open-settings", "Open in Settings…", "", OpenSettings, true),
        ],
        PowerPage::Idle => {
            vec![
                row(
                    "blank-battery",
                    "Blank on battery",
                    lock_after_label(preferences.blank_battery_seconds),
                    Timeout(0),
                    true,
                ),
                row(
                    "off-battery",
                    "Displays off on battery",
                    lock_after_label(preferences.off_battery_seconds),
                    Timeout(1),
                    true,
                ),
                row(
                    "blank-ac",
                    "Blank on AC power",
                    lock_after_label(preferences.blank_ac_seconds),
                    Timeout(2),
                    true,
                ),
                row(
                    "off-ac",
                    "Displays off on AC",
                    lock_after_label(preferences.off_ac_seconds),
                    Timeout(3),
                    true,
                ),
                row(
                    "suspend-battery",
                    "Suspend on battery",
                    lock_after_label(preferences.suspend_battery_seconds),
                    Timeout(4),
                    true,
                ),
                row(
                    "suspend-ac",
                    "Suspend on AC power",
                    lock_after_label(preferences.suspend_ac_seconds),
                    Timeout(5),
                    true,
                ),
                row(
                    "lid-battery",
                    "Lid on battery",
                    lid_label(preferences.lid_battery),
                    Lid(0),
                    true,
                ),
                row(
                    "lid-ac",
                    "Lid on AC power",
                    lid_label(preferences.lid_ac),
                    Lid(1),
                    true,
                ),
                row(
                    "lid-docked",
                    "Lid with external display",
                    lid_label(preferences.lid_docked),
                    Lid(2),
                    true,
                ),
                row(
                    "lid-owner",
                    "Lid handling",
                    lid_owner_label(lid_owner(state)),
                    ManageLid,
                    true,
                ),
            ]
        }
        PowerPage::Sleep => [
            ("suspend", "Suspend", SleepMode::Suspend),
            ("hibernate", "Hibernate", SleepMode::Hibernate),
            (
                "suspend-hibernate",
                "Suspend then hibernate",
                SleepMode::SuspendThenHibernate,
            ),
        ]
        .into_iter()
        .map(|(key, label, mode)| {
            let available = can_request_sleep(state, mode);
            let value = if sleep_inhibited(state) {
                "Application keeps awake"
            } else if available {
                "Available; locks first"
            } else {
                "Unavailable"
            };
            row(key, label, value, Sleep(mode), available)
        })
        .collect(),
        PowerPage::Profiles => {
            let profiles = state.power.power_profiles.as_ref();
            let mut rows = vec![];
            for (key, label, profile) in [
                ("saver", "Power saver", PowerProfile::PowerSaver),
                ("balanced", "Balanced", PowerProfile::Balanced),
                ("performance", "Performance", PowerProfile::Performance),
            ] {
                let available = profiles.is_some_and(|p| p.available.contains(&profile));
                let value = if profiles.is_some_and(|p| p.active == profile) {
                    "Active"
                } else if available {
                    "Available"
                } else {
                    "Unavailable"
                };
                rows.push(row(
                    key,
                    label,
                    value,
                    Profile(profile),
                    active && available,
                ));
            }
            rows.push(row(
                "performance-status",
                "Performance status",
                profiles
                    .and_then(|p| p.performance_degraded.as_deref())
                    .unwrap_or("No degradation reported"),
                Status,
                false,
            ));
            rows.push(row(
                "profile-details",
                "Profile details and holds",
                profiles.map_or_else(
                    || "Unavailable".to_owned(),
                    |p| format!("{} active holds", p.holds.len()),
                ),
                Details,
                profiles.is_some(),
            ));
            rows
        }
        PowerPage::Keyboard | PowerPage::Monitors => {
            let kind = if policy.page == PowerPage::Keyboard {
                BrightnessKind::Keyboard
            } else {
                BrightnessKind::Monitor
            };
            let light = selected_power_device(state, kind);
            let value = light.map_or_else(
                || "Selected device unavailable".to_owned(),
                |c| c.name.clone(),
            );
            let level = light.map_or_else(
                || "Unavailable".to_owned(),
                |c| {
                    let level = device_brightness_target(state, c);
                    if level == 0 {
                        format!("Off (0 / {})", c.maximum)
                    } else {
                        format!("{level} / {}", c.maximum)
                    }
                },
            );
            vec![
                row(
                    "device",
                    "Choose device",
                    value,
                    Device(kind),
                    active
                        && state
                            .power
                            .brightness_controls
                            .iter()
                            .any(|c| c.kind == kind),
                ),
                row(
                    "level",
                    "Brightness",
                    level,
                    NativeBrightness,
                    active && light.is_some_and(|c| c.writable),
                ),
                row(
                    "details",
                    "Device details",
                    "Full name and output",
                    Details,
                    light.is_some(),
                ),
                row(
                    "refresh",
                    "Refresh brightness",
                    if policy
                        .refresh_pending
                        .iter()
                        .any(|pending| pending.kind == kind)
                    {
                        "Refreshing"
                    } else {
                        ""
                    },
                    Refresh,
                    active,
                ),
                row(
                    "native",
                    if kind == BrightnessKind::Keyboard {
                        "Keyboard lighting keys"
                    } else {
                        "Monitor control"
                    },
                    if kind == BrightnessKind::Keyboard {
                        "Handled by firmware"
                    } else {
                        "DDC/CI when supported"
                    },
                    Status,
                    false,
                ),
            ]
        }
        PowerPage::Panel => {
            let light = selected_backlight(state);
            let mut rows = vec![
                row(
                    "brightness",
                    "Brightness",
                    light.map_or_else(|| "Unavailable".to_owned(), |b| format!("{}%", b.percent)),
                    PanelBrightness,
                    light.is_some() && active && state.power.connected,
                ),
                row(
                    "backlight",
                    "Backlight",
                    light.map_or_else(
                        || "Selected device unavailable".to_owned(),
                        |b| b.name.clone(),
                    ),
                    PanelDevice,
                    true,
                ),
                row(
                    "details",
                    "Device details",
                    "Full name",
                    Details,
                    light.is_some(),
                ),
            ];
            // The optional automatic behaviour of the built-in panel. Every
            // row stands whether or not it can be used now, so none appears
            // or moves by itself; what it says follows the policy's status.
            let automatic = automatic_display_view(state);
            let preferences = &automatic.preferences;
            let chosen = preferences.target.as_ref().and_then(|chosen| {
                automatic.candidates.iter().find(|candidate| {
                    candidate.name == chosen.connector
                        && candidate.monitor_fingerprint.as_ref()
                            == Some(&chosen.monitor_fingerprint)
                })
            });
            rows.extend([
                row(
                    "automatic-display",
                    "Sensors of",
                    match (&preferences.target, chosen) {
                        (_, Some(candidate)) => candidate.name.clone(),
                        (Some(chosen), None) => ui_format(
                            "{display} (not connected)",
                            &[("display", &chosen.connector)],
                        ),
                        (None, None) if automatic.candidates.is_empty() => {
                            ui_static("No built-in display").to_owned()
                        }
                        (None, None) => ui_static("Not chosen").to_owned(),
                    },
                    AutomaticTarget,
                    !automatic.candidates.is_empty(),
                ),
                row(
                    "automatic-brightness",
                    "Automatic brightness",
                    automatic_status_value(
                        automatic.ambient,
                        automatic.light.map(|sample| match sample.unit {
                            AmbientLightUnit::Lux => format!("{:.1} lx", sample.level),
                            AmbientLightUnit::Vendor => ui_format(
                                "{level} sensor units",
                                &[("level", &format!("{:.1}", sample.level))],
                            ),
                        }),
                    ),
                    AutomaticBrightness,
                    true,
                ),
                row(
                    "resume-automatic-brightness",
                    "Resume automatic brightness",
                    "",
                    ResumeAutomaticBrightness,
                    preferences.ambient_enabled && preferences.manual_override,
                ),
                row(
                    "automatic-rotation",
                    "Automatic rotation",
                    automatic_status_value(
                        automatic.rotation,
                        automatic
                            .orientation
                            .map(|orientation| ui_text(orientation_label(orientation))),
                    ),
                    AutomaticRotation,
                    true,
                ),
                row(
                    "rotation-lock",
                    "Rotation lock",
                    if preferences.rotation_locked {
                        ui_static("On")
                    } else {
                        ui_static("Off")
                    },
                    RotationLock,
                    preferences.rotation_enabled,
                ),
            ]);
            rows
        }
        PowerPage::Details => {
            let lines = full_detail_lines(&policy.details_text, layout.title.width - 4);
            let mut rows = Vec::new();
            for index in 0..10 {
                rows.push(row(
                    "text",
                    "",
                    lines
                        .get(policy.details_offset + index)
                        .cloned()
                        .unwrap_or_default(),
                    Status,
                    false,
                ));
            }
            rows.push(row(
                "previous",
                "Previous details",
                "",
                DetailPage(false),
                policy.details_offset > 0,
            ));
            rows.push(row(
                "next",
                "Next details",
                "",
                DetailPage(true),
                policy.details_offset + 10 < lines.len(),
            ));
            rows
        }
    }
}

fn automatic_status_label(status: AutomaticFeatureStatus) -> &'static str {
    match status {
        AutomaticFeatureStatus::Off => ui_static("Off"),
        AutomaticFeatureStatus::NoTarget => ui_static("On, choose its display"),
        AutomaticFeatureStatus::TargetUnavailable => ui_static("On, display not connected"),
        AutomaticFeatureStatus::Paused => ui_static("On, paused"),
        AutomaticFeatureStatus::RotationLocked => ui_static("On, locked"),
        AutomaticFeatureStatus::ManualOverride => ui_static("Paused by a manual change"),
        AutomaticFeatureStatus::NoNativeBacklight => ui_static("On, no adjustable backlight"),
        AutomaticFeatureStatus::Connecting => ui_static("On, connecting to sensors"),
        AutomaticFeatureStatus::ServiceUnavailable => ui_static("On, sensor service unavailable"),
        AutomaticFeatureStatus::SensorMissing => ui_static("On, no sensor"),
        AutomaticFeatureStatus::ClaimPending => ui_static("On, waiting for the sensor"),
        AutomaticFeatureStatus::ClaimRefused => ui_static("On, sensor refused"),
        AutomaticFeatureStatus::WaitingForReading => ui_static("On, waiting for a reading"),
        AutomaticFeatureStatus::Applying => ui_static("On, applying"),
        AutomaticFeatureStatus::Active => ui_static("On"),
        AutomaticFeatureStatus::Failed => ui_static("On, could not apply"),
    }
}

fn stepped(setting: PowerSetting) -> bool {
    matches!(
        setting,
        PowerSetting::Timeout(_)
            | PowerSetting::PanelBrightness
            | PowerSetting::NativeBrightness
            | PowerSetting::ChargeDevice
    )
}

fn power_footer(layout: &SettingsLayout, state: &DesktopState) -> (Rect, &'static str) {
    (
        layout.apply,
        if generation_state(state).power.page == PowerPage::Overview {
            "Displays"
        } else {
            "Back"
        },
    )
}

pub(super) fn push_power_settings(
    elements: &mut Vec<SolidSceneElement>,
    grid: OutputGrid,
    state: &DesktopState,
    layout: &SettingsLayout,
    with_text: bool,
) {
    let ready = power_controls_ready(state);
    for (index, setting) in power_settings_rows(state, layout).iter().enumerate() {
        let rectangle = power_row(layout, index as i32);
        let enabled = ready && setting.enabled;
        skin::menu_item(
            &mut ScenePainter::solids(elements, grid),
            &shell_theme(),
            area(rectangle),
            &row_hover_look(),
            skin::State::REST.hovered(enabled && rectangle.contains(state.pointer)),
        );
        if with_text {
            let color = if enabled || matches!(setting.setting, PowerSetting::Status) {
                text_rgba()
            } else {
                panel_disabled_rgba()
            };
            let label_width = rectangle.width / 2;
            let value_x = if setting.label.is_empty() {
                rectangle.x
            } else {
                rectangle.x + label_width
            };
            push_text(
                elements,
                grid,
                detail_font(),
                &fitted_text(detail_font(), &setting.label, label_width - 4),
                rectangle.x,
                rectangle.y + 4,
                color,
            );
            push_text(
                elements,
                grid,
                detail_font(),
                &fitted_text(
                    detail_font(),
                    &setting.value,
                    rectangle.right() - value_x - if stepped(setting.setting) { 62 } else { 4 },
                ),
                value_x,
                rectangle.y + 4,
                color,
            );
            if stepped(setting.setting) {
                push_text(
                    elements,
                    grid,
                    detail_font(),
                    "−     +",
                    rectangle.right() - 52,
                    rectangle.y + 4,
                    color,
                );
            }
        }
    }
    let (back, label) = power_footer(layout, state);
    for (rectangle, label) in [(layout.close, "Close"), (back, label)] {
        skin::button(
            &mut ScenePainter::solids(elements, grid).claiming(Claim::Ground),
            &shell_theme(),
            area(rectangle),
            &plain_button_look(),
            skin::State::REST,
        );
        if with_text {
            push_text(
                elements,
                grid,
                body_font(),
                ui_static(label),
                rectangle.x + 8,
                rectangle.y + 4,
                text_rgba(),
            );
        }
    }
}

fn details_text(state: &DesktopState) -> String {
    match generation_state(state).power.page {
        PowerPage::Overview => charge_details_text(state),
        PowerPage::Profiles => state.power.power_profiles.as_ref().map_or_else(
            || "Unavailable".into(),
            |p| {
                let mut text = format!(
                    "Active profile: {}\nPerformance: {}",
                    p.active.service_name(),
                    p.performance_degraded
                        .as_deref()
                        .unwrap_or("No degradation reported")
                );
                for hold in &p.holds {
                    text.push_str(&format!(
                        "\n{}: {}\n{}",
                        hold.profile.service_name(),
                        hold.application,
                        hold.reason
                    ));
                }
                if p.holds.is_empty() {
                    text.push_str("\nNo active holds");
                }
                text
            },
        ),
        PowerPage::Panel => {
            selected_backlight(state).map_or_else(|| "Unavailable".into(), |c| c.name.clone())
        }
        page => selected_power_device(
            state,
            if page == PowerPage::Keyboard {
                BrightnessKind::Keyboard
            } else {
                BrightnessKind::Monitor
            },
        )
        .map_or_else(
            || "Unavailable".into(),
            |c| {
                format!(
                    "{}\n{}\n{} native levels (0 is Off)\n{}",
                    c.name,
                    c.output.as_deref().unwrap_or("Keyboard lighting"),
                    c.maximum,
                    if c.writable {
                        "Brightness can be changed"
                    } else {
                        "Read only"
                    }
                )
            },
        ),
    }
}

/// Records the idle, lid and backlight choices and applies them at once: every idle interval
/// starts anew.
pub(super) fn change_power_preferences(
    state: &mut DesktopState,
    preferences: PowerPreferences,
) -> DesktopAction {
    update_persistent_state(state, |persistent| persistent.power = preferences);
    update_generation_state(state, |generation| {
        generation.power.initialized = false;
        generation.power.idle_sleep = IdleSleepPolicy::default();
        generation.power.notice = None;
    });
    settle_power(state)
}

pub(super) fn handle_power_settings(
    state: &mut DesktopState,
    layout: &SettingsLayout,
) -> DesktopAction {
    if layout.close.contains(state.pointer) {
        update_generation_state(state, |g| g.settings = None);
        return DesktopAction::None;
    }
    if layout.apply.contains(state.pointer) {
        let page = generation_state(state).power.page;
        if page == PowerPage::Overview {
            update_generation_state(state, |g| g.power.settings_page = false);
            return DesktopAction::None;
        }
        let next = if page == PowerPage::Details {
            generation_state(state).power.details_return
        } else {
            PowerPage::Overview
        };
        open_power_page(state, next);
        return refresh_power_page(state);
    }
    if !power_controls_ready(state) {
        return DesktopAction::None;
    }
    let Some((_, row)) = power_settings_rows(state, layout)
        .into_iter()
        .enumerate()
        .find(|(index, _)| power_row(layout, *index as i32).contains(state.pointer))
    else {
        return DesktopAction::None;
    };
    if !row.enabled {
        return DesktopAction::None;
    }
    if stepped(row.setting) && state.pointer.x < f64::from(layout.title.right() - 60) {
        return DesktopAction::None;
    }
    let forward = state.pointer.x >= f64::from(layout.title.right() - 30);
    match row.setting {
        PowerSetting::Page(page) => {
            open_power_page(state, page);
            return refresh_power_page(state);
        }
        PowerSetting::Sleep(mode) => return request_sleep(state, mode),
        PowerSetting::Profile(profile) => return request_power_profile(state, profile),
        PowerSetting::Refresh => return refresh_power_page(state),
        PowerSetting::PanelBrightness => return change_brightness(state, forward),
        PowerSetting::ChargeDevice => cycle_charge_battery(state, forward),
        PowerSetting::ChargeLimit => {
            if let Some(control) = selected_charge_control(state).cloned() {
                if let Some(enabled) = control.enabled {
                    return request_charge_threshold(state, &control.id, !enabled);
                }
            }
        }
        PowerSetting::NativeBrightness => {
            let kind = if generation_state(state).power.page == PowerPage::Keyboard {
                BrightnessKind::Keyboard
            } else {
                BrightnessKind::Monitor
            };
            if let Some(light) = selected_power_device(state, kind).cloned() {
                let current = device_brightness_target(state, &light);
                let level = if forward {
                    current.saturating_add(1).min(light.maximum)
                } else {
                    current.saturating_sub(1)
                };
                return request_device_brightness(state, &light.id, level);
            }
        }
        PowerSetting::Device(kind) => {
            let current = if kind == BrightnessKind::Keyboard {
                generation_state(state).power.keyboard_device.clone()
            } else {
                generation_state(state).power.monitor_device.clone()
            };
            let controls: Vec<_> = state
                .power
                .brightness_controls
                .iter()
                .filter(|c| c.kind == kind)
                .collect();
            let next = current
                .as_ref()
                .and_then(|id| controls.iter().position(|c| &c.id == id))
                .map_or(0, |i| (i + 1) % controls.len());
            let id = controls.get(next).map(|c| c.id.clone());
            update_generation_state(state, |g| {
                if kind == BrightnessKind::Keyboard {
                    g.power.keyboard_device = id;
                } else {
                    g.power.monitor_device = id;
                }
                g.power.controls_epoch = g.power.controls_epoch.saturating_add(1);
            });
        }
        PowerSetting::Details => {
            let text = details_text(state);
            update_generation_state(state, |g| {
                g.power.details_return = g.power.page;
                g.power.page = PowerPage::Details;
                g.power.details_text = text;
                g.power.details_offset = 0;
            });
        }
        PowerSetting::AutomaticTarget => {
            // The next display in the list the person is looking at, carried
            // as the exact physical target; the policy refuses a stale one.
            let view = automatic_display_view(state);
            if let Some(target) = next_automatic_display(&view) {
                return automatic_display_command(state, AutomaticDisplayCommand::Select(target));
            }
        }
        PowerSetting::AutomaticBrightness => {
            let enabled = automatic_display_view(state).preferences.ambient_enabled;
            return automatic_display_command(state, AutomaticDisplayCommand::Ambient(!enabled));
        }
        PowerSetting::ResumeAutomaticBrightness => {
            return automatic_display_command(state, AutomaticDisplayCommand::ResumeAmbient);
        }
        PowerSetting::AutomaticRotation => {
            let enabled = automatic_display_view(state).preferences.rotation_enabled;
            return automatic_display_command(state, AutomaticDisplayCommand::Rotation(!enabled));
        }
        PowerSetting::RotationLock => {
            let locked = automatic_display_view(state).preferences.rotation_locked;
            return automatic_display_command(
                state,
                AutomaticDisplayCommand::RotationLock(!locked),
            );
        }
        PowerSetting::OpenSettings => {
            return open_section_in_settings(state, activation::SECTION_POWER);
        }
        PowerSetting::DetailPage(forward) => update_generation_state(state, |g| {
            g.power.details_offset = if forward {
                g.power.details_offset.saturating_add(10)
            } else {
                g.power.details_offset.saturating_sub(10)
            }
        }),
        setting => {
            let mut preferences = persistent_state(state).power.clone();
            match setting {
                PowerSetting::Timeout(index) => {
                    let timeout = match index {
                        0 => &mut preferences.blank_battery_seconds,
                        1 => &mut preferences.off_battery_seconds,
                        2 => &mut preferences.blank_ac_seconds,
                        3 => &mut preferences.off_ac_seconds,
                        4 => &mut preferences.suspend_battery_seconds,
                        _ => &mut preferences.suspend_ac_seconds,
                    };
                    if let Some(next) = stepped_lock_after(*timeout, forward) {
                        *timeout = next;
                    }
                }
                PowerSetting::Lid(index) => {
                    let lid = match index {
                        0 => &mut preferences.lid_battery,
                        1 => &mut preferences.lid_ac,
                        _ => &mut preferences.lid_docked,
                    };
                    *lid = cycle_lid(*lid);
                }
                PowerSetting::ManageLid => preferences.manage_lid = !preferences.manage_lid,
                PowerSetting::PanelDevice => {
                    let next = preferences
                        .backlight
                        .as_ref()
                        .and_then(|id| state.power.backlights.iter().position(|b| &b.id == id))
                        .map_or(0, |i| i + 1);
                    preferences.backlight = state.power.backlights.get(next).map(|b| b.id.clone());
                }
                _ => {}
            }
            return change_power_preferences(state, preferences);
        }
    }
    DesktopAction::None
}

/// Rendering, keyboard inspection and pointer arming share these exact targets.
pub(super) fn power_settings_targets(
    state: &DesktopState,
    layout: &SettingsLayout,
) -> Vec<(Rect, String, &'static str, bool)> {
    let page = generation_state(state).power.settings_page;
    let mut targets = vec![
        (
            power_tab(layout),
            ui_text(if page { "Displays" } else { "Power" }),
            "button",
            true,
        ),
        (layout.close, ui_text("Close"), "button", true),
    ];
    if page {
        let (rectangle, label) = power_footer(layout, state);
        targets.push((rectangle, ui_text(label), "button", true));
        for (index, setting) in power_settings_rows(state, layout).into_iter().enumerate() {
            let row = power_row(layout, index as i32);
            let enabled = setting.enabled && power_controls_ready(state);
            if stepped(setting.setting) {
                for (offset, direction) in [(60, "less"), (30, "more")] {
                    targets.push((
                        Rect {
                            x: row.right() - offset,
                            width: 30,
                            ..row
                        },
                        format!("{} {direction}", setting.label),
                        "button",
                        enabled,
                    ));
                }
                targets.push((
                    row,
                    format!("{}: {}", setting.label, setting.value),
                    "status",
                    false,
                ));
            } else {
                targets.push((
                    row,
                    if matches!(setting.setting, PowerSetting::Status) {
                        let text = format!("{} {}", setting.label, setting.value)
                            .trim()
                            .to_owned();
                        if text.is_empty() {
                            "Details".to_owned()
                        } else {
                            text
                        }
                    } else if matches!(setting.setting, PowerSetting::ChargeLimit) {
                        format!("{}: {}", setting.label, setting.value)
                    } else {
                        setting.label
                    },
                    if matches!(setting.setting, PowerSetting::Status) {
                        "status"
                    } else {
                        "button"
                    },
                    enabled,
                ));
            }
        }
    } else {
        targets.extend(
            [
                (layout.apply, ui_static("Apply"), "button", true),
                (layout.preview, ui_static("Display preview"), "canvas", true),
                (
                    layout.primary,
                    ui_static("Primary display"),
                    "checkbox_row",
                    true,
                ),
                (
                    layout.display_bar,
                    ui_static("Menu bar"),
                    "checkbox_row",
                    true,
                ),
                (
                    layout.adaptive_sync,
                    ui_static("Variable refresh"),
                    "checkbox_row",
                    true,
                ),
                (
                    layout.selected,
                    ui_static("Selected display"),
                    "stepper",
                    true,
                ),
                (
                    layout.arrangement,
                    ui_static("Extend or mirror"),
                    "stepper",
                    true,
                ),
                (
                    layout.bar_edge,
                    ui_static("Menu bar position"),
                    "stepper",
                    true,
                ),
                (layout.resolution, ui_static("Resolution"), "stepper", true),
                (
                    layout.orientation,
                    ui_static("Orientation"),
                    "stepper",
                    true,
                ),
                (layout.refresh, ui_static("Refresh rate"), "stepper", true),
                (layout.scale, ui_static("Render scale"), "stepper", true),
                (layout.lock_after, ui_static("Lock after"), "stepper", true),
                (
                    layout.inhibit_status,
                    ui_static("Keep awake status"),
                    "status",
                    false,
                ),
                (
                    layout.title,
                    ui_static("Displays & Power title"),
                    "label",
                    false,
                ),
            ]
            .into_iter()
            .map(|(r, l, role, a)| (r, l.into(), role, a)),
        );
    }
    targets
}

/// This identity changes when asynchronous capabilities change, even if a
/// replacement control occupies the exact same pixels with the same label.
pub(super) fn power_settings_control_id(state: &DesktopState, node: &WidgetNode) -> Option<String> {
    let generation = generation_state(state);
    if node.role != "button"
        || !generation.power.settings_page
        || node.sources.first() != Some(&SETTINGS_DRAW.source())
    {
        return None;
    }
    let (_, output) = settings_output(state)?;
    let layout = settings_layout(output)?;
    let settings = generation.settings.as_ref()?;
    let key = if node.region == WidgetRegion::logical(power_tab(&layout)) {
        "tab"
    } else if node.region == WidgetRegion::logical(layout.close) {
        "close"
    } else if node.region == WidgetRegion::logical(layout.apply) {
        "back"
    } else {
        power_settings_rows(state, &layout)
            .into_iter()
            .enumerate()
            .find(|(index, _)| {
                let row = power_row(&layout, *index as i32);
                let spans = &node.region.spans;
                spans.len() == 1 && spans[0].rectangle.y == SceneRect::from_logical(row).y
            })?
            .1
            .key
    };
    let direction = if node.label.ends_with(" less") {
        ":less"
    } else if node.label.ends_with(" more") {
        ":more"
    } else {
        ""
    };
    let automatic = if matches!(
        key,
        "automatic-display"
            | "automatic-brightness"
            | "resume-automatic-brightness"
            | "automatic-rotation"
            | "rotation-lock"
    ) {
        format!(":{:x}", automatic_power_control_revision(state)?)
    } else {
        String::new()
    };
    Some(format!(
        "{}:power:{}:{key}{direction}:{}{automatic}",
        settings.identity.as_str(),
        page_key(generation.power.page),
        generation.power.controls_epoch
    ))
}

pub(super) fn automatic_power_settings_checked(
    state: &DesktopState,
    node: &WidgetNode,
) -> Option<bool> {
    let generation = generation_state(state);
    if node.role != "button"
        || !generation.power.settings_page
        || generation.power.page != PowerPage::Panel
        || node.sources.first() != Some(&SETTINGS_DRAW.source())
    {
        return None;
    }
    let layout = settings_layout(settings_output(state)?.1)?;
    let setting = power_settings_rows(state, &layout)
        .into_iter()
        .enumerate()
        .find(|(index, _)| node.region == WidgetRegion::logical(power_row(&layout, *index as i32)))?
        .1
        .setting;
    let preferences = &persistent_state(state).automatic_display;
    match setting {
        PowerSetting::AutomaticBrightness => Some(preferences.ambient_enabled),
        PowerSetting::AutomaticRotation => Some(preferences.rotation_enabled),
        PowerSetting::RotationLock => Some(preferences.rotation_locked),
        _ => None,
    }
}
