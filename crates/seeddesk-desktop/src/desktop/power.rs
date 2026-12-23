use super::*;
use seeddesk_core::desktop_protocol::{
    Backlight, BacklightKind, BrightnessControl, BrightnessKind, CriticalPowerAction, DisplayPower,
    PowerOperation, PowerOutcome, PowerProfile, PowerResult, SleepMode,
};
use seeddesk_ui::appearance::skin;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub(super) struct PowerPreferences {
    pub blank_ac_seconds: u64,
    pub blank_battery_seconds: u64,
    pub off_ac_seconds: u64,
    pub off_battery_seconds: u64,
    pub suspend_ac_seconds: u64,
    pub suspend_battery_seconds: u64,
    pub manage_lid: bool,
    pub lid_ac: LidAction,
    pub lid_battery: LidAction,
    pub lid_docked: LidAction,
    pub backlight: Option<String>,
    #[serde(flatten)]
    pub carried: BTreeMap<String, serde_json::Value>,
}

impl Default for PowerPreferences {
    fn default() -> Self {
        Self {
            blank_ac_seconds: 600,
            blank_battery_seconds: 300,
            off_ac_seconds: 900,
            off_battery_seconds: 600,
            suspend_ac_seconds: 0,
            suspend_battery_seconds: 0,
            manage_lid: true,
            lid_ac: LidAction::Suspend,
            lid_battery: LidAction::Suspend,
            lid_docked: LidAction::Nothing,
            backlight: None,
            carried: BTreeMap::new(),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum LidAction {
    #[default]
    Suspend,
    Lock,
    Nothing,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub(super) struct PowerPolicy {
    pub settings_page: bool,
    pub lock_cleanup: bool,
    pub brightness_target: Option<(String, u8)>,
    pub next_request: u64,
    pub pending: Option<u64>,
    pub pending_purpose: Option<PendingPowerPurpose>,
    pub profile_pending: Option<PowerRequest>,
    pub refresh_pending: Vec<PowerBrightnessRefresh>,
    pub refresh_context: Option<BrightnessKind>,
    pub device_pending: BTreeMap<String, PendingDeviceBrightness>,
    pub idle_sleep: IdleSleepPolicy,
    pub charge: ChargePolicy,
    pub page: PowerPage,
    pub keyboard_device: Option<String>,
    pub monitor_device: Option<String>,
    pub details_text: String,
    pub details_offset: usize,
    pub details_return: PowerPage,
    pub controls_epoch: u64,
    pub pending_elapsed: u64,
    pub pending_clock_started: bool,
    pub notice: Option<PowerNotice>,
    pub initialized: bool,
    pub activity_serial: u64,
    pub idle_origin: u64,
    pub inhibited: bool,
    pub lid_claim: Option<bool>,
    pub lid_context: Option<(bool, bool, bool)>,
    /// Set when a lid suspend was inhibited; triggers suspend once blockers clear while the lid
    /// stays shut, owned, and set to Suspend, clearing on lid open, context change, or sent
    /// suspend.
    pub lid_suspend_held: bool,
    pub blank_requested: DisplayPower,
    pub last_display_result: Option<u64>,
    pub battery_level: u8,
    pub controls_wait_micros: u64,
    pub controls_clock_started: bool,
    pub controls_visible: bool,
    pub controls_signature: Option<PowerControlsSignature>,
    /// A choice made in Settings is in use, and no receipt says yet whether it was saved.
    pub save_pending: bool,
    /// The choices in use could not be saved.
    pub save_failed: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub(super) struct PowerControlsSignature {
    available: bool,
    active: bool,
    sleep_modes: [bool; 3],
    profiles: Vec<PowerProfile>,
    charge_controls: Vec<(String, bool, Option<bool>)>,
    charge_selected: Option<String>,
    charge_pending: bool,
    controls: Vec<(String, BrightnessKind, u32, bool, Option<String>)>,
    inhibited: bool,
    lid_owned: bool,
    other_lid_owner: bool,
    devices: Vec<String>,
    selected: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(super) enum PendingPowerPurpose {
    Sleep(SleepMode),
    PanelBrightness,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub(super) struct PowerRequest {
    request: u64,
    elapsed: u64,
    clock_started: bool,
}

impl PowerRequest {
    fn new(request: u64) -> Self {
        Self {
            request,
            ..Self::default()
        }
    }
    fn advance(&mut self, elapsed: u64) {
        if self.clock_started {
            self.elapsed = self.elapsed.saturating_add(elapsed);
        }
        self.clock_started = true;
    }
    fn expired(&self) -> bool {
        self.elapsed >= 15 * MICROS_PER_SECOND
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub(super) struct PowerBrightnessRefresh {
    pub kind: BrightnessKind,
    request: PowerRequest,
    again: bool,
}

pub(super) fn is_keyboard_brightness_key(code: u32) -> bool {
    matches!(code, 228..=230)
}

pub(super) fn page_brightness_kind(page: PowerPage) -> Option<BrightnessKind> {
    match page {
        PowerPage::Keyboard => Some(BrightnessKind::Keyboard),
        PowerPage::Monitors => Some(BrightnessKind::Monitor),
        _ => None,
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub(super) struct PendingDeviceBrightness {
    request: PowerRequest,
    control: BrightnessControl,
    sent: u32,
    target: u32,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub(super) struct IdleSleepPolicy {
    initialized: bool,
    activity_serial: u64,
    origin: u64,
    blocked: bool,
    context: Option<IdleSleepContext>,
    attempted: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct IdleSleepContext {
    active: bool,
    connected: bool,
    preparing: bool,
    on_battery: Option<bool>,
    resume: u64,
    ac_seconds: u64,
    battery_seconds: u64,
}

fn idle_sleep_context(state: &DesktopState) -> IdleSleepContext {
    let preferences = &persistent_state(state).power;
    IdleSleepContext {
        active: state.power.session_active,
        connected: state.power.connected,
        preparing: state.power.preparing,
        on_battery: state.power.on_battery,
        resume: state.power.resume_serial,
        ac_seconds: preferences.suspend_ac_seconds,
        battery_seconds: preferences.suspend_battery_seconds,
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(super) enum PowerPage {
    #[default]
    Overview,
    Idle,
    Sleep,
    Profiles,
    Keyboard,
    Monitors,
    Panel,
    Details,
}

pub(super) fn can_request_sleep(state: &DesktopState, mode: SleepMode) -> bool {
    state.power.connected
        && state.power.can_sleep(mode)
        && state.power.sleep_delay
        && state.power.session_active
        && !state.power.preparing
        && !sleep_inhibited(state)
}

/// Reloading never carries an almost-expired automatic sleep into new policy.
/// In-flight writes are observed, but no unsent target is replayed by a restore.
pub(super) fn reset_restored_power(state: &mut DesktopState) {
    let idle_sleep = IdleSleepPolicy {
        initialized: true,
        activity_serial: state.activity.serial,
        origin: state.activity.idle_micros,
        blocked: idle_sleep_blocked(state),
        context: Some(idle_sleep_context(state)),
        attempted: false,
    };
    update_generation_state(state, |g| {
        g.power.idle_sleep = idle_sleep;
        for pending in g.power.device_pending.values_mut() {
            pending.target = pending.sent;
        }
        if let Some(pending) = &mut g.power.charge.pending {
            pending.clock_started = false;
        }
        g.power.controls_signature = None;
        g.power.controls_visible = false;
    });
}

pub(super) fn power_controls_ready(state: &DesktopState) -> bool {
    let generation = generation_state(state);
    generation.settings.is_some()
        && generation.power.settings_page
        && generation.power.controls_visible
        && generation.power.controls_wait_micros == 0
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum PowerNotice {
    Unavailable,
    Inhibited,
    Failed,
    Busy,
    DeviceChanged,
    BrightnessFailed,
    TimedOut,
    ProfileFailed,
    RefreshFailed,
}

pub(super) fn next_power_request(state: &mut DesktopState) -> u64 {
    let observed = state.power.last_result.map_or(0, |r| r.request);
    let mut request = 0;
    update_generation_state(state, |g| {
        g.power.next_request = g.power.next_request.max(observed).saturating_add(1).max(1);
        request = g.power.next_request;
        g.power.notice = None;
    });
    request
}

pub(super) fn sleep_inhibited(state: &DesktopState) -> bool {
    state.power.sleep_inhibited
        || state.application_session_control.capacity_exhausted
        || state
            .application_session_control
            .inhibitors
            .iter()
            .any(|i| i.flags & seeddesk_core::session_control::INHIBIT_SUSPEND != 0)
}

/// Whether the Start menu or the Power settings page, which both offer sleep, is open.
fn sleep_actions_shown(state: &DesktopState) -> bool {
    let generation = generation_state(state);
    !generation.locked()
        && (generation.menu_output.is_some()
            || (generation.settings.is_some() && generation.power.settings_page))
}

/// Adds to a finished answer the question which sleep modes the host offers, once each time the
/// desktop begins to show them. The broker asks on no timer of its own, because every question
/// makes the host's authorization service grow. It belongs to no input: whatever opened the menu
/// or the page has its own action.
pub(super) fn ask_for_shown_sleep_modes(response: &mut DesktopResponse) {
    let (DesktopResponse::Key { state, action, .. }
    | DesktopResponse::Updated { state, action, .. }) = response
    else {
        return;
    };
    thread_local! {
        static SHOWN: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    }
    let shown = sleep_actions_shown(state);
    if !shown || SHOWN.replace(shown) {
        SHOWN.set(shown);
        return;
    }
    *action = desktop_actions([
        std::mem::replace(action, DesktopAction::None),
        DesktopAction::Power {
            operation: PowerOperation::AskSleepModes,
        },
    ]);
}

pub(super) fn request_suspend(state: &mut DesktopState) -> DesktopAction {
    request_sleep(state, SleepMode::Suspend)
}

pub(super) fn request_sleep(state: &mut DesktopState, mode: SleepMode) -> DesktopAction {
    let policy = generation_state(state).power.clone();
    if (policy.pending.is_some()
        && policy.pending_purpose != Some(PendingPowerPurpose::PanelBrightness))
        || state.power.preparing
    {
        update_generation_state(state, |g| g.power.notice = Some(PowerNotice::Busy));
        return DesktopAction::None;
    }
    let unavailable = !state.power.connected
        || !state.power.can_sleep(mode)
        || !state.power.sleep_delay
        || !state.power.session_active;
    if unavailable || sleep_inhibited(state) {
        update_generation_state(state, |g| {
            g.power.notice = Some(if unavailable {
                PowerNotice::Unavailable
            } else {
                PowerNotice::Inhibited
            })
        });
        return DesktopAction::None;
    }
    let request = next_power_request(state);
    update_generation_state(state, |g| {
        g.power.pending = Some(request);
        g.power.pending_purpose = Some(PendingPowerPurpose::Sleep(mode));
        // A lid close must not be lost behind a short backlight write. Its
        // older reply cannot finish this newer suspend request.
        g.power.brightness_target = None;
        g.power.pending_elapsed = 0;
        g.power.pending_clock_started = false;
    });
    let lock = if generation_state(state).locked() {
        // Cancel any in-progress PAM unlock transaction before suspending.
        cancel_lock_attempt(state)
    } else {
        lock_desktop_for(state, LockReason::Sleep)
    };
    request_wake(state, MICROS_PER_SECOND);
    desktop_actions([
        lock,
        DesktopAction::Power {
            operation: if mode == SleepMode::Suspend {
                PowerOperation::Suspend { request }
            } else {
                PowerOperation::Sleep { request, mode }
            },
        },
    ])
}

/// Raises any broker-required lock curtain before events act on surviving windows.
/// On restore without existing lock state, takes over the lock with fingerprint disabled (only
/// password and security key) because prior plugged-in devices are unknown.
pub(super) fn restore_power_lock(state: &mut DesktopState, restoring: bool) {
    if state.power.lock_required {
        let origin = if restoring && generation_state(state).lock.is_none() {
            CurtainOrigin::TakenOver
        } else {
            CurtainOrigin::Raised
        };
        establish_lock_curtain_from(state, origin);
        update_generation_state(state, |g| g.power.lock_cleanup = true);
    }
}

pub(super) fn advance_power(state: &mut DesktopState, elapsed: u64) {
    let preparing = state.power.preparing;
    update_generation_state(state, |g| {
        advance_charge_request(&mut g.power.charge, elapsed, preparing);
        for pending in g.power.device_pending.values_mut() {
            if preparing {
                pending.request.clock_started = false;
            } else {
                pending.request.advance(elapsed);
            }
        }
        for pending in &mut g.power.refresh_pending {
            if preparing {
                pending.request.clock_started = false;
            } else {
                pending.request.advance(elapsed);
            }
        }
        if let Some(pending) = &mut g.power.profile_pending {
            if preparing {
                pending.clock_started = false;
            } else {
                pending.advance(elapsed);
            }
        }
        // Skip subtracting elapsed on the first wake so pre-existing timer time is not charged.
        if g.power.controls_clock_started {
            g.power.controls_wait_micros = g.power.controls_wait_micros.saturating_sub(elapsed);
        } else {
            g.power.controls_clock_started = true;
        }
        if g.power.pending.is_some() && !preparing {
            if g.power.pending_clock_started {
                g.power.pending_elapsed = g.power.pending_elapsed.saturating_add(elapsed);
            } else {
                g.power.pending_clock_started = true;
            }
        } else if preparing {
            g.power.pending_clock_started = false;
        }
    });
}

/// Scene settlement rebuilds the shared wake deadline after handling an
/// event. Reassert power timers there without performing hardware operations:
/// restore and rendering have no action slot in which to return them.
pub(super) fn power_has_active_timer(state: &DesktopState) -> bool {
    let generation = generation_state(state);
    let policy = &generation.power;
    (generation.settings.is_some() && policy.settings_page && policy.controls_wait_micros > 0)
        || policy.pending.is_some()
        || policy.profile_pending.is_some()
        || !policy.refresh_pending.is_empty()
        || !policy.device_pending.is_empty()
        || (!state.power.preparing
            && policy
                .charge
                .pending
                .as_ref()
                .is_some_and(|p| !p.unconfirmed()))
}

fn write_power_policy(state: &mut DesktopState, policy: PowerPolicy) {
    let current = generation_state(state);
    if !state.generation_state.is_null() && current.power == policy {
        return;
    }
    let only_idle_activity = !state.generation_state.is_null() && {
        let mut normalized = policy.clone();
        normalized.activity_serial = current.power.activity_serial;
        normalized.idle_origin = current.power.idle_origin;
        normalized == current.power
    };
    drop(current);
    if only_idle_activity {
        let mut generation = owned_generation_state(state);
        generation.power = policy;
        state
            .generation_state
            .write_keeping_policy_version(generation);
    } else {
        update_generation_state(state, |g| g.power = policy);
    }
}

fn write_idle_sleep_policy(state: &mut DesktopState, policy: IdleSleepPolicy) {
    let current = generation_state(state);
    if !state.generation_state.is_null() && current.power.idle_sleep == policy {
        return;
    }
    let only_idle_activity = !state.generation_state.is_null() && {
        let mut normalized = policy.clone();
        normalized.activity_serial = current.power.idle_sleep.activity_serial;
        normalized.origin = current.power.idle_sleep.origin;
        normalized == current.power.idle_sleep
    };
    drop(current);
    if only_idle_activity {
        let mut generation = owned_generation_state(state);
        generation.power.idle_sleep = policy;
        state
            .generation_state
            .write_keeping_policy_version(generation);
    } else {
        update_generation_state(state, |g| g.power.idle_sleep = policy);
    }
}

pub(super) fn schedule_power_wake(state: &mut DesktopState) {
    let generation = generation_state(state);
    let policy = &generation.power;
    if generation.settings.is_some() && policy.settings_page && policy.controls_wait_micros > 0 {
        request_wake(
            state,
            policy
                .controls_wait_micros
                .clamp(MIN_DESKTOP_WAKE_MICROS, MAX_DESKTOP_WAKE_MICROS),
        );
    }
    if policy.pending.is_some()
        || policy.profile_pending.is_some()
        || !policy.refresh_pending.is_empty()
        || !policy.device_pending.is_empty()
    {
        request_wake(state, MICROS_PER_SECOND);
    }
    if !state.power.preparing
        && policy
            .charge
            .pending
            .as_ref()
            .is_some_and(|p| !p.unconfirmed())
    {
        request_wake(state, MICROS_PER_SECOND);
    }
    schedule_idle_sleep_wake(state);
    if !state.power.session_active
        || state.power.preparing
        || (!generation.locked() && automatic_idle_inhibited(state))
        || policy.last_display_result.is_some()
    {
        return;
    }
    let preferences = persistent_state(state).power.clone();
    let intervals = if state.power.on_battery == Some(false) {
        [preferences.blank_ac_seconds, preferences.off_ac_seconds]
    } else {
        [
            preferences.blank_battery_seconds,
            preferences.off_battery_seconds,
        ]
    };
    let idle = state
        .activity
        .idle_micros
        .saturating_sub(policy.idle_origin);
    for (seconds, target) in intervals
        .into_iter()
        .zip([DisplayPower::Blank, DisplayPower::Off])
    {
        if seconds == 0
            || state.power.display_power == DisplayPower::Off
            || (target == DisplayPower::Blank && state.power.display_power == DisplayPower::Blank)
        {
            continue;
        }
        let remaining = seconds
            .saturating_mul(MICROS_PER_SECOND)
            .saturating_sub(idle);
        request_wake(
            state,
            remaining.clamp(MIN_DESKTOP_WAKE_MICROS, MAX_DESKTOP_WAKE_MICROS),
        );
    }
}

pub(super) fn settle_power(state: &mut DesktopState) -> DesktopAction {
    let preferences = persistent_state(state).power.clone();
    let mut policy = generation_state(state).power.clone();
    let mut actions = Vec::new();
    if policy.pending.is_some() && policy.pending_purpose.is_none() {
        // Infer pending_purpose from brightness_target when migrating older generation state.
        policy.pending_purpose = Some(if policy.brightness_target.is_some() {
            PendingPowerPurpose::PanelBrightness
        } else {
            PendingPowerPurpose::Sleep(SleepMode::Suspend)
        });
    }
    if policy.lock_cleanup {
        policy.lock_cleanup = false;
        actions.push(cancel_polkit_prompt(state));
        actions.push(stop_all_portal_work(state, portal::Refusal::Locked));
        state.focused_window = None;
    }
    let visible = policy.settings_page && generation_state(state).settings.is_some();
    if visible && !policy.controls_visible {
        policy.controls_wait_micros = 500_000;
        policy.controls_clock_started = false;
    }
    policy.controls_visible = visible;
    let refresh_context = visible.then(|| page_brightness_kind(policy.page)).flatten();
    if refresh_context != policy.refresh_context {
        policy.refresh_context = refresh_context;
        if let Some(kind) = refresh_context {
            actions.push(refresh_brightness_request(state, &mut policy, kind));
        }
    }
    let signature = PowerControlsSignature {
        available: can_request_sleep(state, SleepMode::Suspend),
        active: state.power.session_active && !state.power.preparing,
        sleep_modes: [
            SleepMode::Suspend,
            SleepMode::Hibernate,
            SleepMode::SuspendThenHibernate,
        ]
        .map(|mode| can_request_sleep(state, mode)),
        profiles: state
            .power
            .power_profiles
            .as_ref()
            .map(|p| p.available.clone())
            .unwrap_or_default(),
        controls: state
            .power
            .brightness_controls
            .iter()
            .map(|c| {
                (
                    c.id.clone(),
                    c.kind,
                    c.maximum,
                    c.writable,
                    c.output.clone(),
                )
            })
            .collect(),
        charge_controls: charge_controls(state)
            .iter()
            .map(|c| (c.id.clone(), c.supported, c.enabled))
            .collect(),
        charge_selected: policy.charge.selected.clone(),
        charge_pending: policy.charge.pending.is_some(),
        inhibited: sleep_inhibited(state),
        lid_owned: state.power.lid_owned,
        other_lid_owner: state.power.other_lid_owner,
        devices: state
            .power
            .backlights
            .iter()
            .map(|b| b.id.clone())
            .collect(),
        selected: preferences.backlight.clone(),
    };
    if policy.controls_signature.as_ref() != Some(&signature) {
        policy.controls_signature = Some(signature);
        policy.controls_epoch = policy.controls_epoch.saturating_add(1);
        policy.controls_wait_micros = 500_000;
        policy.controls_clock_started = false;
    }
    if policy.controls_wait_micros > 0
        && policy.settings_page
        && generation_state(state).settings.is_some()
    {
        request_wake(
            state,
            policy
                .controls_wait_micros
                .clamp(MIN_DESKTOP_WAKE_MICROS, MAX_DESKTOP_WAKE_MICROS),
        );
    }
    let can_apply_lid_policy = ![
        preferences.lid_ac,
        preferences.lid_battery,
        preferences.lid_docked,
    ]
    .contains(&LidAction::Suspend)
        || (state.power.suspend_available && state.power.sleep_delay);
    let claim_lid = preferences.manage_lid && can_apply_lid_policy;
    if state.power.connected && policy.lid_claim != Some(claim_lid) {
        policy.lid_claim = Some(claim_lid);
        actions.push(DesktopAction::Power {
            operation: PowerOperation::ClaimLid { enabled: claim_lid },
        });
    }
    if let Some(result) = state.power.last_result {
        complete_primary_power_result(&mut policy, result);
    }
    if policy.pending.is_some() {
        if policy.pending_elapsed >= 15 * MICROS_PER_SECOND {
            policy.pending = None;
            policy.pending_purpose = None;
            policy.brightness_target = None;
            policy.notice = Some(PowerNotice::TimedOut);
        } else {
            request_wake(state, MICROS_PER_SECOND);
        }
    }
    settle_control_requests(state, &mut policy, &mut actions, state.power.last_result);
    settle_charge_policy(state, &mut policy.charge);
    let warn_on_supply = state.power.on_battery == Some(true)
        || (state.power.on_battery.is_none() && state.power.battery_warning >= 3);
    let level = if warn_on_supply {
        match (state.power.battery_percent, state.power.battery_warning) {
            (Some(0..=5), _) | (_, 4..=5) => 2,
            (Some(6..=7), _) if policy.battery_level == 2 => 2,
            (Some(0..=20), _) | (_, 3) => 1,
            (Some(21..=24), _) if policy.battery_level != 0 => 1,
            _ => 0,
        }
    } else {
        0
    };
    if level > policy.battery_level {
        react_to(Happening::BatteryLow, None);
    }
    policy.battery_level = level;
    let inhibited = !generation_state(state).locked()
        && (automatic_idle_inhibited(state) || state.power.idle_inhibited);
    let activity = state.activity;
    if !policy.initialized || (policy.inhibited && !inhibited) {
        policy.initialized = true;
        policy.activity_serial = activity.serial;
        policy.idle_origin = activity.idle_micros;
    } else if policy.activity_serial != activity.serial {
        policy.activity_serial = activity.serial;
        policy.idle_origin = 0;
    }
    policy.inhibited = inhibited;
    let battery = state.power.on_battery != Some(false);
    let (blank, off) = if battery {
        (
            preferences.blank_battery_seconds,
            preferences.off_battery_seconds,
        )
    } else {
        (preferences.blank_ac_seconds, preferences.off_ac_seconds)
    };

    // Never keep an absent external output's remembered configuration in the
    // docking decision. The broker's current inventory is the only evidence.
    let external = state.displays.iter().any(|d| {
        !d.name.contains("-eDP-") && !d.name.contains("-LVDS-") && !d.name.contains("-DSI-")
    });
    let docked = state.power.docked == Some(true) || external;
    let lid_context = state
        .power
        .lid_closed
        .map(|closed| (closed, battery, docked));
    let lid_changed = policy.lid_context.is_some() && policy.lid_context != lid_context;
    policy.lid_context = lid_context;
    let lid_action = if docked {
        preferences.lid_docked
    } else if battery {
        preferences.lid_battery
    } else {
        preferences.lid_ac
    };
    // Closing the lid when unattended always locks the machine, even if suspend is inhibited,
    // unavailable, already under way, or another program owns the lid switch.
    let lid_just_closed = preferences.manage_lid
        && lid_changed
        && state.power.lid_closed == Some(true)
        && state.power.session_active;
    let suspend_on_lid =
        lid_just_closed && claim_lid && state.power.lid_owned && lid_action == LidAction::Suspend;
    // A lid suspend held off by a blocker follows once the last one ends, as
    // long as the lid has stayed shut in the same context.
    if lid_changed {
        policy.lid_suspend_held = false;
    }
    let resume_held_suspend = policy.lid_suspend_held
        && !sleep_inhibited(state)
        && claim_lid
        && state.power.lid_owned
        && state.power.lid_closed == Some(true)
        && lid_action == LidAction::Suspend;
    // Reconcile the canonical hardware answer. A rejected display operation
    // gets fresh user-activity grace rather than an unbounded retry loop.
    if let Some(id) = policy.last_display_result {
        let answered = state.power.last_result.is_some_and(|r| r.request == id);
        if answered || state.power.display_power == policy.blank_requested {
            policy.last_display_result = None;
            if state.power.display_power != policy.blank_requested {
                policy.idle_origin = activity.idle_micros;
                policy.notice = Some(PowerNotice::Failed);
            }
            policy.blank_requested = state.power.display_power;
        }
    }
    let mut target = state.power.display_power;
    if state.power.display_power == DisplayPower::On
        && policy.blank_requested != DisplayPower::On
        && policy.last_display_result.is_none()
    {
        policy.blank_requested = DisplayPower::On;
        policy.idle_origin = activity.idle_micros;
    }
    let idle = activity.idle_micros.saturating_sub(policy.idle_origin);
    if !inhibited
        && state.power.session_active
        && !state.power.preparing
        && policy.last_display_result.is_none()
    {
        for (seconds, power) in [(blank, DisplayPower::Blank), (off, DisplayPower::Off)] {
            if seconds == 0 {
                continue;
            }
            let deadline = seconds.saturating_mul(MICROS_PER_SECOND);
            if idle >= deadline {
                if power == DisplayPower::Off || target == DisplayPower::On {
                    target = power;
                }
            } else {
                request_wake(
                    state,
                    (deadline - idle).clamp(MIN_DESKTOP_WAKE_MICROS, MAX_DESKTOP_WAKE_MICROS),
                );
            }
        }
    }
    write_power_policy(state, policy);
    if target != state.power.display_power {
        let request = next_power_request(state);
        update_generation_state(state, |g| {
            g.power.blank_requested = target;
            g.power.last_display_result = Some(request);
        });
        if !generation_state(state).locked() {
            actions.push(lock_desktop_for(state, LockReason::Idle));
        }
        actions.push(DesktopAction::Power {
            operation: PowerOperation::Display {
                request,
                power: target,
            },
        });
    }
    if suspend_on_lid || resume_held_suspend {
        // Accepted, this locks before the suspend exactly as before, with the
        // sleep already pending, so the theme plays no lock scene for it.
        let suspend = request_suspend(state);
        let held_off = suspend == DesktopAction::None
            && generation_state(state).power.notice == Some(PowerNotice::Inhibited);
        update_generation_state(state, |g| g.power.lid_suspend_held = held_off);
        actions.push(suspend);
    }
    if lid_just_closed
        && matches!(lid_action, LidAction::Suspend | LidAction::Lock)
        && !generation_state(state).locked()
    {
        actions.push(lock_desktop_for(state, LockReason::Lid));
    }
    actions.push(settle_idle_sleep(state));
    desktop_actions(actions)
}

pub(super) fn selected_backlight(state: &DesktopState) -> Option<&Backlight> {
    let selected = persistent_state(state).power.backlight.clone();
    if let Some(selected) = selected {
        return state.power.backlights.iter().find(|b| b.id == selected);
    }
    state.power.backlights.iter().min_by_key(|b| {
        (
            match b.kind {
                BacklightKind::Firmware => 0,
                BacklightKind::Platform => 1,
                BacklightKind::Raw => 2,
            },
            &b.name,
        )
    })
}

pub(super) fn change_brightness(state: &mut DesktopState, increase: bool) -> DesktopAction {
    request_panel_brightness(state, |current| {
        if increase {
            current.saturating_add(5).min(100)
        } else {
            current.saturating_sub(5).max(1)
        }
    })
}

/// The level last asked of this panel while that is under way, else the one it reports.
pub(super) fn panel_brightness_target(state: &DesktopState, light: &Backlight) -> u8 {
    generation_state(state)
        .power
        .brightness_target
        .as_ref()
        .filter(|(id, _)| id == &light.id)
        .map_or(light.percent, |(_, percent)| *percent)
}

/// Asks the selected backlight for the level `choose` makes of its current one.
pub(super) fn request_panel_brightness(
    state: &mut DesktopState,
    choose: impl FnOnce(u8) -> u8,
) -> DesktopAction {
    if !state.power.connected || !state.power.session_active || state.power.preparing {
        update_generation_state(state, |g| {
            g.power.notice = Some(PowerNotice::BrightnessFailed)
        });
        return DesktopAction::None;
    }
    let policy = generation_state(state).power.clone();
    if policy.pending.is_some()
        && policy.pending_purpose != Some(PendingPowerPurpose::PanelBrightness)
    {
        update_generation_state(state, |g| g.power.notice = Some(PowerNotice::Busy));
        return DesktopAction::None;
    }
    let Some(light) = selected_backlight(state).cloned() else {
        update_generation_state(state, |g| g.power.notice = Some(PowerNotice::DeviceChanged));
        return DesktopAction::None;
    };
    let percent = choose(panel_brightness_target(state, &light));
    let request = next_power_request(state);
    update_generation_state(state, |g| {
        g.power.pending = Some(request);
        g.power.pending_purpose = Some(PendingPowerPurpose::PanelBrightness);
        g.power.pending_elapsed = 0;
        g.power.pending_clock_started = false;
    });
    update_generation_state(state, |g| {
        g.power.brightness_target = Some((light.id.clone(), percent))
    });
    DesktopAction::Power {
        operation: PowerOperation::Brightness {
            request,
            device: light.id,
            percent,
        },
    }
}

/// Shows the brightness overlay for the level just requested by this desktop; host-refused presses
/// report through the power notice like other failed power operations.
pub(super) fn show_brightness(state: &mut DesktopState, action: &DesktopAction) {
    let asked = matches!(action, DesktopAction::Power { .. });
    let Some(percent) = generation_state(state)
        .power
        .brightness_target
        .as_ref()
        .filter(|_| asked)
        .map(|(_, percent)| *percent)
    else {
        return;
    };
    show_feedback(state, FeedbackKind::Brightness { percent });
}

pub(super) fn critical_action_label(action: CriticalPowerAction) -> &'static str {
    match action {
        CriticalPowerAction::PowerOff => "Power off",
        CriticalPowerAction::Suspend => "Suspend (battery still drains)",
        CriticalPowerAction::Hibernate => "Hibernate (host managed)",
        CriticalPowerAction::HybridSleep => "Hybrid sleep (host managed)",
        CriticalPowerAction::Ignore => "None — save and connect power",
        CriticalPowerAction::Unknown => "Unavailable — save and connect power",
    }
}

pub(super) fn battery_label(state: &DesktopState) -> String {
    match state.power.battery_percent {
        Some(percent) => format!(
            "{percent}%{}",
            if state.power.charging {
                " +"
            } else if state.power.on_battery == Some(false) {
                " AC"
            } else {
                ""
            }
        ),
        None if state.power.on_battery == Some(false) => "AC power".into(),
        None => "Power ?".into(),
    }
}

pub(super) fn power_notice_text(notice: PowerNotice) -> &'static str {
    ui_static(match notice {
        PowerNotice::Unavailable => {
            "Sleep unavailable. The host must support this sleep mode and its lock delay."
        }
        PowerNotice::Inhibited => {
            "An application is preventing sleep. Finish its work and try again."
        }
        PowerNotice::Failed => {
            "The power operation failed or was refused. Your session is still here."
        }
        PowerNotice::Busy => "A power operation is already in progress. Wait before trying again.",
        PowerNotice::DeviceChanged => {
            "Backlight unavailable or changed. Choose a device in Power settings."
        }
        PowerNotice::BrightnessFailed => {
            "Brightness could not be changed. Check the selected backlight in Power settings."
        }
        PowerNotice::ProfileFailed => {
            "The power profile could not be changed. Check Power settings and try again."
        }
        PowerNotice::RefreshFailed => {
            "Brightness could not be refreshed. Check the connected devices and try again."
        }
        PowerNotice::TimedOut => {
            "The host did not confirm the power operation. Check Power settings before retrying."
        }
    })
}

pub(super) fn power_notice(state: &DesktopState) -> Option<String> {
    let policy = generation_state(state).power.clone();
    if policy.battery_level == 2 {
        return Some(format!(
            "Battery critical. Save now. Host action: {}.",
            critical_action_label(state.power.critical_action)
        ));
    }
    if let Some(notice) = policy.notice {
        return Some(power_notice_text(notice).into());
    }
    if let Some(notice) = charge_notice(&policy.charge) {
        return Some(notice);
    }
    (policy.battery_level == 1).then(|| {
        format!(
            "Battery low ({}). Connect power and save your work.",
            battery_label(state)
        )
    })
}

pub(super) fn power_notice_rectangle(state: &DesktopState) -> Option<(usize, Rect)> {
    power_notice(state)?;
    let index = state
        .displays
        .iter()
        .position(|d| d.primary)
        .or_else(|| (!state.outputs.is_empty()).then_some(0))?;
    let output = *state.outputs.get(index)?;
    Some((
        index,
        Rect {
            x: output.x + 12,
            y: output.y + 12,
            width: (output.width - 24).min(800),
            height: 50,
        },
    ))
}

pub(super) fn push_power_notice(elements: &mut Vec<SolidSceneElement>, state: &DesktopState) {
    let (Some(text), Some((index, rectangle))) =
        (power_notice(state), power_notice_rectangle(state))
    else {
        return;
    };
    let _trusted = seeddesk_ui::appearance::TrustedSurface::enter();
    skin::dialog(
        &mut ScenePainter::solids(elements, OutputGrid::of(state, index)).claiming(Claim::Ground),
        &shell_theme(),
        area(rectangle),
        &shell_look()
            .rest(ink(panel_rgba()))
            .corners(shell_corners(Rounding::Medium))
            .glow(shell_glow(Lift::Popup)),
    );
    for (line, text) in wrapped_words(detail_font(), &text, rectangle.width - 16, 2)
        .iter()
        .enumerate()
    {
        push_text(
            elements,
            OutputGrid::of(state, index),
            detail_font(),
            text,
            rectangle.x + 8,
            rectangle.y + 8 + line as i32 * detail_font().line_height,
            lock_refused_rgba(),
        );
    }
}

fn idle_sleep_seconds(state: &DesktopState) -> u64 {
    let preferences = persistent_state(state);
    match state.power.on_battery {
        Some(false) => preferences.power.suspend_ac_seconds,
        Some(true) => preferences.power.suspend_battery_seconds,
        None => 0,
    }
}

fn idle_sleep_blocked(state: &DesktopState) -> bool {
    // These remain effective behind the lock curtain. Explicit sleep only
    // consults sleep inhibitors; an idle inhibitor alone is not a veto there.
    automatic_idle_inhibited(state) || !can_request_sleep(state, SleepMode::Suspend)
}

fn schedule_idle_sleep_wake(state: &mut DesktopState) {
    let policy = generation_state(state).power.idle_sleep.clone();
    let seconds = idle_sleep_seconds(state);
    if seconds == 0 || !policy.initialized || policy.attempted || idle_sleep_blocked(state) {
        return;
    }
    let idle = state.activity.idle_micros.saturating_sub(policy.origin);
    request_wake(
        state,
        seconds
            .saturating_mul(MICROS_PER_SECOND)
            .saturating_sub(idle)
            .clamp(MIN_DESKTOP_WAKE_MICROS, MAX_DESKTOP_WAKE_MICROS),
    );
}

fn settle_idle_sleep(state: &mut DesktopState) -> DesktopAction {
    let mut policy = generation_state(state).power.idle_sleep.clone();
    let context = Some(idle_sleep_context(state));
    let blocked = idle_sleep_blocked(state);
    let activity = state.activity;
    if !policy.initialized || policy.context != context || (policy.blocked && !blocked) {
        policy.initialized = true;
        policy.activity_serial = activity.serial;
        policy.origin = activity.idle_micros;
        policy.attempted = false;
    } else if policy.activity_serial != activity.serial {
        policy.activity_serial = activity.serial;
        policy.origin = 0;
        policy.attempted = false;
    }
    policy.blocked = blocked;
    policy.context = context;
    let seconds = idle_sleep_seconds(state);
    let due = seconds != 0
        && !blocked
        && !policy.attempted
        && activity.idle_micros.saturating_sub(policy.origin)
            >= seconds.saturating_mul(MICROS_PER_SECOND);
    // An unanswered or refused automatic attempt is not retried without new
    // physical input or a new complete interval after a lifecycle change.
    if due {
        policy.attempted = true;
    }
    write_idle_sleep_policy(state, policy);
    if due {
        request_suspend(state)
    } else {
        schedule_idle_sleep_wake(state);
        DesktopAction::None
    }
}

fn allocate_policy_request(state: &DesktopState, policy: &mut PowerPolicy) -> u64 {
    policy.next_request = policy
        .next_request
        .max(state.power.last_result.map_or(0, |r| r.request))
        .saturating_add(1)
        .max(1);
    policy.next_request
}

fn refresh_brightness_request(
    state: &DesktopState,
    policy: &mut PowerPolicy,
    kind: BrightnessKind,
) -> DesktopAction {
    if !state.power.session_active || state.power.preparing {
        return DesktopAction::None;
    }
    if let Some(pending) = policy
        .refresh_pending
        .iter_mut()
        .find(|pending| pending.kind == kind)
    {
        pending.again = true;
        return DesktopAction::None;
    }
    let request = allocate_policy_request(state, policy);
    policy.refresh_pending.push(PowerBrightnessRefresh {
        kind,
        request: PowerRequest::new(request),
        again: false,
    });
    DesktopAction::Power {
        operation: PowerOperation::RefreshBrightness { request, kind },
    }
}

pub(super) fn refresh_power_brightness(
    state: &mut DesktopState,
    kind: BrightnessKind,
) -> DesktopAction {
    let mut policy = generation_state(state).power.clone();
    let action = refresh_brightness_request(state, &mut policy, kind);
    write_power_policy(state, policy);
    action
}

pub(super) fn refresh_power_page(state: &mut DesktopState) -> DesktopAction {
    let context = page_brightness_kind(generation_state(state).power.page);
    update_generation_state(state, |g| g.power.refresh_context = context);
    context.map_or(DesktopAction::None, |kind| {
        refresh_power_brightness(state, kind)
    })
}

pub(super) fn request_power_profile(
    state: &mut DesktopState,
    profile: PowerProfile,
) -> DesktopAction {
    if !state.power.session_active
        || state.power.preparing
        || !state
            .power
            .power_profiles
            .as_ref()
            .is_some_and(|p| p.available.contains(&profile))
    {
        update_generation_state(state, |g| g.power.notice = Some(PowerNotice::ProfileFailed));
        return DesktopAction::None;
    }
    let request = next_power_request(state);
    update_generation_state(state, |g| {
        g.power.profile_pending = Some(PowerRequest::new(request))
    });
    DesktopAction::Power {
        operation: PowerOperation::Profile { request, profile },
    }
}

fn same_control(a: &BrightnessControl, b: &BrightnessControl) -> bool {
    a.id == b.id
        && a.kind == b.kind
        && a.output == b.output
        && a.maximum == b.maximum
        && a.writable == b.writable
}

pub(super) fn device_brightness_target(state: &DesktopState, light: &BrightnessControl) -> u32 {
    generation_state(state)
        .power
        .device_pending
        .get(&light.id)
        .filter(|p| same_control(&p.control, light))
        .map_or(light.level, |p| p.target)
}

pub(super) fn request_device_brightness(
    state: &mut DesktopState,
    id: &str,
    level: u32,
) -> DesktopAction {
    let Some(light) = state
        .power
        .brightness_controls
        .iter()
        .find(|c| c.id == id)
        .cloned()
    else {
        update_generation_state(state, |g| g.power.notice = Some(PowerNotice::DeviceChanged));
        return DesktopAction::None;
    };
    if !state.power.session_active
        || state.power.preparing
        || !light.writable
        || level > light.maximum
    {
        update_generation_state(state, |g| {
            g.power.notice = Some(PowerNotice::BrightnessFailed)
        });
        return DesktopAction::None;
    }
    let pending = generation_state(state)
        .power
        .device_pending
        .get(id)
        .cloned();
    if let Some(pending) = pending {
        if !same_control(&pending.control, &light) {
            update_generation_state(state, |g| g.power.notice = Some(PowerNotice::DeviceChanged));
            return DesktopAction::None;
        }
        // One in-flight write per live device. Dragging or pressing again
        // replaces the queued target rather than filling a service queue.
        update_generation_state(state, |g| {
            g.power.device_pending.get_mut(id).unwrap().target = level
        });
        return DesktopAction::None;
    }
    let request = next_power_request(state);
    update_generation_state(state, |g| {
        g.power.device_pending.insert(
            id.to_owned(),
            PendingDeviceBrightness {
                request: PowerRequest::new(request),
                control: light,
                sent: level,
                target: level,
            },
        );
    });
    DesktopAction::Power {
        operation: PowerOperation::DeviceBrightness {
            request,
            device: id.to_owned(),
            level,
        },
    }
}

fn settle_control_requests(
    state: &DesktopState,
    policy: &mut PowerPolicy,
    actions: &mut Vec<DesktopAction>,
    result: Option<PowerResult>,
) {
    if let Some(request) = &policy.profile_pending {
        if let Some(result) = result.filter(|r| r.request == request.request) {
            if result.outcome != PowerOutcome::Accepted {
                policy.notice = Some(PowerNotice::ProfileFailed);
            }
            policy.profile_pending = None;
        } else if request.expired() {
            policy.notice = Some(PowerNotice::ProfileFailed);
            policy.profile_pending = None;
        }
    }
    let mut refresh_again = Vec::new();
    policy.refresh_pending.retain(|pending| {
        if let Some(result) = result.filter(|r| r.request == pending.request.request) {
            if result.outcome != PowerOutcome::Accepted {
                policy.notice = Some(PowerNotice::RefreshFailed);
            } else if pending.again {
                refresh_again.push(pending.kind);
            }
            false
        } else if pending.request.expired() {
            policy.notice = Some(PowerNotice::RefreshFailed);
            false
        } else {
            true
        }
    });
    for kind in refresh_again {
        actions.push(refresh_brightness_request(state, policy, kind));
    }
    let mut next = Vec::new();
    policy.device_pending.retain(|id, pending| {
        let live = state
            .power
            .brightness_controls
            .iter()
            .any(|c| same_control(c, &pending.control));
        if !live {
            policy.notice = Some(PowerNotice::DeviceChanged);
            return false;
        }
        if pending.request.expired() {
            policy.notice = Some(PowerNotice::BrightnessFailed);
            return false;
        }
        let Some(result) = result.filter(|r| r.request == pending.request.request) else {
            return true;
        };
        if result.outcome != PowerOutcome::Accepted {
            policy.notice = Some(if result.outcome == PowerOutcome::DeviceChanged {
                PowerNotice::DeviceChanged
            } else {
                PowerNotice::BrightnessFailed
            });
        } else if pending.target != pending.sent
            && state.power.session_active
            && !state.power.preparing
        {
            next.push((id.clone(), pending.control.clone(), pending.target));
        }
        false
    });
    for (id, control, target) in next {
        let request = allocate_policy_request(state, policy);
        policy.device_pending.insert(
            id.clone(),
            PendingDeviceBrightness {
                request: PowerRequest::new(request),
                control,
                sent: target,
                target,
            },
        );
        actions.push(DesktopAction::Power {
            operation: PowerOperation::DeviceBrightness {
                request,
                device: id,
                level: target,
            },
        });
    }
}

fn complete_primary_power_result(policy: &mut PowerPolicy, result: PowerResult) {
    if policy.pending == Some(result.request) {
        let brightness = policy.pending_purpose == Some(PendingPowerPurpose::PanelBrightness);
        policy.pending = None;
        policy.pending_purpose = None;
        policy.brightness_target = None;
        policy.notice = match result.outcome {
            PowerOutcome::Accepted => None,
            PowerOutcome::Unavailable | PowerOutcome::Failed if brightness => {
                Some(PowerNotice::BrightnessFailed)
            }
            PowerOutcome::Unavailable => Some(PowerNotice::Unavailable),
            PowerOutcome::Inhibited => Some(PowerNotice::Inhibited),
            PowerOutcome::Failed => Some(PowerNotice::Failed),
            PowerOutcome::Busy => Some(PowerNotice::Busy),
            PowerOutcome::DeviceChanged => Some(PowerNotice::DeviceChanged),
        };
    }
}

/// Each completion event owns exactly one request identity. The snapshot's
/// legacy summary can repeat or lag it without completing another purpose.
pub(super) fn complete_power_request(
    state: &mut DesktopState,
    result: PowerResult,
) -> DesktopAction {
    let mut policy = generation_state(state).power.clone();
    // Advance next_request past completions from prior generations to avoid ID reuse.
    policy.next_request = policy.next_request.max(result.request);
    complete_primary_power_result(&mut policy, result);
    complete_charge_request(state, &mut policy.charge, result);
    if policy.last_display_result == Some(result.request) {
        policy.last_display_result = None;
        if result.outcome != PowerOutcome::Accepted {
            policy.idle_origin = state.activity.idle_micros;
            policy.blank_requested = state.power.display_power;
            policy.notice = Some(PowerNotice::Failed);
        }
    }
    let mut actions = Vec::new();
    settle_control_requests(state, &mut policy, &mut actions, Some(result));
    write_power_policy(state, policy);
    desktop_actions(actions)
}

// Charge receipts share the existing power request namespace. A foreign
// completion must never retire a receipt for another purpose.
pub(super) fn charge_request_is_unique(policy: &PowerPolicy, request: u64) -> bool {
    policy.pending != Some(request)
        && policy.last_display_result != Some(request)
        && !policy
            .profile_pending
            .as_ref()
            .is_some_and(|p| p.request == request)
        && !policy
            .refresh_pending
            .iter()
            .any(|p| p.request.request == request)
        && !policy
            .device_pending
            .values()
            .any(|p| p.request.request == request)
}
