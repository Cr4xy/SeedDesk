use super::*;
use crate::test_helpers::{dir_app, find_node, rebind_device_service, Directory};

struct Fixture {
    app: App,
    _root: Directory,
    snapshot: wire::Snapshot,
    volume: wire::Attachment,
}
impl Fixture {
    #[track_caller]
    fn new() -> Self {
        let (root, app) = dir_app("holder-flow");
        let snapshot = super::super::tests::device_model();
        let volume = snapshot
            .volumes
            .iter()
            .find(|v| v.state.mounted())
            .unwrap()
            .attachment
            .clone();
        let mut fixture = Self {
            app,
            _root: root,
            snapshot,
            volume,
        };
        fixture.publish(fixture.snapshot.clone(), vec![fixture.volume.clone()], 7);
        fixture.app.take_requests();
        fixture
    }
    fn publish(
        &mut self,
        snapshot: wire::Snapshot,
        busy_volumes: Vec<wire::Attachment>,
        next_holder_query: u64,
    ) {
        self.app.removable_read(Ok(wire::Reply {
            snapshot,
            busy_volumes,
            next_holder_query,
            ..wire::Reply::default()
        }));
    }
    fn final_reply(&self, query: u64) -> wire::Reply {
        wire::Reply {
            snapshot: self.snapshot.clone(),
            busy_volumes: vec![self.volume.clone()],
            next_holder_query: query + 1,
            holders: Some(wire::HolderInspection {
                volume: self.volume.clone(),
                query,
                holders: vec![wire::VolumeHolder {
                    pid: 12,
                    start_ticks: 34,
                    name: "test-holder".into(),
                    executable: None,
                    references: vec![wire::HolderReference::WorkingDirectory],
                }],
                visibility: wire::HolderVisibility::Partial {
                    reason: "Protected processes and other mount namespaces were not inspected."
                        .into(),
                },
                inspected_processes: 1,
                inspected_descriptors: 0,
            }),
            ..wire::Reply::default()
        }
    }
}

#[test]
fn exact_holder_result_preserves_partial_visibility_and_stale_nonce_never_replays() {
    let mut f = Fixture::new();
    assert!(f.app.can_inspect_volume_holders(&f.volume));
    assert!(f.app.inspect_volume_holders(&f.volume));
    let view = f.app.volume_holders().unwrap();
    let identity = view.identity;
    let query = view.query;
    assert_eq!(query, 7);
    assert!(!f.app.inspect_volume_holders(&f.volume));
    assert!(!f
        .app
        .device_operation_event(identity + 1, Ok(f.final_reply(query))));
    assert!(f
        .app
        .device_operation_event(identity, Ok(f.final_reply(query))));
    let view = f.app.volume_holders().unwrap();
    assert_eq!(view.phase, HolderPhase::Finished);
    assert!(matches!(
        view.result.as_ref().unwrap().visibility,
        wire::HolderVisibility::Partial { .. }
    ));
    // An older watcher reply cannot lower the consumed or next query identity.
    f.publish(f.snapshot.clone(), vec![f.volume.clone()], 7);
    assert!(f.app.inspect_volume_holders(&f.volume));
    assert_eq!(f.app.volume_holders().unwrap().query, 8);
}

#[test]
fn stop_waits_for_original_receipt_and_closed_view_discards_late_rows() {
    let mut f = Fixture::new();
    assert!(f.app.inspect_volume_holders(&f.volume));
    let identity = f.app.volume_holders().unwrap().identity;
    let query = f.app.volume_holders().unwrap().query;
    assert!(f.app.cancel_volume_holders());
    assert!(!f.app.cancel_volume_holders());
    assert!(f.app.holder_cancellation_event(
        identity,
        Ok(wire::Reply {
            snapshot: f.snapshot.clone(),
            next_holder_query: 8,
            ..wire::Reply::default()
        })
    ));
    assert_eq!(f.app.volume_holders().unwrap().phase, HolderPhase::Stopping);
    assert!(
        f.app.foreground_pending(),
        "a Stop acknowledgement is not completion"
    );
    let mut reply = f.final_reply(query);
    reply.holders.as_mut().unwrap().visibility = wire::HolderVisibility::Cancelled;
    assert!(f.app.device_operation_event(identity, Ok(reply)));
    let view = f.app.volume_holders().unwrap();
    assert_eq!(view.phase, HolderPhase::Cancelled);
    assert!(view.cancel_confirmed && view.result.is_none());
    assert!(f.app.inspect_volume_holders(&f.volume));
    let identity = f.app.volume_holders().unwrap().identity;
    let query = f.app.volume_holders().unwrap().query;
    f.app.close_volume_holders();
    assert!(f.app.volume_holders().is_none());
    assert!(f
        .app
        .device_operation_event(identity, Ok(f.final_reply(query))));
    assert!(
        f.app.volume_holders().is_none(),
        "late results never reopen a closed query"
    );
}

