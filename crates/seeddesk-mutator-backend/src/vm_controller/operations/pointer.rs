//! Pointer movement, clicking, buttons, and scrolling.

use std::time::Duration;

use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};

use super::super::display::PointerLocation;
use super::super::display::PointerSize;
use super::super::guest::Guest;
use super::super::input::{InputCancellation, InputDelivery};
use super::super::operations::keyboard::interruptible_input_wait;
use super::super::process::bounded;
use super::super::process::without_host_paths;
use super::super::request::VmRequestStop;
use crate::vm_bridge::{base64, VmPointerButton, VmPortalOutcome, VmPortalReply, MAX_MOVE_STEPS};

pub(in super::super) fn pointer_fields(guest: &Guest) -> Value {
    let held_buttons = guest
        .held_buttons
        .iter()
        .map(|button| button.wire())
        .collect::<Vec<_>>();
    match guest.pointer {
        Some(pointer) => {
            let viewport = guest
                .pointer_topology
                .output(pointer.output)
                .map(|space| space.snapshot)
                .unwrap_or(PointerSize {
                    width: guest.viewport.0,
                    height: guest.viewport.1,
                });
            json!({
                "output": pointer.output,
                "x": pointer.x,
                "y": pointer.y,
                "space": "output_snapshot",
                "viewport": {"width": viewport.width, "height": viewport.height},
                "held_buttons": held_buttons,
            })
        }
        None => json!({
            "output": null,
            "x": null,
            "y": null,
            "space": "output_snapshot",
            "viewport": null,
            "held_buttons": held_buttons,
        }),
    }
}

impl Guest {
    pub(in super::super) fn pointer_spaces_fields(&self) -> Vec<Value> {
        self.pointer_topology
            .outputs
            .iter()
            .filter_map(|space| self.pointer_topology.fields(space.output))
            .collect()
    }

    pub(in super::super) fn pointer_target(
        &mut self,
        output: u32,
        x: u32,
        y: u32,
    ) -> Result<std::result::Result<PointerLocation, VmPortalReply>> {
        if self.desktop_ready {
            if let Err(error) = self.refresh_pointer_topology() {
                return Ok(Err(VmPortalReply::new(
                    VmPortalOutcome::Refused,
                    "The visible-output mapping could not be confirmed, so the pointer was not moved.",
                    json!({
                        "detail": bounded(&without_host_paths(&format!("{error:#}")), 512),
                        "pointer": pointer_fields(self),
                    }),
                )));
            }
        }
        let Some(space) = self.pointer_topology.output(output) else {
            return Ok(Err(VmPortalReply::new(
                VmPortalOutcome::Refused,
                format!(
                    "Output {output} is not visible in this {} guest, so the pointer was not moved.",
                    self.profile.wire()
                ),
                json!({
                    "output": output,
                    "visible_outputs": self.pointer_topology.outputs.iter().map(|space| space.output).collect::<Vec<_>>(),
                    "pointer": pointer_fields(self),
                }),
            )));
        };
        if x >= space.snapshot.width || y >= space.snapshot.height {
            return Ok(Err(VmPortalReply::new(
                VmPortalOutcome::Refused,
                format!(
                    "({x}, {y}) is outside output {output}'s {}x{} snapshot grid. \
                     Coordinates are refused rather than clamped, so nothing was moved.",
                    space.snapshot.width, space.snapshot.height
                ),
                json!({
                    "output": output,
                    "pointer_space": self.pointer_topology.fields(output),
                    "pointer": pointer_fields(self),
                }),
            )));
        }
        Ok(Ok(PointerLocation { output, x, y }))
    }

    pub(in super::super) fn snapshot_reply(
        &mut self,
        output: u32,
        summary: String,
        extra: Value,
    ) -> Result<VmPortalReply> {
        if self.desktop_ready {
            self.refresh_pointer_topology()
                .context("confirm the visible-output mapping before taking a snapshot")?;
        }
        let (width, height, png) = self.screen(output)?;
        let pointer_space = self
            .pointer_topology
            .fields(output)
            .with_context(|| format!("output {output} has no pointer mapping"))?;
        let space = self
            .pointer_topology
            .output(output)
            .context("the snapshot output has no pointer mapping")?;
        ensure!(
            (width, height) == (space.snapshot.width, space.snapshot.height),
            "output {output} produced a {width}x{height} snapshot after advertising a {}x{} grid",
            space.snapshot.width,
            space.snapshot.height
        );
        let mut data = json!({
            "output": output,
            "viewport": {"width": width, "height": height},
            "pointer_space": pointer_space,
            "pointer": pointer_fields(self),
            "image": {"format": "png", "bytes": png.len()},
        });
        if let (Some(object), Some(extra)) = (data.as_object_mut(), extra.as_object()) {
            for (key, value) in extra {
                object.insert(key.clone(), value.clone());
            }
        }
        Ok(VmPortalReply::new(VmPortalOutcome::Ok, summary, data).with_image(base64(&png)))
    }

