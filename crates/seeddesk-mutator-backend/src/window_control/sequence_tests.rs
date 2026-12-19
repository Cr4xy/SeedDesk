//! Controlled exchanges exercise the actual provider-neutral sequence runner.

use super::*;
use seeddesk_core::window_access::{WindowInfo, WindowInputReadiness};
use std::cell::Cell;

#[test]
fn concurrent_sequences_are_refused_with_an_empty_completed_prefix() {
    let gateway = WindowGateway::default();
    let _active = gateway.operation.lock().unwrap();
    let answer = gateway.answer_control(&WindowControlRequest::Sequence(sequence()));
    assert_eq!(answer.outcome, VmPortalOutcome::Refused);
    assert_eq!(answer.data["completed_steps"], 0);
    assert_eq!(answer.data["delivery_unknown"], false);
    assert!(answer.summary.contains("busy"));
    assert!(answer.image_png_base64.is_none());
    let started = answer.data["gateway_timing"]["started_ns"]
        .as_u64()
        .unwrap();
    let finished = answer.data["gateway_timing"]["finished_ns"]
        .as_u64()
        .unwrap();
    assert!(finished >= started);

    let primitive = gateway.answer_control(&WindowControlRequest::Primitive(
        WindowOperation::Snapshot { window: 1 },
    ));
    assert_eq!(primitive.outcome, VmPortalOutcome::Refused);
    assert_eq!(primitive.data["delivery_unknown"], false);
    assert!(primitive.data["gateway_timing"]["started_ns"].is_u64());
    assert!(primitive.image_png_base64.is_none());
}

fn sequence() -> WindowSequence {
    WindowSequence {
        window: 1,
        geometry: WindowGeometry {
            epoch: 7,
            origin_x: -2,
            origin_y: 3,
            width: 640,
            height: 480,
            scale_percent: 100,
        },
        steps: vec![
            WindowStep::KeyChord {
                codes: vec![29, 38],
            },
            WindowStep::Text {
                text: "café".into(),
            },
            WindowStep::Click {
                x: 10,
                y: 20,
                button: 272,
            },
        ],
        observe_timeout_ms: 0,
        fault_checkpoint: None,
    }
}

fn reply(sequence: &WindowSequence, operation: &WindowOperation) -> WindowSessionReply {
    let delivery = match operation {
        WindowOperation::Input { events, .. } => Some((WindowInputUnit::Events, events.len())),
        WindowOperation::TypeText { text, .. } => {
            Some((WindowInputUnit::Characters, text.chars().count()))
        }
        _ => None,
    }
    .map(|(unit, requested)| WindowInputDelivery {
        unit,
        requested,
        completed: requested,
        complete: true,
    });
    let snapshot = matches!(operation, WindowOperation::Snapshot { .. });
    WindowSessionReply {
        state: WindowSessionStatus {
            phase: "active".into(),
            epoch: 7,
            windows: vec![WindowInfo {
                window: 1,
                title: String::new(),
                geometry: sequence.geometry,
                hidden: false,
                input_ready: true,
                input: WindowInputReadiness {
                    keyboard: true,
                    pointer: true,
                    text: true,
                },
            }],
            ..Default::default()
        },
        captured: snapshot.then_some(1),
        image_png_base64: snapshot.then(|| "pixels".into()),
        delivery,
        error: None,
        timing: None,
        app_call: None,
    }
}

fn run_uninterrupted(
    sequence: &WindowSequence,
    dispatch: impl FnMut(WindowOperation) -> Result<WindowSessionReply>,
) -> VmPortalReply {
    run_sequence(sequence, dispatch, || Ok(()))
}

fn run_stopping_after(sequence: &WindowSequence, stop_at_call: usize) -> (usize, VmPortalReply) {
    let stopped = Cell::new(false);
    let mut calls = 0;
    let answer = run_sequence(
        sequence,
        |operation| {
            calls += 1;
            if calls == stop_at_call {
                stopped.set(true);
            }
            Ok(reply(sequence, &operation))
        },
        || {
            ensure!(!stopped.get(), "stopped");
            Ok(())
        },
    );
    (calls, answer)
}