#[test]
fn wrong_volume_query_or_new_service_retires_result_authority() {
    let mut f = Fixture::new();
    assert!(f.app.inspect_volume_holders(&f.volume));
    let identity = f.app.volume_holders().unwrap().identity;
    let query = f.app.volume_holders().unwrap().query;
    let mut reply = f.final_reply(query + 1);
    assert!(f.app.device_operation_event(identity, Ok(reply.clone())));
    assert_eq!(f.app.volume_holders().unwrap().phase, HolderPhase::Failed);
    assert!(f.app.volume_holders().unwrap().result.is_none());
    f.app.close_volume_holders();
    f.publish(f.snapshot.clone(), vec![f.volume.clone()], query + 2);
    assert!(f.app.inspect_volume_holders(&f.volume));
    let identity = f.app.volume_holders().unwrap().identity;
    reply.snapshot = wire::Snapshot {
        service: "22222222222222222222222222222222".into(),
        revision: 1,
        ..wire::Snapshot::default()
    };
    reply.holders = None;
    reply.busy_volumes.clear();
    f.app.removable_read(Ok(reply));
    assert!(f.app.volume_holders().is_none());
    assert!(f
        .app
        .device_operation_event(identity, Ok(f.final_reply(query + 2))));
    assert!(f.app.volume_holders().is_none());
}

#[test]
fn stop_that_loses_to_completion_discards_rows_without_claiming_service_cancellation() {
    let mut f = Fixture::new();
    assert!(f.app.inspect_volume_holders(&f.volume));
    let identity = f.app.volume_holders().unwrap().identity;
    let query = f.app.volume_holders().unwrap().query;
    assert!(f.app.cancel_volume_holders());
    assert!(f
        .app
        .device_operation_event(identity, Ok(f.final_reply(query))));
    let view = f.app.volume_holders().unwrap();
    assert_eq!(view.phase, HolderPhase::Discarded);
    assert!(!view.cancel_confirmed && view.result.is_none());
}

#[test]
fn lost_connection_never_restores_late_rows_and_readers_cannot_admit_scans() {
    let mut f = Fixture::new();
    assert!(f.app.inspect_volume_holders(&f.volume));
    let identity = f.app.volume_holders().unwrap().identity;
    let query = f.app.volume_holders().unwrap().query;
    assert!(f
        .app
        .removable_read(Err("controlled connection loss".into())));
    assert_eq!(f.app.volume_holders().unwrap().phase, HolderPhase::Failed);
    assert!(f
        .app
        .device_operation_event(identity, Ok(f.final_reply(query))));
    assert_eq!(f.app.volume_holders().unwrap().phase, HolderPhase::Failed);
    assert!(f.app.volume_holders().unwrap().result.is_none());
}

#[test]
fn older_snapshot_can_advance_the_service_nonce_without_restoring_old_busy_targets() {
    let mut f = Fixture::new();
    let mut newer = f.snapshot.clone();
    newer.revision += 1;
    f.publish(newer, Vec::new(), 7);
    assert!(f.app.busy_holder_volumes().is_empty());
    assert!(f.app.observe_holder_reply(&f.final_reply(8), false));
    assert_eq!(f.app.holder_recovery.next_query, 9);
    assert!(f.app.busy_holder_volumes().is_empty());
}

#[test]
fn a_different_volume_cannot_supply_the_active_querys_result() {
    let mut f = Fixture::new();
    assert!(f.app.inspect_volume_holders(&f.volume));
    let view = f.app.volume_holders().unwrap();
    let identity = view.identity;
    let mut reply = f.final_reply(view.query);
    reply.holders.as_mut().unwrap().volume.arrival += 1;
    assert!(f.app.device_operation_event(identity, Ok(reply)));
    assert_eq!(f.app.volume_holders().unwrap().phase, HolderPhase::Failed);
    assert!(f.app.volume_holders().unwrap().result.is_none());
}