    pub(in super::super) fn move_pointer(
        &mut self,
        output: u32,
        x: u32,
        y: u32,
        duration_ms: Option<u64>,
        steps: Option<u32>,
        stop: &VmRequestStop<'_>,
    ) -> Result<VmPortalReply> {
        let target = match self.pointer_target(output, x, y)? {
            Ok(target) => target,
            Err(refusal) => return Ok(refusal),
        };
        stop.ensure_running("before pointer movement")?;
        let from = self.pointer;
        // Compositor ignores absolute moves while pointer-locked; convert to relative motion
        // instead.
        if self.pointer_held {
            return self.push_pointer_towards(target, duration_ms, steps, stop);
        }
        let duration = duration_ms.unwrap_or(0);
        let steps = steps.unwrap_or_else(|| u32::try_from(duration / 25).unwrap_or(1).clamp(1, 64));
        let actual_steps = if duration == 0 || steps <= 1 || from.is_none() {
            1
        } else {
            steps
        };
        let started = seeddesk_core::clock::measurement();
        if actual_steps == 1 {
            stop.ensure_running("before pointer movement")?;
            self.place_pointer(target)?;
        } else {
            let from_axes = self
                .pointer_topology
                .axes(from.context("the pointer has no starting position")?)?;
            let target_axes = self.pointer_topology.axes(target)?;
            let interval = Duration::from_millis(duration / u64::from(actual_steps));
            for step in 1..=actual_steps {
                stop.ensure_running("during pointer movement")?;
                let next_x = interpolate_axis(from_axes.0, target_axes.0, step, actual_steps);
                let next_y = interpolate_axis(from_axes.1, target_axes.1, step, actual_steps);
                // Once any step is sent, the old position no longer describes
                // the pointer. Only a complete move can name the destination.
                self.pointer = None;
                self.send_pointer_axes(next_x, next_y)?;
                stop.ensure_running("during pointer movement")?;
                if step < actual_steps {
                    interruptible_input_wait(interval, Some(stop))?;
                }
            }
            self.pointer = Some(target);
        }
        let elapsed = seeddesk_core::clock::measured_since(started);
        let held_buttons = self
            .held_buttons
            .iter()
            .map(|button| button.wire())
            .collect::<Vec<_>>();
        Ok(VmPortalReply::new(
            VmPortalOutcome::Ok,
            format!(
                "The pointer moved to output {output} at ({x}, {y}) without changing its held buttons. \
                 Real motion events were sent, so hovering and any held-button drag had the chance \
                 to react. Use wait_and_snapshot to let a hover delay or tooltip settle."
            ),
            json!({
                "pointer": pointer_fields(self),
                "moved": {
                    "from": from.map(|location| json!({"output": location.output, "x": location.x, "y": location.y})),
                    "to": {"output": output, "x": x, "y": y},
                    "steps": actual_steps,
                    "requested_duration_ms": duration,
                    "elapsed_ms": u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX),
                    "buttons_pressed": !held_buttons.is_empty(),
                    "held_buttons": held_buttons,
                },
            }),
        ))
    }

    /// Send the movement that would carry the pointer to `target`, for a
    /// pointer a program is holding still.
    pub(in super::super) fn push_pointer_towards(
        &mut self,
        target: PointerLocation,
        duration_ms: Option<u64>,
        steps: Option<u32>,
        stop: &VmRequestStop<'_>,
    ) -> Result<VmPortalReply> {
        let Some(from) = self.pointer else {
            return Ok(VmPortalReply::new(
                VmPortalOutcome::Refused,
                "A program in the guest is holding the pointer, and where the pointer stands is \
                 not known here, so the movement that would reach that place cannot be worked \
                 out. Nothing was sent. State the movement itself with move_mouse_by.",
                json!({
                    "pointer": pointer_fields(self),
                    "pointer_held": true,
                }),
            ));
        };
        let (from_x, from_y) = self.pointer_topology.guest_point(from)?;
        let (to_x, to_y) = self.pointer_topology.guest_point(target)?;
        let dx = i32::try_from(to_x - from_x).unwrap_or(0);
        let dy = i32::try_from(to_y - from_y).unwrap_or(0);
        // The caller already confirmed the mapping and what holds the pointer
        // on the way to deciding the target, so this does not ask again.
        self.send_pointer_movement(dx, dy, duration_ms, steps, stop)
    }

    /// State a movement of the hand, whatever the pointer does with it.
    pub(in super::super) fn move_pointer_by(
        &mut self,
        dx: i32,
        dy: i32,
        duration_ms: Option<u64>,
        steps: Option<u32>,
        stop: &VmRequestStop<'_>,
    ) -> Result<VmPortalReply> {
        if self.desktop_ready {
            if let Err(error) = self.refresh_pointer_topology() {
                return Ok(VmPortalReply::new(
                    VmPortalOutcome::Refused,
                    "The desktop could not be asked what is holding the pointer, so no movement \
                     was sent.",
                    json!({
                        "detail": bounded(&without_host_paths(&format!("{error:#}")), 512),
                        "pointer": pointer_fields(self),
                    }),
                ));
            }
        }
        self.send_pointer_movement(dx, dy, duration_ms, steps, stop)
    }

    /// Hand one movement to the relative device, against a mapping and a
    /// holder the caller has already confirmed.
    pub(in super::super) fn send_pointer_movement(
        &mut self,
        dx: i32,
        dy: i32,
        duration_ms: Option<u64>,
        steps: Option<u32>,
        stop: &VmRequestStop<'_>,
    ) -> Result<VmPortalReply> {
        stop.ensure_running("before pointer movement")?;
        if !self.relative_pointer_available {
            return Ok(VmPortalReply::new(
                VmPortalOutcome::Refused,
                "This guest has no relative pointing device, so a movement of the hand cannot be \
                 sent to it. Nothing was sent. Use move_mouse to place the pointer instead.",
                json!({
                    "device": "relative_pointer",
                    "available": false,
                    "profile": self.profile.wire(),
                    "pointer": pointer_fields(self),
                }),
            ));
        }
        let held = self.pointer_held;
        let standing = self.pointer;
        let duration = duration_ms.unwrap_or(0);
        let requested = steps.unwrap_or_else(|| {
            u32::try_from(duration / 25)
                .unwrap_or(1)
                .clamp(1, MAX_MOVE_STEPS)
        });
        let actual_steps = if duration == 0 || requested <= 1 {
            1
        } else {
            requested
        };
        // Clear cached pointer before relative move (guest accel makes final pos unknown); held
        // pointers stay stationary.
        if !held {
            self.pointer = None;
        }
        let started = seeddesk_core::clock::measurement();
        let interval = Duration::from_millis(duration / u64::from(actual_steps));
        // Each step is the difference between two points on the whole
        // movement rather than a share of it, so the parts add up to exactly
        // what was asked for however the division rounds.
        let (mut sent_x, mut sent_y) = (0_i32, 0_i32);
        for step in 1..=actual_steps {
            stop.ensure_running("during pointer movement")?;
            let next_x = divide_motion(dx, step, actual_steps);
            let next_y = divide_motion(dy, step, actual_steps);
            self.send_pointer_motion(next_x - sent_x, next_y - sent_y)?;
            stop.ensure_running("during pointer movement")?;
            sent_x = next_x;
            sent_y = next_y;
            if step < actual_steps {
                interruptible_input_wait(interval, Some(stop))?;
            }
        }
        let elapsed = seeddesk_core::clock::measured_since(started);
        let held_buttons = self
            .held_buttons
            .iter()
            .map(|button| button.wire())
            .collect::<Vec<_>>();
        let summary = if held {
            match standing {
                Some(location) => format!(
                    "A program in the guest is holding the pointer, so it did not move; it still \
                     stands on output {} at ({}, {}). The hand's movement of ({dx}, {dy}) was sent \
                     to the guest's relative pointing device, which is what a program holding the \
                     pointer reads.",
                    location.output, location.x, location.y
                ),
                None => format!(
                    "A program in the guest is holding the pointer, so it did not move. The hand's \
                     movement of ({dx}, {dy}) was sent to the guest's relative pointing device, \
                     which is what a program holding the pointer reads."
                ),
            }
        } else {
            format!(
                "The hand's movement of ({dx}, {dy}) was sent to the guest's relative pointing \
                 device. Nothing is holding the pointer, so it travelled — by the guest's own \
                 pointer speed rather than by that exact distance, so where it now stands is no \
                 longer known here. Use move_mouse to place it somewhere known again."
            )
        };
        Ok(VmPortalReply::new(
            VmPortalOutcome::Ok,
            summary,
            json!({
                "pointer": pointer_fields(self),
                "pointer_held": held,
                "moved_by": {
                    "dx": dx,
                    "dy": dy,
                    "steps": actual_steps,
                    "requested_duration_ms": duration,
                    "elapsed_ms": u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX),
                    "buttons_pressed": !held_buttons.is_empty(),
                    "held_buttons": held_buttons,
                    "device": "relative_pointer",
                },
            }),
        ))
    }
}