#[test]
fn mixed_steps_are_serial_balanced_and_return_one_final_image() {
    let sequence = sequence();
    let mut operations = Vec::new();
    let answer = run_uninterrupted(&sequence, |operation| {
        operations.push(operation.clone());
        Ok(reply(&sequence, &operation))
    });
    assert_eq!(answer.outcome, VmPortalOutcome::Ok);
    assert_eq!(answer.data["completed_steps"], 3);
    assert_eq!(answer.data["receipts"][1]["requested"], 4);
    assert_eq!(answer.data["observation"]["status"], "immediate");
    assert_eq!(answer.image_png_base64.as_deref(), Some("pixels"));
    assert_eq!(
        operations,
        vec![
            WindowOperation::Status,
            sequence.steps[0].operation(&sequence),
            WindowOperation::Status,
            sequence.steps[1].operation(&sequence),
            WindowOperation::Status,
            sequence.steps[2].operation(&sequence),
            WindowOperation::Snapshot { window: 1 }
        ]
    );
    let WindowOperation::Input { events, .. } = &operations[1] else {
        panic!()
    };
    assert_eq!(
        events,
        &vec![
            WindowInput::Key {
                code: 29,
                pressed: true
            },
            WindowInput::Key {
                code: 38,
                pressed: true
            },
            WindowInput::Key {
                code: 38,
                pressed: false
            },
            WindowInput::Key {
                code: 29,
                pressed: false
            }
        ]
    );
}

#[test]
fn invalid_later_step_refuses_before_any_dispatch() {
    let mut sequence = sequence();
    sequence.steps.push(WindowStep::Click {
        x: 640,
        y: 0,
        button: 272,
    });
    let answer = run_uninterrupted(&sequence, |_| panic!("invalid sequence reached broker"));
    assert_eq!(answer.outcome, VmPortalOutcome::Refused);
    assert_eq!(answer.data["completed_steps"], 0);
}

fn empty_observed_sequence(observe_timeout_ms: u64) -> WindowSequence {
    let mut seq = sequence();
    seq.steps.clear();
    seq.observe_timeout_ms = observe_timeout_ms;
    seq
}

fn run_with_fault_at(
    fault_call: usize,
    mut inject: impl FnMut(&mut WindowSessionReply) -> Result<()>,
) -> (usize, VmPortalReply) {
    let sequence = sequence();
    let mut calls = 0;
    let answer = run_uninterrupted(&sequence, |operation| {
        calls += 1;
        let mut reply = reply(&sequence, &operation);
        if calls == fault_call {
            inject(&mut reply)?;
        }
        Ok(reply)
    });
    (calls, answer)
}

#[test]
fn pause_resize_unready_and_held_input_stop_before_the_next_step() {
    for fault in ["pause", "width", "origin", "epoch", "readiness", "held"] {
        let (calls, answer) = run_with_fault_at(3, |reply| {
            match fault {
                "pause" => reply.state.phase = "paused".into(),
                "width" => reply.state.windows[0].geometry.width += 1,
                "origin" => reply.state.windows[0].geometry.origin_x += 1,
                "epoch" => reply.state.windows[0].geometry.epoch += 1,
                "readiness" => reply.state.windows[0].input.text = false,
                "held" => reply.state.held_keys.push(29),
                _ => unreachable!(),
            }
            Ok(())
        });
        assert_eq!(calls, 3, "{fault}");
        assert_eq!(answer.data["completed_steps"], 1, "{fault}");
        assert_eq!(answer.data["attempted_step"], 1, "{fault}");
        assert!(answer.image_png_base64.is_none());
    }
}

