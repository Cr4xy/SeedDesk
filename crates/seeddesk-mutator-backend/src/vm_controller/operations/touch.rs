//! Direct-touch and touchpad gesture operations.

use std::{collections::BTreeSet, time::Duration};

use anyhow::Result;
use serde_json::{json, Value};

use super::super::display::ABSOLUTE_AXIS_MAX;
use super::super::guest::Guest;
use super::super::process::shell_quote;
use super::super::request::wait_while_authorized;
use super::super::request::VmRequestStop;
use crate::vm_bridge::{
    VmGestureDirection, VmGestureKind, VmPortalOutcome, VmPortalReply, VmTouchAction, VmTouchEvent,
};

pub(in super::super) fn touch_packet(
    action: &str,
    contact: u32,
    tracking_id: i64,
    axis: &str,
    value: u64,
) -> Value {
    json!({
        "type": "mtt",
        "data": {
            "type": action,
            "slot": contact,
            "tracking-id": tracking_id,
            "axis": axis,
            "value": value,
        }
    })
}

/// Maps pixel center to multitouch axis; device is bound to output 0, not combined desktop bounds.
pub(in super::super) fn touch_axis(coordinate: u32, extent: u32) -> u64 {
    let extent = u64::from(extent.max(1));
    let coordinate = u64::from(coordinate);
    ((coordinate * 2 + 1) * ABSOLUTE_AXIS_MAX / (extent * 2)).min(ABSOLUTE_AXIS_MAX)
}

pub(in super::super) fn touch_viewport(guest: &Guest) -> (u32, u32) {
    guest
        .pointer_topology
        .output(0)
        .map_or(guest.viewport, |space| {
            (space.snapshot.width, space.snapshot.height)
        })
}

pub(in super::super) fn send_touch_event(guest: &Guest, event: VmTouchEvent) -> Result<()> {
    let (width, height) = touch_viewport(guest);
    let tracking = i64::from(event.contact) + 1;
    let x = touch_axis(event.x, width);
    let y = touch_axis(event.y, height);
    let mut packets = Vec::with_capacity(3);
    match event.action {
        VmTouchAction::Begin => {
            packets.push(touch_packet("begin", event.contact, tracking, "x", x));
            packets.push(touch_packet("data", event.contact, tracking, "x", x));
            packets.push(touch_packet("data", event.contact, tracking, "y", y));
        }
        VmTouchAction::Move => {
            packets.push(touch_packet("update", event.contact, tracking, "x", x));
            packets.push(touch_packet("data", event.contact, tracking, "x", x));
            packets.push(touch_packet("data", event.contact, tracking, "y", y));
        }
        VmTouchAction::End => {
            packets.push(touch_packet("data", event.contact, tracking, "x", x));
            packets.push(touch_packet("data", event.contact, tracking, "y", y));
            packets.push(touch_packet("end", event.contact, -1, "x", x));
        }
    }
    guest.qmp(
        "input-send-event",
        json!({"device": "display0", "head": 0, "events": packets}),
    )?;
    Ok(())
}

pub(in super::super) fn cancel_touch_contacts(guest: &Guest, contacts: &BTreeSet<u32>) {
    if contacts.is_empty() {
        return;
    }
    let packets = contacts
        .iter()
        .map(|contact| touch_packet("cancel", *contact, -1, "x", 0))
        .collect::<Vec<_>>();
    let _ = guest.qmp(
        "input-send-event",
        json!({"device": "display0", "head": 0, "events": packets}),
    );
}

