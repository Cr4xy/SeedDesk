use super::*;
use seeddesk_core::desktop_protocol::{
    validate_power_operation, validate_power_state, ChargeThresholdControl, PowerOperation,
    PowerOutcome, PowerResult, PowerState,
};

// This is a reporting deadline, not the lifetime of a hardware operation.
// The provider owns its queue, write/readback deadlines and terminal results.
const CHARGE_CONFIRMATION_MICROS: u64 = 15 * MICROS_PER_SECOND;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub(super) struct ChargePolicy {
    pub selected: Option<String>,
    // The native provider admits one charge selection at a time. Keep one
    // receipt here as well, including while that device's query hides it from
    // the current inventory. No device-count cap or growing tombstone list.
    pub pending: Option<ChargeRequest>,
    pub last: Option<ChargeReceipt>,
    pub refusal: Option<ChargeRefusal>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ChargeRequest {
    pub request: u64,
    pub battery: ChargeThresholdControl,
    pub enabled: bool,
    pub elapsed: u64,
    pub clock_started: bool,
}

impl ChargeRequest {
    pub fn unconfirmed(&self) -> bool {
        self.elapsed == CHARGE_CONFIRMATION_MICROS
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ChargeReceipt {
    pub request: u64,
    pub battery: ChargeThresholdControl,
    pub enabled: bool,
    pub outcome: PowerOutcome,
    // The latest report for this exact incarnation, never the requested
    // value substituted as an observation. The result itself attests the
    // provider's matching fresh readback when it says Accepted.
    pub readback: Option<ChargeThresholdControl>,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum ChargeRefusal {
    Unavailable,
    DeviceChanged,
}

pub(super) fn charge_controls(state: &DesktopState) -> &[ChargeThresholdControl] {
    // Unsupported and unknown records are just as real as capable batteries.
    &state.power.charge_thresholds
}

pub(super) fn selected_charge_control(state: &DesktopState) -> Option<&ChargeThresholdControl> {
    let generation = generation_state(state);
    let selected = generation.power.charge.selected.as_ref()?;
    charge_controls(state).iter().find(|c| &c.id == selected)
}

pub(super) fn cycle_charge_battery(state: &mut DesktopState, forward: bool) {
    let charge = &generation_state(state).power.charge;
    if charge.pending.is_some() {
        return;
    }
    let controls = charge_controls(state);
    if controls.is_empty() {
        return;
    }
    let current = controls
        .iter()
        .position(|c| Some(&c.id) == charge.selected.as_ref());
    let next = match (current, forward) {
        (Some(i), true) => (i + 1) % controls.len(),
        (Some(i), false) => (i + controls.len() - 1) % controls.len(),
        (None, true) => 0,
        (None, false) => controls.len() - 1,
    };
    let id = controls[next].id.clone();
    update_generation_state(state, |g| {
        g.power.charge.selected = Some(id);
        g.power.charge.refusal = None;
        g.power.controls_epoch = g.power.controls_epoch.saturating_add(1);
    });
}

pub(super) fn can_change_charge_threshold(state: &DesktopState) -> bool {
    let charge = &generation_state(state).power.charge;
    charge.pending.is_none()
        && state.power.session_active
        && !state.power.preparing
        && selected_charge_control(state).is_some_and(|c| c.supported && c.enabled.is_some())
}

pub(super) fn request_charge_threshold(
    state: &mut DesktopState,
    id: &str,
    enabled: bool,
) -> DesktopAction {
    let charge = &generation_state(state).power.charge;
    // No second request or queued target, including for another battery.
    // Neither a repeated press nor a changed snapshot retires this receipt.
    if charge.pending.is_some() {
        return DesktopAction::None;
    }
    let battery = charge_controls(state).iter().find(|c| c.id == id).cloned();
    if battery.as_ref().is_some_and(|c| c.enabled == Some(enabled)) {
        return DesktopAction::None;
    }
    let refusal = match &battery {
        None => Some(ChargeRefusal::DeviceChanged),
        Some(c) if !c.supported || c.enabled.is_none() => Some(ChargeRefusal::Unavailable),
        Some(_) if !state.power.session_active || state.power.preparing => {
            Some(ChargeRefusal::Unavailable)
        }
        _ => None,
    };
    if let Some(refusal) = refusal {
        update_generation_state(state, |g| g.power.charge.refusal = Some(refusal));
        return DesktopAction::None;
    }
    let battery = battery.unwrap();
    if generation_state(state).power.next_request == u64::MAX
        || state
            .power
            .last_result
            .is_some_and(|r| r.request == u64::MAX)
    {
        update_generation_state(state, |g| {
            g.power.charge.refusal = Some(ChargeRefusal::Unavailable)
        });
        return DesktopAction::None;
    }
    let request = next_power_request(state);
    update_generation_state(state, |g| {
        g.power.charge.selected = Some(battery.id.clone());
        g.power.charge.pending = Some(ChargeRequest {
            request,
            battery,
            enabled,
            elapsed: 0,
            clock_started: false,
        });
        g.power.charge.refusal = None;
    });
    request_wake(state, MICROS_PER_SECOND);
    DesktopAction::Power {
        operation: PowerOperation::ChargeThreshold {
            request,
            device: id.to_owned(),
            enabled,
        },
    }
}

pub(super) fn advance_charge_request(charge: &mut ChargePolicy, elapsed: u64, preparing: bool) {
    if let Some(pending) = &mut charge.pending {
        if preparing {
            pending.clock_started = false;
        } else {
            if pending.clock_started {
                pending.elapsed = pending
                    .elapsed
                    .saturating_add(elapsed)
                    .min(CHARGE_CONFIRMATION_MICROS);
            }
            pending.clock_started = true;
        }
    }
}

pub(super) fn settle_charge_policy(state: &DesktopState, charge: &mut ChargePolicy) {
    if let Some(last) = &mut charge.last {
        if let Some(control) = charge_controls(state)
            .iter()
            .find(|c| c.id == last.battery.id)
        {
            last.readback = Some(control.clone());
        }
    }
}

pub(super) fn complete_charge_request(
    state: &DesktopState,
    charge: &mut ChargePolicy,
    result: PowerResult,
) {
    if !charge
        .pending
        .as_ref()
        .is_some_and(|p| p.request == result.request)
    {
        return;
    }
    let pending = charge.pending.take().unwrap();
    charge.last = Some(ChargeReceipt {
        request: pending.request,
        readback: charge_controls(state)
            .iter()
            .find(|c| c.id == pending.battery.id)
            .cloned(),
        battery: pending.battery,
        enabled: pending.enabled,
        outcome: result.outcome,
    });
    charge.refusal = None;
}

pub(super) fn charge_battery_label(state: &DesktopState) -> String {
    if let Some(control) = selected_charge_control(state) {
        return control.name.clone();
    }
    let charge = &generation_state(state).power.charge;
    let remembered = charge
        .pending
        .as_ref()
        .map(|p| &p.battery)
        .or_else(|| charge.last.as_ref().map(|p| &p.battery))
        .filter(|c| Some(&c.id) == charge.selected.as_ref());
    remembered.map_or_else(
        || {
            if charge.selected.is_some() {
                "Selected battery unavailable".into()
            } else {
                "Choose a battery".into()
            }
        },
        |c| format!("{} (unavailable)", c.name),
    )
}

fn charge_enabled_label(enabled: Option<bool>) -> &'static str {
    match enabled {
        Some(true) => "Enabled",
        Some(false) => "Disabled",
        None => "Unknown",
    }
}

pub(super) fn charge_limit_label(state: &DesktopState) -> String {
    let charge = &generation_state(state).power.charge;
    if let Some(pending) = &charge.pending {
        return if pending.unconfirmed() {
            "Unconfirmed; firmware may have changed".into()
        } else {
            format!(
                "Waiting to confirm {}",
                if pending.enabled {
                    "enabled"
                } else {
                    "disabled"
                }
            )
        };
    }
    selected_charge_control(state).map_or_else(
        || "Unavailable".into(),
        |c| {
            if c.supported {
                charge_enabled_label(c.enabled).into()
            } else {
                "Unavailable".into()
            }
        },
    )
}

pub(super) fn charge_thresholds_label(control: Option<&ChargeThresholdControl>) -> String {
    control.map_or_else(
        || "Unknown".into(),
        |c| {
            format!(
                "Start: {}; end: {}",
                charge_percent(c.start),
                charge_percent(c.end)
            )
        },
    )
}

fn charge_percent(percent: Option<u8>) -> String {
    percent.map_or_else(|| "firmware / unreported".into(), |p| format!("{p}%"))
}

fn charge_outcome_label(outcome: PowerOutcome) -> &'static str {
    ui_static(match outcome {
        PowerOutcome::Accepted => "Confirmed by the power service",
        PowerOutcome::Unavailable => "Charge limiting unavailable",
        PowerOutcome::Inhibited => "Permission to change charge limits was refused",
        PowerOutcome::Failed => "Change not confirmed; firmware may have changed",
        PowerOutcome::Busy => "Another charge-limit operation is in progress",
        PowerOutcome::DeviceChanged => {
            "Battery changed; the earlier firmware setting may have changed"
        }
    })
}

pub(super) fn charge_notice(charge: &ChargePolicy) -> Option<String> {
    if charge
        .pending
        .as_ref()
        .is_some_and(ChargeRequest::unconfirmed)
    {
        return Some(ui_text("Charge-limit change was not confirmed. Firmware may have changed. Still waiting for the power service; no retry was sent."));
    }
    if let Some(refusal) = charge.refusal {
        return Some(ui_text(match refusal {
            ChargeRefusal::Unavailable => "Charge limiting unavailable. The battery must report support and its current setting in an active session.",
            ChargeRefusal::DeviceChanged => "The selected battery is unavailable or changed. Choose a battery in Power settings.",
        }));
    }
    charge
        .last
        .as_ref()
        .filter(|r| charge.pending.is_none() && r.outcome != PowerOutcome::Accepted)
        .map(|r| {
            ui_format(
                "{outcome}. Battery: {name}.",
                &[
                    ("outcome", charge_outcome_label(r.outcome)),
                    ("name", &r.battery.name),
                ],
            )
        })
}

pub(super) fn charge_details_text(state: &DesktopState) -> String {
    let charge = &generation_state(state).power.charge;
    let control = selected_charge_control(state);
    let mut text = format!(
        "{}\nCharge limiting: {}\nCurrent reported setting: {}\n{}",
        charge_battery_label(state),
        charge_limit_label(state),
        charge_enabled_label(control.and_then(|c| c.enabled)),
        charge_thresholds_label(control)
    );
    if let Some(pending) = &charge.pending {
        text.push_str(&format!(
            "\nRequested: {}. Waiting for confirmation; no automatic retry.",
            charge_enabled_label(Some(pending.enabled))
        ));
    }
    if let Some(last) = charge
        .last
        .as_ref()
        .filter(|r| Some(&r.battery.id) == charge.selected.as_ref())
    {
        text.push_str(&format!(
            "\nLast request: {}\n{}",
            charge_enabled_label(Some(last.enabled)),
            charge_outcome_label(last.outcome)
        ));
        if let Some(readback) = &last.readback {
            text.push_str(&format!(
                "\nLast reported reading: {}\n{}",
                charge_enabled_label(readback.enabled),
                charge_thresholds_label(Some(readback))
            ));
        } else {
            text.push_str("\nReadback details unavailable");
        }
    }
    text
}

pub(super) fn validate_charge_policy(policy: &PowerPolicy) -> Result<()> {
    let charge = &policy.charge;
    let operation = |request, id: &str, enabled| PowerOperation::ChargeThreshold {
        request,
        device: id.to_owned(),
        enabled,
    };
    let control = |c: &ChargeThresholdControl| {
        validate_power_state(&PowerState {
            charge_thresholds: vec![c.clone()],
            ..PowerState::default()
        })
    };
    if let Some(id) = &charge.selected {
        validate_power_operation(&operation(1, id, false))?;
    }
    if let Some(pending) = &charge.pending {
        validate_power_operation(&operation(
            pending.request,
            &pending.battery.id,
            pending.enabled,
        ))?;
        control(&pending.battery)?;
        if pending.request > policy.next_request
            || charge.selected.as_ref() != Some(&pending.battery.id)
            || !pending.battery.supported
            || pending.battery.enabled != Some(!pending.enabled)
            || pending.elapsed > CHARGE_CONFIRMATION_MICROS
            || !charge_request_is_unique(policy, pending.request)
        {
            bail!("invalid pending charge-limit receipt");
        }
    }
    if let Some(last) = &charge.last {
        validate_power_operation(&operation(last.request, &last.battery.id, last.enabled))?;
        control(&last.battery)?;
        if last.request > policy.next_request
            || charge
                .pending
                .as_ref()
                .is_some_and(|p| p.request <= last.request)
            || !last.battery.supported
            || last.battery.enabled != Some(!last.enabled)
        {
            bail!("invalid completed charge-limit receipt");
        }
        if let Some(readback) = &last.readback {
            control(readback)?;
            if readback.id != last.battery.id {
                bail!("charge-limit readback belongs to another battery");
            }
        }
    }
    Ok(())
}