#[test]
fn partial_missing_and_lost_acknowledgements_never_replay_or_run_the_suffix() {
    for fault in ["partial", "missing", "lost"] {
        let (calls, answer) = run_with_fault_at(4, |reply| {
            match fault {
                "partial" => {
                    let delivery = reply.delivery.as_mut().unwrap();
                    delivery.completed = 2;
                    delivery.complete = false;
                }
                "missing" => reply.delivery = None,
                "lost" => return Err(anyhow::Error::new(WindowDeliveryUnknown)),
                _ => unreachable!(),
            }
            Ok(())
        });
        assert_eq!(calls, 4);
        assert_eq!(answer.outcome, VmPortalOutcome::Failed);
        assert_eq!(answer.data["completed_steps"], 1);
        assert_eq!(answer.data["attempted_step"], 1);
        assert_eq!(answer.data["delivery_unknown"], fault != "partial");
        assert!(answer.image_png_base64.is_none());
    }
}

#[test]
fn cancellation_after_dispatch_retains_the_confirmed_prefix() {
    let (calls, answer) = run_stopping_after(&sequence(), 2);
    assert_eq!(calls, 2);
    assert_eq!(answer.data["completed_steps"], 1);
    assert_eq!(answer.outcome, VmPortalOutcome::Failed);
}

#[test]
fn observation_reports_sampled_change_without_waiting_for_stillness() {
    let mut sequence = sequence();
    sequence.observe_timeout_ms = 500;
    let mut snapshots = 0;
    let answer = run_uninterrupted(&sequence, |operation| {
        let mut reply = reply(&sequence, &operation);
        if reply.captured.is_some() {
            snapshots += 1;
            reply.image_png_base64 = Some(format!("animated frame {snapshots}"));
        }
        Ok(reply)
    });
    assert_eq!(snapshots, 2);
    assert_eq!(answer.data["observation"]["status"], "changed");
    assert_eq!(answer.data["observation"]["changed"], true);
    assert_eq!(answer.image_png_base64.as_deref(), Some("animated frame 2"));
}

#[test]
fn observation_timeout_returns_explicit_unchanged_evidence_and_can_be_cancelled() {
    let sequence = empty_observed_sequence(1);
    let answer = run_uninterrupted(&sequence, |operation| Ok(reply(&sequence, &operation)));
    assert_eq!(answer.data["observation"]["status"], "timed_out");
    assert_eq!(answer.data["observation"]["changed"], false);
    assert_eq!(answer.data["observation"]["samples"], 1);
    assert_eq!(answer.image_png_base64.as_deref(), Some("pixels"));
    let (calls, answer) = run_stopping_after(&sequence, 1);
    assert_eq!(calls, 1);
    assert_eq!(answer.data["observation"]["status"], "interrupted");
    assert!(answer.image_png_base64.is_none());
}

#[test]
fn a_stale_geometry_sequence_refuses_before_input_or_capture_dispatch() {
    let current = sequence();
    let mut stale = current.clone();
    stale.geometry.width += 1;
    stale.steps = vec![WindowStep::Text {
        text: "must not arrive".into(),
    }];
    stale.observe_timeout_ms = 2_000;
    let mut operations = Vec::new();
    let answer = run_sequence_observed(
        &stale,
        |operation| {
            operations.push(operation.clone());
            Ok(reply(&current, &operation))
        },
        || Ok(()),
        |_, _| panic!("stale geometry reached observation admission"),
    );
    assert_refused_without_dispatch(&answer, &operations);
    assert!(answer.summary.contains("changed size or control changed"));
}

#[test]
fn a_paused_sequence_refuses_its_whole_mixed_suffix_before_dispatch() {
    let sequence = sequence();
    let mut operations = Vec::new();
    let answer = run_sequence_observed(
        &sequence,
        |operation| {
            operations.push(operation.clone());
            let mut reply = reply(&sequence, &operation);
            reply.state.phase = "paused".into();
            Ok(reply)
        },
        || Ok(()),
        |_, _| panic!("paused sequence reached observation admission"),
    );
    assert_refused_without_dispatch(&answer, &operations);
    assert!(answer.summary.contains("no longer active"));
}