pub(in super::super) fn divide_motion(total: i32, step: u32, steps: u32) -> i32 {
    debug_assert!(step <= steps && steps > 0);
    i32::try_from(i64::from(total) * i64::from(step) / i64::from(steps)).unwrap_or(total)
}

pub(in super::super) fn interpolate_axis(from: u64, to: u64, step: u32, steps: u32) -> u64 {
    debug_assert!(step <= steps && steps > 0);
    let before = u128::from(steps - step);
    let after = u128::from(step);
    u64::try_from((u128::from(from) * before + u128::from(to) * after) / u128::from(steps))
        .unwrap_or(to)
}
pub(in super::super) fn click(
    guest: &mut Guest,
    output: Option<u32>,
    x: Option<u32>,
    y: Option<u32>,
    button: VmPointerButton,
    count: u32,
    stop: &VmRequestStop<'_>,
) -> Result<VmPortalReply> {
    if guest.held_buttons.contains(&button) {
        return Ok(VmPortalReply::new(
            VmPortalOutcome::Refused,
            format!(
                "The {} button is already held. Release it before asking for a complete click.",
                button.wire()
            ),
            json!({"pointer": pointer_fields(guest)}),
        ));
    }
    let moved = if let (Some(x), Some(y)) = (x, y) {
        let target = match guest.pointer_target(output.unwrap_or(0), x, y)? {
            Ok(target) => target,
            Err(refusal) => return Ok(refusal),
        };
        guest.place_pointer(target)?;
        // A press that lands the instant the pointer arrives can beat the
        // enter event a control needs to arm itself.
        interruptible_input_wait(Duration::from_millis(60), Some(stop))?;
        true
    } else {
        false
    };
    let mut delivery = InputDelivery::default();
    let cancellation = InputCancellation::Request(*stop);
    for press in 0..count {
        guest.acknowledge_button_state(button, false, cancellation, &mut delivery)?;
        let gesture = guest
            .acknowledge_button_state(button, true, cancellation, &mut delivery)
            .and_then(|()| {
                interruptible_input_wait(Duration::from_millis(30), Some(stop))
                    .map_err(|error| delivery.cancelled(error))
            });
        let release =
            guest.acknowledge_button_state(button, false, InputCancellation::None, &mut delivery);
        match (gesture, release) {
            (Err(error), _) | (Ok(()), Err(error)) => return Err(error),
            (Ok(()), Ok(())) => {}
        }
        if press + 1 < count {
            // Inside the interval a double click is measured by.
            interruptible_input_wait(Duration::from_millis(60), Some(stop))
                .map_err(|error| delivery.cancelled(error))?;
        }
    }
    Ok(VmPortalReply::new(
        VmPortalOutcome::Ok,
        format!("Pressed the {} button {count} time(s).", button.wire()),
        json!({
            "pointer": pointer_fields(guest),
            "clicked": {"button": button.wire(), "count": count, "moved_first": moved},
            "input_delivery": delivery.fields(),
        }),
    ))
}