#[test]
fn holder_controls_never_retarget_reused_arrivals_across_services_or_hardware() {
    for service_change in [false, true] {
        let mut f = Fixture::new();
        let old = f.app.holder_offer_target().unwrap();
        let area = crate::layout::compute(&f.app).status.holders;
        f.app.hover_rect(area);
        assert!(f.app.press());
        let old_command = match old {
            crate::layout::Target::InspectHolders(id) => u32::try_from(id).unwrap(),
            _ => unreachable!(),
        };
        let mut model = f.snapshot.clone();
        model.revision += 1;
        if service_change {
            rebind_device_service(&mut model, "22222222222222222222222222222222");
        } else {
            model
                .volumes
                .iter_mut()
                .find(|volume| volume.attachment == f.volume)
                .unwrap()
                .attachment
                .hardware
                .push_str("-replacement");
        }
        let replacement = model
            .volumes
            .iter()
            .find(|volume| volume.state.mounted())
            .unwrap()
            .attachment
            .clone();
        assert_eq!(
            replacement.arrival, f.volume.arrival,
            "arrival alone cannot identify a subject"
        );
        f.publish(model, vec![replacement.clone()], 7);
        f.app.take_requests();
        let current = f.app.holder_offer_target().unwrap();
        assert_ne!(current, old);
        f.app.release(1);
        f.app.activate(old, false);
        assert!(!f.app.window_command(old_command).0);
        assert!(f.app.volume_holders().is_none());
        assert!(
            f.app.take_requests().is_empty(),
            "a stale control admits nothing"
        );
        let crate::layout::Target::InspectHolders(id) = current else {
            unreachable!()
        };
        assert!(f.app.window_command(u32::try_from(id).unwrap()).0);
        assert_eq!(f.app.volume_holders().unwrap().volume, replacement);
    }
}

#[test]
fn every_busy_volume_has_an_exact_named_command_and_uses_one_fresh_nonce() {
    let mut f = Fixture::new();
    let mut model = f.snapshot.clone();
    model.revision += 1;
    let mut second = model
        .volumes
        .iter()
        .find(|volume| volume.attachment == f.volume)
        .unwrap()
        .clone();
    second.attachment.hardware.push_str("-second");
    // Duplicate labels must still name different subjects deliberately.
    second.mount_point = Some("/media/seedtest/SECOND".into());
    let volumes = vec![f.volume.clone(), second.attachment.clone()];
    model.volumes.push(second);
    f.publish(model.clone(), volumes.clone(), 7);
    let controls: Vec<_> = f
        .app
        .holder_controls()
        .map(|(id, volume)| (id, volume.clone()))
        .collect();
    assert_eq!(controls.len(), 2);
    assert_ne!(
        f.app.command_table().get(controls[0].0).unwrap().name,
        f.app.command_table().get(controls[1].0).unwrap().name
    );
    for (id, volume) in &controls {
        let name = &model
            .volumes
            .iter()
            .find(|row| row.attachment == *volume)
            .unwrap()
            .title;
        assert!(f.app.command_table().get(*id).unwrap().name.contains(name));
    }
    // Service order is not control identity or the person's only way to choose.
    f.publish(model.clone(), volumes.iter().cloned().rev().collect(), 7);
    assert_eq!(
        f.app
            .holder_controls()
            .map(|(id, volume)| (id, volume.clone()))
            .collect::<Vec<_>>(),
        controls
    );
    f.app.take_requests();
    for (offset, (id, volume)) in controls.iter().rev().enumerate() {
        assert!(f.app.window_command(*id).0);
        let view = f.app.volume_holders().unwrap();
        let identity = view.identity;
        let query = view.query;
        assert_eq!(&view.volume, volume);
        assert_eq!(query, 7 + offset as u64);
        let requests = f.app.take_requests();
        let [super::super::Request::DeviceOperation(operation)] = requests.as_slice() else {
            panic!("one admitted holder inspection: {requests:?}")
        };
        assert_eq!(operation.identity, identity);
        assert_eq!(operation.service, volume.service);
        assert_eq!(
            operation.request,
            wire::Request::InspectHolders {
                volume: volume.clone(),
                query,
            }
        );
        for (other, _) in &controls {
            assert!(!f.app.window_command(*other).0);
        }
        assert!(
            f.app.take_requests().is_empty(),
            "busy controls cannot consume another nonce or enqueue another inspection"
        );
        let mut reply = f.final_reply(query);
        reply.snapshot = model.clone();
        reply.busy_volumes = volumes.clone();
        reply.holders.as_mut().unwrap().volume = volume.clone();
        assert!(f.app.device_operation_event(identity, Ok(reply)));
        f.app.press_key(crate::keys::Key::Escape);
        assert!(f.app.volume_holders().is_none());
    }
}