#[track_caller]
fn assert_refused_without_dispatch(answer: &VmPortalReply, operations: &[WindowOperation]) {
    // Zero receipts could hide a sent request with a lost reply, so assert the exchange ledger
    // contains only Status (no mutation/snapshot); the mixed success test proves this shape
    // dispatches when valid.
    assert_eq!(operations, [WindowOperation::Status]);
    assert_eq!(answer.outcome, VmPortalOutcome::Refused);
    assert_eq!(answer.data["completed_steps"], 0);
    assert_eq!(answer.data["attempted_step"], 0);
    assert_eq!(answer.data["receipts"], json!([]));
    assert_eq!(answer.data["delivery"], Value::Null);
    assert_eq!(answer.data["delivery_unknown"], false);
    assert_eq!(answer.data["observation"]["status"], "interrupted");
    assert_eq!(answer.data["observation"]["samples"], 0);
    assert_eq!(answer.data["captured"], Value::Null);
    assert!(answer.image_png_base64.is_none());
}

#[test]
fn a_held_baseline_can_be_paused_before_the_observation_clock_admits_samples() {
    seeddesk_test_seal::seal_test!();
    let directory = tempfile::tempdir().unwrap();
    let clock = seeddesk_core::clock::harness::HarnessClock::install(directory.path());
    let sequence = empty_observed_sequence(5_000);
    let paused = Cell::new(false);
    let calls = Cell::new(0);
    let answer = run_sequence_observed(
        &sequence,
        |operation| {
            calls.set(calls.get() + 1);
            assert_eq!(
                operation,
                WindowOperation::Snapshot {
                    window: sequence.window
                }
            );
            let mut reply = reply(&sequence, &operation);
            if paused.get() {
                reply.state.phase = "paused".into();
            }
            Ok(reply)
        },
        || Ok(()),
        |baseline, _| {
            assert_eq!(
                calls.get(),
                1,
                "only the validated baseline may precede admission"
            );
            assert_eq!(baseline.phase, "active");
            // The observer is deliberately held beyond its entire requested
            // behavior duration. No sample or timeout may occur in this stage.
            clock.advance(Duration::from_secs(6));
            assert_eq!(calls.get(), 1);
            paused.set(true);
            Ok(())
        },
    );
    assert_eq!(calls.get(), 2);
    assert_eq!(answer.outcome, VmPortalOutcome::Refused);
    assert_eq!(answer.data["observation"]["status"], "interrupted");
    assert_eq!(answer.data["observation"]["samples"], 0);
    assert_eq!(answer.data["observation"]["elapsed_ms"], 0);
    assert!(answer.image_png_base64.is_none());
}

#[test]
fn missing_or_foreign_baseline_pixels_never_admit_the_checkpoint() {
    for fault in ["missing", "foreign", "paused"] {
        let sequence = empty_observed_sequence(5_000);
        let mut calls = 0;
        let answer = run_sequence_observed(
            &sequence,
            |operation| {
                calls += 1;
                let mut reply = reply(&sequence, &operation);
                match fault {
                    "missing" => reply.image_png_base64 = None,
                    "foreign" => reply.captured = Some(99),
                    "paused" => reply.state.phase = "paused".into(),
                    _ => unreachable!(),
                }
                Ok(reply)
            },
            || Ok(()),
            |_, _| panic!("invalid baseline admitted a checkpoint: {fault}"),
        );
        assert_eq!(calls, 1);
        assert_eq!(answer.outcome, VmPortalOutcome::Refused);
        assert_eq!(answer.data["observation"]["samples"], 0);
        assert!(answer.image_png_base64.is_none());
    }
}