pub(in super::super) fn scroll(
    guest: &mut Guest,
    output: Option<u32>,
    x: Option<u32>,
    y: Option<u32>,
    horizontal: i32,
    vertical: i32,
    stop: &VmRequestStop<'_>,
) -> Result<VmPortalReply> {
    let moved = if let (Some(x), Some(y)) = (x, y) {
        let target = match guest.pointer_target(output.unwrap_or(0), x, y)? {
            Ok(target) => target,
            Err(refusal) => return Ok(refusal),
        };
        guest.place_pointer(target)?;
        // Let the destination receive its pointer enter before its first axis
        // event, just as a click does before its first button event.
        interruptible_input_wait(Duration::from_millis(60), Some(stop))?;
        true
    } else {
        false
    };
    let mut sent = 0_u32;
    let total = horizontal.unsigned_abs() + vertical.unsigned_abs();
    let mut delivery = InputDelivery::default();
    let mut send = |button: &'static str, horizontal_axis: bool, count: u32| -> Result<()> {
        for _ in 0..count {
            guest.acknowledge_wheel_action(
                button,
                horizontal_axis,
                InputCancellation::Request(*stop),
                &mut delivery,
            )?;
            sent += 1;
            if sent < total {
                interruptible_input_wait(Duration::from_millis(20), Some(stop))
                    .map_err(|error| delivery.cancelled(error))?;
            }
        }
        Ok(())
    };
    send(
        if vertical < 0 {
            "wheel-up"
        } else {
            "wheel-down"
        },
        false,
        vertical.unsigned_abs(),
    )?;
    send(
        if horizontal < 0 {
            "wheel-left"
        } else {
            "wheel-right"
        },
        true,
        horizontal.unsigned_abs(),
    )?;
    Ok(VmPortalReply::new(
        VmPortalOutcome::Ok,
        format!("Scrolled horizontal={horizontal}, vertical={vertical}."),
        json!({
            "pointer": pointer_fields(guest),
            "scrolled": {
                "horizontal": horizontal,
                "vertical": vertical,
                "moved_first": moved,
            },
            "input_delivery": delivery.fields(),
        }),
    ))
}
pub(in super::super) fn pointer_button(
    guest: &mut Guest,
    button: VmPointerButton,
    pressed: bool,
    stop: &VmRequestStop<'_>,
) -> Result<VmPortalReply> {
    let already = guest.held_buttons.contains(&button);
    let mut delivery = InputDelivery::default();
    if already != pressed {
        if pressed {
            guest.acknowledge_button_state(
                button,
                false,
                InputCancellation::Request(*stop),
                &mut delivery,
            )?;
        }
        guest.acknowledge_button_state(
            button,
            pressed,
            if pressed {
                InputCancellation::Request(*stop)
            } else {
                InputCancellation::None
            },
            &mut delivery,
        )?;
    }
    Ok(VmPortalReply::new(
        VmPortalOutcome::Ok,
        format!(
            "The {} pointer button is now {}.",
            button.wire(),
            if pressed { "held" } else { "released" }
        ),
        json!({
            "button": button.wire(),
            "pressed": pressed,
            "changed": already != pressed,
            "pointer": pointer_fields(guest),
            "input_delivery": delivery.fields(),
        }),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests_prelude::test_budget;
    use crate::{vm_bridge::VmPortalOutcome, vm_lease::VmAuthority};

    use crate::vm_controller::display::PointerLocation;
    use crate::vm_controller::display::POINTER_DEVICE_DISPLAY;
    use crate::vm_controller::display::POINTER_DEVICE_HEAD;
    use serde_json::{json, Value};
    use std::{
        io::{BufRead, BufReader, Write},
        os::unix::net::UnixListener,
        time::Duration,
    };

    use crate::vm_controller::guest::test_support::pointer_guest;
    use crate::vm_controller::guest::test_support::qmp_recorder;
    use crate::vm_controller::guest::test_support::qmp_test_directory;
    use crate::vm_controller::input::input_delivery_failure;
    use crate::vm_controller::input::InputStateObserver;
    use crate::vm_controller::request::VmRequestStop;

    fn running_stop<'a>(lease: &'a std::sync::atomic::AtomicBool) -> VmRequestStop<'a> {
        VmRequestStop {
            lease,
            call: None,
            deadline: None,
        }
    }

    #[test]
    fn paced_motion_stops_at_the_first_acknowledged_step_after_lab_revocation() {
        use std::os::unix::net::UnixStream;
        use std::sync::{
            atomic::{AtomicBool, Ordering},
            Arc,
        };
        seeddesk_test_seal::seal_test!();
        for (absolute, held) in [(true, false), (false, false), (false, true), (true, true)] {
            let temporary = qmp_test_directory();
            let qmp_path = temporary.path().join("qmp.sock");
            let listener = UnixListener::bind(&qmp_path).unwrap();
            let lease = Arc::new(AtomicBool::new(false));
            let peer_lease = Arc::clone(&lease);
            let server = std::thread::spawn(move || {
                let mut requests = Vec::new();
                loop {
                    let (mut stream, _) = listener.accept().unwrap();
                    writeln!(stream, "{}", json!({"QMP": {}})).unwrap();
                    let mut reader = BufReader::new(stream.try_clone().unwrap());
                    let mut line = String::new();
                    reader.read_line(&mut line).unwrap();
                    if line == "done\n" {
                        return requests;
                    }
                    writeln!(stream, "{}", json!({"return": {}})).unwrap();
                    line.clear();
                    reader.read_line(&mut line).unwrap();
                    requests.push(serde_json::from_str::<Value>(&line).unwrap());
                    // The acknowledgement cannot reach the caller until the
                    // authority has ended, so scheduling cannot change the result.
                    peer_lease.store(true, Ordering::Release);
                    writeln!(stream, "{}", json!({"return": {}})).unwrap();
                }
            });
            let mut guest = pointer_guest(
                temporary.path(),
                qmp_path.clone(),
                VmAuthority {
                    epoch: 1,
                    incarnation: 6,
                },
                held,
            );
            guest.held_buttons.insert(VmPointerButton::Left);
            let origin = guest.pointer;
            let stop = running_stop(&lease);
            // A positive duration selects pacing; zero-length intervals make
            // this a check of the event boundary, with no wait on wall time.
            let result = if absolute {
                guest.move_pointer(0, 740, 500, Some(1), Some(4), &stop)
            } else {
                guest.move_pointer_by(100, 100, Some(1), Some(4), &stop)
            };
            let mut finished = UnixStream::connect(&qmp_path).unwrap();
            finished.write_all(b"done\n").unwrap();
            let requests = server.join().unwrap();
            let _ = guest.process.kill();
            let _ = guest.process.wait();
            let error = result.unwrap_err();
            assert!(
                format!("{error:#}").contains("the VM call was cancelled"),
                "{error:#}"
            );
            assert_eq!(
                requests.len(),
                1,
                "revocation must prevent every later motion event"
            );
            assert_eq!(requests[0]["execute"], "input-send-event");
            assert_eq!(guest.pointer, if held { origin } else { None });
        }
    }

    #[test]
    fn a_movement_is_divided_without_losing_or_inventing_any_of_itself() {
        for total in [-97_i32, -1, 0, 1, 100, 8_192] {
            for steps in [1_u32, 3, 7, 64] {
                let mut sent = 0;
                let mut previous = 0;
                for step in 1..=steps {
                    let next = divide_motion(total, step, steps);
                    sent += next - previous;
                    previous = next;
                }
                assert_eq!(sent, total, "{total} in {steps} steps");
            }
        }
    }

    #[test]
    fn interpolation_reaches_both_axes_exactly() {
        assert_eq!(interpolate_axis(10, 100, 0, 10), 10);
        assert_eq!(interpolate_axis(10, 100, 10, 10), 100);
        assert_eq!(interpolate_axis(100, 10, 10, 10), 10);
        assert_eq!(interpolate_axis(0, 10, 5, 10), 5);
    }

    #[test]
    fn click_and_held_button_calls_acknowledge_each_state_separately() {
        let temporary = qmp_test_directory();
        let qmp_path = temporary.path().join("qmp.sock");
        let listener = UnixListener::bind(&qmp_path).unwrap();
        let (qmp_server, requests) = qmp_recorder(listener, 6);
        let authority = VmAuthority {
            epoch: 4,
            incarnation: 1,
        };
        let mut guest = pointer_guest(temporary.path(), qmp_path, authority, false);
        let lease = std::sync::atomic::AtomicBool::new(false);
        let stop = running_stop(&lease);

        let clicked = click(
            &mut guest,
            None,
            None,
            None,
            VmPointerButton::Left,
            1,
            &stop,
        )
        .unwrap();
        assert_eq!(
            clicked.data["input_delivery"]["guest_observation"]["boundaries_observed"],
            json!(3)
        );
        let held = pointer_button(&mut guest, VmPointerButton::Right, true, &stop).unwrap();
        assert_eq!(held.data["pointer"]["held_buttons"], json!(["right"]));
        let released = pointer_button(&mut guest, VmPointerButton::Right, false, &stop).unwrap();
        assert_eq!(
            released.data["input_delivery"]["guest_observation"]["releases_observed"],
            json!(1)
        );
        assert!(guest.held_buttons.is_empty());

        let transitions = (0..6)
            .map(|_| {
                let request = requests
                    .recv_timeout(test_budget(Duration::from_secs(1)))
                    .unwrap();
                assert_eq!(request["execute"], json!("input-send-event"));
                let event = &request["arguments"]["events"][0]["data"];
                (
                    event["button"].as_str().unwrap().to_owned(),
                    event["down"].as_bool().unwrap(),
                )
            })
            .collect::<Vec<_>>();
        assert_eq!(
            transitions,
            vec![
                ("left".to_owned(), false),
                ("left".to_owned(), true),
                ("left".to_owned(), false),
                ("right".to_owned(), false),
                ("right".to_owned(), true),
                ("right".to_owned(), false),
            ]
        );

        qmp_server.join().unwrap();
        let _ = guest.process.kill();
        let _ = guest.process.wait();
    }

    #[test]
    fn a_button_press_stays_down_until_the_guest_observes_it() {
        let temporary = qmp_test_directory();
        let qmp_path = temporary.path().join("qmp.sock");
        let listener = UnixListener::bind(&qmp_path).unwrap();
        let (qmp_server, requests) = qmp_recorder(listener, 3);
        let authority = VmAuthority {
            epoch: 4,
            incarnation: 4,
        };
        let mut guest = pointer_guest(temporary.path(), qmp_path, authority, false);
        let (observer_reader, mut observer_writer) =
            std::os::unix::net::UnixStream::pair().unwrap();
        guest.input_state_observer =
            Some(InputStateObserver::from_stream(observer_reader).unwrap());
        let (observed_sender, observed) = crate::events::mpsc::sync_channel(0);

        let observer = std::thread::spawn(move || {
            let initial_release = requests
                .recv_timeout(test_budget(Duration::from_secs(1)))
                .unwrap();
            assert_eq!(
                initial_release["arguments"]["events"][0]["data"]["down"],
                json!(false)
            );
            writeln!(
                observer_writer,
                r#"{{"code":272,"available":true,"held":false}}"#
            )
            .unwrap();

            let down = requests
                .recv_timeout(test_budget(Duration::from_secs(1)))
                .unwrap();
            assert_eq!(down["arguments"]["events"][0]["data"]["down"], json!(true));
            assert!(
                requests.recv_timeout(Duration::from_millis(250)).is_err(),
                "QEMU must receive neither a duplicate down nor release while Linux has not observed the button press"
            );
            writeln!(
                observer_writer,
                r#"{{"code":272,"available":true,"held":true}}"#
            )
            .unwrap();

            let release = requests
                .recv_timeout(test_budget(Duration::from_secs(1)))
                .unwrap();
            assert_eq!(
                release["arguments"]["events"][0]["data"]["down"],
                json!(false)
            );
            writeln!(
                observer_writer,
                r#"{{"code":272,"available":true,"held":false}}"#
            )
            .unwrap();
            observed
                .recv_timeout(test_budget(Duration::from_secs(1)))
                .unwrap();
        });

        let lease = std::sync::atomic::AtomicBool::new(false);
        let reply = click(
            &mut guest,
            None,
            None,
            None,
            VmPointerButton::Left,
            1,
            &running_stop(&lease),
        )
        .unwrap();
        assert_eq!(
            reply.data["input_delivery"]["guest_observation"]["boundaries_observed"],
            json!(3)
        );
        assert!(guest.held_buttons.is_empty());

        observed_sender.send(()).unwrap();
        observer.join().unwrap();
        qmp_server.join().unwrap();
        let _ = guest.process.kill();
        let _ = guest.process.wait();
    }

    #[test]
    fn wheel_delivery_is_observed_before_its_separate_transport_release() {
        let temporary = qmp_test_directory();
        let qmp_path = temporary.path().join("qmp.sock");
        let listener = UnixListener::bind(&qmp_path).unwrap();
        let (qmp_server, requests) = qmp_recorder(listener, 3);
        let authority = VmAuthority {
            epoch: 4,
            incarnation: 2,
        };
        let mut guest = pointer_guest(temporary.path(), qmp_path, authority, false);
        let (observer_reader, mut observer_writer) =
            std::os::unix::net::UnixStream::pair().unwrap();
        writeln!(
            observer_writer,
            r#"{{"code":8,"available":true,"sequence":0,"value":0}}"#
        )
        .unwrap();
        guest.input_state_observer =
            Some(InputStateObserver::from_stream(observer_reader).unwrap());
        let observer = std::thread::spawn(move || {
            let initial_release = requests
                .recv_timeout(test_budget(Duration::from_secs(1)))
                .unwrap();
            assert_eq!(
                initial_release["arguments"]["events"],
                json!([{"type": "btn", "data": {
                    "down": false,
                    "button": "wheel-up",
                }}])
            );
            let down = requests
                .recv_timeout(test_budget(Duration::from_secs(1)))
                .unwrap();
            assert_eq!(
                down["arguments"]["events"],
                json!([{"type": "btn", "data": {
                    "down": true,
                    "button": "wheel-up",
                }}])
            );
            assert!(
                requests.recv_timeout(Duration::from_millis(75)).is_err(),
                "QEMU must not receive wheel release before Linux reports the relative event"
            );
            writeln!(
                observer_writer,
                r#"{{"code":8,"available":true,"sequence":1,"value":-1}}"#
            )
            .unwrap();
            let release = requests
                .recv_timeout(test_budget(Duration::from_secs(1)))
                .unwrap();
            assert_eq!(
                release["arguments"]["events"],
                json!([{"type": "btn", "data": {
                    "down": false,
                    "button": "wheel-up",
                }}])
            );
        });
        let lease = std::sync::atomic::AtomicBool::new(false);
        let reply = scroll(&mut guest, None, None, None, 0, -1, &running_stop(&lease)).unwrap();
        assert_eq!(
            reply.data["input_delivery"]["transport"]["operations_accepted"],
            json!(3)
        );
        assert_eq!(
            reply.data["input_delivery"]["transport"]["release_operations_accepted"],
            json!(2)
        );
        assert_eq!(
            reply.data["input_delivery"]["guest_observation"]["boundaries_observed"],
            json!(1)
        );
        assert_eq!(
            reply.data["input_delivery"]["guest_observation"]["releases_observed"],
            json!(0),
            "relative wheel events have no persistent evdev release level"
        );
        assert!(guest.held_wheels.is_empty());

        observer.join().unwrap();
        qmp_server.join().unwrap();
        let _ = guest.process.kill();
        let _ = guest.process.wait();
    }

    #[test]
    fn cancellation_after_a_pointer_down_still_acknowledges_release() {
        use std::sync::atomic::{AtomicBool, Ordering};
        use std::sync::Arc;

        let temporary = qmp_test_directory();
        let qmp_path = temporary.path().join("qmp.sock");
        let listener = UnixListener::bind(&qmp_path).unwrap();
        let cancellation = Arc::new(AtomicBool::new(false));
        let cancel_after_down = Arc::clone(&cancellation);
        let qmp_server = std::thread::spawn(move || {
            for (exchange, expected) in [false, true, false].into_iter().enumerate() {
                let (mut stream, _) = listener.accept().unwrap();
                writeln!(stream, "{}", json!({"QMP": {}})).unwrap();
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                writeln!(stream, "{}", json!({"return": {}})).unwrap();
                line.clear();
                reader.read_line(&mut line).unwrap();
                let request: Value = serde_json::from_str(&line).unwrap();
                assert_eq!(
                    request["arguments"]["events"][0]["data"]["down"],
                    json!(expected)
                );
                if exchange == 1 {
                    // Cancel after QEMU has accepted down but before the
                    // controller can treat that transport reply as delivery.
                    cancel_after_down.store(true, Ordering::Release);
                }
                writeln!(stream, "{}", json!({"return": {}})).unwrap();
            }
        });
        let authority = VmAuthority {
            epoch: 4,
            incarnation: 3,
        };
        let mut guest = pointer_guest(temporary.path(), qmp_path, authority, false);
        let lease = AtomicBool::new(false);
        let stop = VmRequestStop {
            deadline: None,
            lease: &lease,
            call: Some(cancellation.as_ref()),
        };
        let error = click(
            &mut guest,
            None,
            None,
            None,
            VmPointerButton::Left,
            1,
            &stop,
        )
        .unwrap_err();
        let delivery = input_delivery_failure(&error).unwrap();
        assert_eq!(delivery["transport"]["accepted"], json!(true));
        assert_eq!(delivery["guest_observation"]["observed"], json!(false));
        assert!(guest.held_buttons.is_empty());

        qmp_server.join().unwrap();
        let _ = guest.process.kill();
        let _ = guest.process.wait();
    }

    #[test]
    fn a_movement_of_the_hand_names_the_declared_relative_device() {
        let temporary = qmp_test_directory();
        let qmp_path = temporary.path().join("qmp.sock");
        let listener = UnixListener::bind(&qmp_path).unwrap();
        let (qmp_server, requests) = qmp_recorder(listener, 1);
        let authority = VmAuthority {
            epoch: 1,
            incarnation: 1,
        };
        let mut guest = pointer_guest(temporary.path(), qmp_path, authority, false);

        let lease = std::sync::atomic::AtomicBool::new(false);
        let stop = running_stop(&lease);
        let reply = guest.move_pointer_by(37, -11, None, None, &stop).unwrap();
        assert_eq!(reply.outcome, VmPortalOutcome::Ok, "{reply:?}");
        let request = requests
            .recv_timeout(test_budget(Duration::from_secs(1)))
            .unwrap();
        assert_eq!(request["execute"], json!("input-send-event"));
        assert_eq!(
            request["arguments"]["device"],
            json!(POINTER_DEVICE_DISPLAY),
            "an unaddressed movement reaches whichever device the emulator has first"
        );
        assert_eq!(request["arguments"]["head"], json!(POINTER_DEVICE_HEAD));
        assert_eq!(
            request["arguments"]["events"],
            json!([
                {"type": "rel", "data": {"axis": "x", "value": 37}},
                {"type": "rel", "data": {"axis": "y", "value": -11}},
            ]),
            "both axes belong to one movement"
        );
        assert_eq!(reply.data["moved_by"]["dx"], json!(37));
        assert_eq!(reply.data["moved_by"]["dy"], json!(-11));
        assert_eq!(reply.data["pointer_held"], json!(false));
        // Nothing held it, so it really travelled — by the guest's own pointer
        // speed rather than by 37 and -11, which is a distance this side does
        // not know and must not report a position from.
        assert_eq!(reply.data["pointer"]["x"], Value::Null);
        assert_eq!(reply.data["pointer"]["output"], Value::Null);
        assert!(guest.pointer.is_none());

        qmp_server.join().unwrap();
        let _ = guest.process.kill();
        let _ = guest.process.wait();
    }

    #[test]
    fn a_commanded_position_becomes_a_movement_while_a_program_holds_the_pointer() {
        // The desktop refuses absolute moves on a held pointer, so an absolute target must be sent
        // as relative distance; otherwise nothing moves and the reply would name a false location.
        let temporary = qmp_test_directory();
        let qmp_path = temporary.path().join("qmp.sock");
        let listener = UnixListener::bind(&qmp_path).unwrap();
        let (qmp_server, requests) = qmp_recorder(listener, 1);
        let authority = VmAuthority {
            epoch: 1,
            incarnation: 2,
        };
        let mut guest = pointer_guest(temporary.path(), qmp_path, authority, true);

        let lease = std::sync::atomic::AtomicBool::new(false);
        let stop = running_stop(&lease);
        let reply = guest.move_pointer(0, 740, 500, None, None, &stop).unwrap();
        assert_eq!(reply.outcome, VmPortalOutcome::Ok, "{reply:?}");
        let request = requests
            .recv_timeout(test_budget(Duration::from_secs(1)))
            .unwrap();
        assert_eq!(
            request["arguments"]["device"],
            json!(POINTER_DEVICE_DISPLAY)
        );
        assert_eq!(
            request["arguments"]["events"],
            json!([
                {"type": "rel", "data": {"axis": "x", "value": 100}},
                {"type": "rel", "data": {"axis": "y", "value": 100}},
            ]),
            "the movement is the distance from where the pointer stands to where it was asked to go"
        );
        assert_eq!(reply.data["pointer_held"], json!(true));
        assert_eq!(
            (
                reply.data["pointer"]["x"].clone(),
                reply.data["pointer"]["y"].clone()
            ),
            (json!(640), json!(400)),
            "a held pointer did not move, and the answer must say where it still stands"
        );
        assert_eq!(
            guest.pointer,
            Some(PointerLocation {
                output: 0,
                x: 640,
                y: 400
            })
        );

        qmp_server.join().unwrap();
        let _ = guest.process.kill();
        let _ = guest.process.wait();
    }

    #[test]
    fn a_held_pointer_whose_place_is_unknown_refuses_a_commanded_position() {
        let temporary = qmp_test_directory();
        let qmp_path = temporary.path().join("qmp.sock");
        let listener = UnixListener::bind(&qmp_path).unwrap();
        let (qmp_server, requests) = qmp_recorder(listener, 0);
        let authority = VmAuthority {
            epoch: 1,
            incarnation: 3,
        };
        let mut guest = pointer_guest(temporary.path(), qmp_path, authority, true);
        guest.pointer = None;

        let lease = std::sync::atomic::AtomicBool::new(false);
        let stop = running_stop(&lease);
        let reply = guest.move_pointer(0, 10, 10, None, None, &stop).unwrap();
        assert_eq!(reply.outcome, VmPortalOutcome::Refused, "{reply:?}");
        assert!(
            reply.summary.contains("move_mouse_by"),
            "a refusal names the call that can still be made: {}",
            reply.summary
        );
        assert!(
            requests.recv_timeout(Duration::from_millis(200)).is_err(),
            "a refused move sends nothing"
        );

        qmp_server.join().unwrap();
        let _ = guest.process.kill();
        let _ = guest.process.wait();
    }

    #[test]
    fn a_guest_with_no_relative_device_refuses_a_movement_rather_than_losing_it() {
        let temporary = qmp_test_directory();
        let qmp_path = temporary.path().join("qmp.sock");
        let listener = UnixListener::bind(&qmp_path).unwrap();
        let (qmp_server, requests) = qmp_recorder(listener, 0);
        let authority = VmAuthority {
            epoch: 1,
            incarnation: 4,
        };
        let mut guest = pointer_guest(temporary.path(), qmp_path, authority, false);
        guest.relative_pointer_available = false;

        let lease = std::sync::atomic::AtomicBool::new(false);
        let stop = running_stop(&lease);
        let reply = guest.move_pointer_by(10, 10, None, None, &stop).unwrap();
        assert_eq!(reply.outcome, VmPortalOutcome::Refused, "{reply:?}");
        assert_eq!(reply.data["available"], json!(false));
        assert!(
            requests.recv_timeout(Duration::from_millis(200)).is_err(),
            "a refused movement sends nothing"
        );
        assert!(
            guest.pointer.is_some(),
            "a movement that never left must not cost the pointer its known place"
        );

        qmp_server.join().unwrap();
        let _ = guest.process.kill();
        let _ = guest.process.wait();
    }

    #[test]
    fn a_movement_spread_over_time_adds_up_to_exactly_what_was_asked_for() {
        let temporary = qmp_test_directory();
        let qmp_path = temporary.path().join("qmp.sock");
        let listener = UnixListener::bind(&qmp_path).unwrap();
        let (qmp_server, requests) = qmp_recorder(listener, 4);
        let authority = VmAuthority {
            epoch: 1,
            incarnation: 5,
        };
        let mut guest = pointer_guest(temporary.path(), qmp_path, authority, true);

        let lease = std::sync::atomic::AtomicBool::new(false);
        let stop = running_stop(&lease);
        let reply = guest
            .move_pointer_by(-97, 43, Some(40), Some(4), &stop)
            .unwrap();
        assert_eq!(reply.outcome, VmPortalOutcome::Ok, "{reply:?}");
        assert_eq!(reply.data["moved_by"]["steps"], json!(4));
        let mut total = (0_i64, 0_i64);
        for _ in 0..4 {
            let request = requests
                .recv_timeout(test_budget(Duration::from_secs(1)))
                .unwrap();
            for event in request["arguments"]["events"].as_array().unwrap() {
                let value = event["data"]["value"].as_i64().unwrap();
                match event["data"]["axis"].as_str().unwrap() {
                    "x" => total.0 += value,
                    "y" => total.1 += value,
                    other => panic!("a movement named the {other} axis"),
                }
            }
        }
        assert_eq!(
            total,
            (-97, 43),
            "the parts of a spread-out movement have to be the whole of it"
        );

        qmp_server.join().unwrap();
        let _ = guest.process.kill();
        let _ = guest.process.wait();
    }
}