#[test]
fn holder_inventory_describes_the_offer_and_actual_partial_dialog_through_stop_and_close() {
    use crate::{inspect, keys::Key, layout};
    let mut f = Fixture::new();
    f.app.resized(1100, 1000);
    let now = std::time::Instant::now();
    f.app.set_control_clock_for_test(now);
    let offer = f.app.holder_offer_target().unwrap();
    let observed = inspect::inventory(&f.app, 128);
    let button = find_node(
        &observed,
        |node| {
            node.control_id
                .as_deref()
                .is_some_and(|id| id.starts_with("holder-offer-"))
        },
        "holder offer button",
    );
    assert!(seeddesk_app_ui::inventory_is_rect!(
        button,
        layout::compute(&f.app).status.holders
    ));
    assert_eq!(button.label, crate::explorer_locale::text("holders.offer"));
    let layout::Target::InspectHolders(id) = offer else {
        unreachable!()
    };
    assert!(f.app.window_command(u32::try_from(id).unwrap()).0);
    let view = f.app.volume_holders().unwrap();
    let (identity, query) = (view.identity, view.query);
    let open = inspect::inventory(&f.app, 128);
    assert!(open.nodes_complete);
    let close = find_node(
        &open,
        |node| {
            node.control_id
                .as_deref()
                .is_some_and(|id| id.ends_with("-close"))
        },
        "holder close button",
    );
    let close_id = close.control_id.clone();
    assert_eq!(close.interaction.focused, Some(true));
    assert!(open
        .nodes
        .iter()
        .any(|node| node.role == "text" && node.label.contains("STICK")));
    assert!(f
        .app
        .device_operation_event(identity, Ok(f.final_reply(query))));
    let finished = inspect::inventory(&f.app, 128);
    assert!(finished.nodes_complete);
    assert!(finished
        .nodes
        .iter()
        .any(|node| node.role == "text" && node.label.contains("test-holder")));
    assert!(finished
        .nodes
        .iter()
        .any(|node| node.role == "text" && node.label.contains("Protected processes")));
    assert!(
        !find_node(
            &finished,
            |node| node
                .control_id
                .as_deref()
                .is_some_and(|id| id.ends_with("-stop")),
            "holder stop button",
        )
        .interaction
        .enabled
    );
    assert!(finished
        .nodes
        .iter()
        .any(|node| node.control_id == close_id && node.interaction.enabled));
    // The next search has its own modal identity and keyboard Stop takes effect
    // without manufacturing an empty successful result.
    f.app.press_key(Key::Escape);
    assert!(f.app.window_command(u32::try_from(id).unwrap()).0);
    f.app.press_key(Key::Tab);
    f.app.press_key(Key::Enter);
    assert_eq!(f.app.volume_holders().unwrap().phase, HolderPhase::Stopping);
    let stopped = inspect::inventory(&f.app, 128);
    assert!(
        !find_node(
            &stopped,
            |node| node
                .control_id
                .as_deref()
                .is_some_and(|id| id.ends_with("-stop")),
            "holder stop button",
        )
        .interaction
        .enabled
    );
    assert!(stopped.nodes.iter().any(|node| node.role == "status"));
    let active = f.app.volume_holders().unwrap().identity;
    f.app
        .holder_cancellation_event(active, Err("The device could not confirm Stop.".into()));
    assert!(inspect::inventory(&f.app, 128)
        .nodes
        .iter()
        .any(|node| node.role == "text" && node.label == "The device could not confirm Stop."));
    f.app.press_key(Key::Escape);
    assert!(f.app.volume_holders().is_none());
    assert!(!inspect::inventory(&f.app, 128)
        .nodes
        .iter()
        .any(|node| node.role == "dialog"));
}

#[test]
fn a_retired_holder_offer_never_regains_its_old_control() {
    let mut f = Fixture::new();
    let old = f.app.holder_offer_target().unwrap();
    f.app
        .removable_read(Err("device service disconnected".into()));
    assert!(f.app.holder_offer_target().is_none());
    f.publish(f.snapshot.clone(), vec![f.volume.clone()], 7);
    assert_ne!(f.app.holder_offer_target(), Some(old));
    f.app.take_requests();
    f.app.activate(old, false);
    assert!(f.app.volume_holders().is_none());
    assert!(f.app.take_requests().is_empty());
}