pub(in super::super) fn touch(
    guest: &Guest,
    events: &[VmTouchEvent],
    stop: &VmRequestStop<'_>,
) -> Result<VmPortalReply> {
    if !guest.touchscreen_available {
        return Ok(VmPortalReply::new(
            VmPortalOutcome::Refused,
            "This guest profile has no usable provisioned touchscreen, so no touch was sent.",
            json!({"device": "touchscreen", "available": false, "profile": guest.profile.wire()}),
        ));
    }
    let (width, height) = touch_viewport(guest);
    for event in events {
        if event.x >= width || event.y >= height {
            return Ok(VmPortalReply::new(
                VmPortalOutcome::Refused,
                format!(
                    "({}, {}) is outside output 0's {width}x{height} snapshot grid. \
                     Coordinates are refused rather than clamped, so no touch was sent.",
                    event.x, event.y
                ),
                json!({"device": "touchscreen", "available": true, "output": 0, "viewport": {"width": width, "height": height}}),
            ));
        }
    }
    let started = seeddesk_core::clock::behaviour();
    let mut active = BTreeSet::new();
    let result = (|| -> Result<()> {
        for event in events {
            let target = Duration::from_millis(event.at_ms);
            let elapsed = seeddesk_core::clock::behaviour_since(started);
            if elapsed < target {
                wait_while_authorized(stop, target - elapsed)?;
            } else {
                wait_while_authorized(stop, Duration::ZERO)?;
            }
            match event.action {
                VmTouchAction::Begin => {
                    // Record contact before QMP send so cleanup cancels it even on partial failure.
                    active.insert(event.contact);
                }
                VmTouchAction::Move => {}
                VmTouchAction::End => {}
            }
            send_touch_event(guest, *event)?;
            if event.action == VmTouchAction::End {
                active.remove(&event.contact);
            }
        }
        Ok(())
    })();
    if result.is_err() || !active.is_empty() {
        cancel_touch_contacts(guest, &active);
    }
    result?;
    Ok(VmPortalReply::new(
        VmPortalOutcome::Ok,
        format!(
            "Sent {} direct-touch event(s) through the guest touchscreen.",
            events.len()
        ),
        json!({
            "device": "touchscreen",
            "available": true,
            "events": events.len(),
            "contacts_released": true,
            "requested_duration_ms": events.last().map_or(0, |event| event.at_ms),
            "elapsed_ms": u64::try_from(seeddesk_core::clock::behaviour_since(started).as_millis()).unwrap_or(u64::MAX),
            "route": "qemu_multitouch_to_evdev_to_libinput",
        }),
    ))
}

#[allow(clippy::too_many_arguments)]
pub(in super::super) fn touchpad_gesture(
    guest: &Guest,
    kind: VmGestureKind,
    direction: VmGestureDirection,
    amount: u32,
    duration_ms: u64,
    steps: u32,
    fingers: u32,
    stop: &VmRequestStop<'_>,
) -> Result<VmPortalReply> {
    if !guest.touchpad_available {
        return Ok(VmPortalReply::new(
            VmPortalOutcome::Refused,
            "This guest profile has no usable provisioned touchpad, so no gesture was sent.",
            json!({"device": "touchpad", "available": false, "profile": guest.profile.wire()}),
        ));
    }
    let request = json!({
        "gesture": kind.wire(),
        "direction": direction.wire(),
        "amount": amount,
        "duration_ms": duration_ms,
        "steps": steps,
        "fingers": fingers,
    });
    let command = format!(
        "sudo -- /opt/seeddesk/interactive-input gesture {}",
        shell_quote(&request.to_string())
    );
    let started = seeddesk_core::clock::measurement();
    let output = guest.ssh_while_authorized(
        &command,
        Duration::from_millis(duration_ms.saturating_add(5_000)),
        stop,
    )?;
    if !output.status.success() {
        return Ok(VmPortalReply::new(
            VmPortalOutcome::Refused,
            "This guest profile has no usable provisioned touchpad, so no gesture was sent.",
            json!({
                "device": "touchpad",
                "available": false,
                "profile": guest.profile.wire(),
                "status": output.status.code(),
            }),
        ));
    }
    Ok(VmPortalReply::new(
        VmPortalOutcome::Ok,
        format!(
            "Sent a {}-finger {} {} gesture through the guest touchpad.",
            fingers,
            direction.wire(),
            kind.wire()
        ),
        json!({
            "device": "touchpad",
            "available": true,
            "gesture": kind.wire(),
            "direction": direction.wire(),
            "amount": amount,
            "duration_ms": duration_ms,
            "steps": steps,
            "fingers": fingers,
            "contacts_released": true,
            "elapsed_ms": u64::try_from(seeddesk_core::clock::measured_since(started).as_millis()).unwrap_or(u64::MAX),
            "route": "guest_uinput_to_evdev_to_libinput",
        }),
    ))
}
