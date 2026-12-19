//! Connector discovery failures cross the real topology reconciliation and
//! client routing paths. Only the device's initialization result is injected.

use super::probe::*;
use super::*;

#[test]
fn rejected_display_additions_do_not_end_the_session_or_skip_other_changes() {
    seeddesk_test_seal::seal_test!();
    let mut session = HeadlessSession::start(&[
        VirtualDisplay::with_modes("Established", &[(1280, 800, 60)]),
        VirtualDisplay::with_modes("Removed", &[(1024, 768, 60)]),
    ]);
    let mut program = session.connect_as(ProbeIdentity::new("program", 1));
    program.create_window(&mut session, "Working document", (500, 300), None);
    let focused = session.runtime.wayland.focused_window;
    assert!(
        focused.is_some(),
        "the working application owns the keyboard"
    );
    let established = session.runtime.virtual_outputs[&0].output.clone();
    let mut attempted = Vec::new();
    let failure = session
        .runtime
        .apply_connector_changes(0..4, |runtime, change| {
            attempted.push(change);
            match change {
                0 => bail!("connected display has no available CRTC"),
                1 => {
                    runtime.disconnect_output(OutputKey::Virtual(1));
                    Ok(())
                }
                2 => runtime.connect_virtual_output(
                    2,
                    &VirtualDisplay::with_modes("Added", &[(1024, 768, 60)]),
                ),
                _ => bail!("new display initialization failed"),
            }
        });
    let failure = failure.expect_err("injected rejection");
    assert!(failure.to_string().contains("no available CRTC"));
    assert!(failure.to_string().contains("initialization failed"));
    session.runtime.finish_udev_change(Err(failure));
    assert_eq!(attempted, [0, 1, 2, 3]);
    assert!(session.runtime.running.load(Ordering::SeqCst));
    assert_eq!(session.runtime.virtual_outputs[&0].output, established);
    assert_eq!(session.runtime.wayland.focused_window, focused);
    assert_eq!(
        session
            .displays()
            .iter()
            .map(|display| display.name.as_str())
            .collect::<Vec<_>>(),
        ["Added", "Established"]
    );
    assert_eq!(
        session.runtime.wayland.pending_client_events.events().filter(|event| matches!(event,
            DesktopEvent::OperationalNotice { summary, .. } if summary == "Display change could not be completed"
        )).count(),
        1,
        "a failed hardware change has one ordinary failure notice"
    );
    session.roundtrip(&mut program);
    let mut names = program.output_names();
    names.sort();
    assert_eq!(names, ["Added", "Established"]);
    let before = program.keys().len();
    session.tap(keys::V);
    session.roundtrip(&mut program);
    assert!(program.keys()[before..].contains(&(keys::V, true)));
    assert_eq!(session.runtime.wayland.focused_window, focused);
}

#[test]
fn failed_discovery_without_outputs_keeps_waiting_for_hardware() {
    seeddesk_test_seal::seal_test!();
    let mut session =
        HeadlessSession::start(&[VirtualDisplay::with_modes("Removed", &[(1280, 800, 60)])]);
    session.runtime.disconnect_output(OutputKey::Virtual(0));
    session
        .runtime
        .finish_udev_change(Err(anyhow!("display initialization failed")));
    assert!(session.runtime.running.load(Ordering::SeqCst));
    assert!(session.displays().is_empty());
    session
        .runtime
        .connect_virtual_output(
            1,
            &VirtualDisplay::with_modes("Returned", &[(1280, 800, 60)]),
        )
        .unwrap();
    session.runtime.rebuild_output_layout().unwrap();
    assert_eq!(session.displays()[0].name, "Returned");
    assert!(session.runtime.running.load(Ordering::SeqCst));
}

#[test]
fn graphics_activation_routes_discovery_and_policy_failures_to_topology_notice() {
    seeddesk_test_seal::seal_test!();
    let mut session = HeadlessSession::start(&[VirtualDisplay::with_modes(
        "Established",
        &[(1280, 800, 60)],
    )]);
    let mut program = session.connect_as(ProbeIdentity::new("program", 1));
    program.create_window(&mut session, "Working document", (500, 300), None);
    let focused = session.runtime.wayland.focused_window;
    assert!(focused.is_some());

    // Non-policy activation runs all discovery targets in one pass, keeps
    // surviving outputs and clients live, and reports one aggregate notice.
    let mut attempted = Vec::new();
    session
        .runtime
        .activate_graphics_with(
            |_| Ok(false),
            |_| Ok(()),
            |_| vec![0_u8, 1, 2],
            |runtime, target| {
                attempted.push(target);
                match target {
                    0 => bail!("card0 connector has no available CRTC"),
                    1 => runtime.connect_virtual_output(
                        1,
                        &VirtualDisplay::with_modes("Added", &[(1024, 768, 60)]),
                    ),
                    _ => bail!("card1 initialization failed"),
                }
            },
            |_| bail!("stored output enablement failed"),
        )
        .expect("discovery and enablement failures during activation must be non-fatal");

    assert_eq!(attempted, [0, 1, 2]);
    assert!(session.runtime.running.load(Ordering::SeqCst));
    assert_eq!(
        session
            .displays()
            .iter()
            .map(|display| display.name.as_str())
            .collect::<Vec<_>>(),
        ["Added", "Established"]
    );
    session.settle();
    let notices = |session: &mut HeadlessSession| -> Vec<String> {
        session.generation_state()["notifications"]["items"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|record| {
                let notice = &record["notification"];
                (notice["summary"] == "Display change could not be completed")
                    .then(|| notice["body"].as_str().unwrap().to_owned())
            })
            .collect()
    };
    let first_notices = notices(&mut session);
    assert_eq!(
        first_notices.len(),
        1,
        "expected one aggregate topology notice: {first_notices:?}"
    );
    assert!(first_notices[0].contains("card0 connector has no available CRTC"));
    assert!(first_notices[0].contains("card1 initialization failed"));
    assert!(first_notices[0].contains("stored output enablement failed"));
    assert_eq!(session.runtime.wayland.focused_window, focused);
    session.roundtrip(&mut program);

    // Policy refresh failure already ran discovery across all device paths:
    // activation must not run a duplicate discovery pass and must stay alive.
    let mut duplicate_pass = false;
    session
        .runtime
        .activate_graphics_with(
            |_| bail!("unusable secondary GPU during policy refresh"),
            |_| Ok(()),
            |_| {
                duplicate_pass = true;
                vec![0_u8]
            },
            |_, _| Ok(()),
            |_| Ok(()),
        )
        .expect("policy refresh discovery failure during activation must be non-fatal");

    assert!(
        !duplicate_pass,
        "activation ran a duplicate discovery pass after policy refresh"
    );
    assert!(session.runtime.running.load(Ordering::SeqCst));
    session.settle();
    let second_notices = notices(&mut session);
    assert_eq!(
        second_notices.len(),
        2,
        "expected one additional topology notice for policy refresh: {second_notices:?}"
    );
    assert!(second_notices
        .iter()
        .any(|body| body.contains("unusable secondary GPU during policy refresh")));
}

#[test]
fn graphics_activation_keeps_manager_activation_protected_clear_and_vt_failures_fatal() {
    seeddesk_test_seal::seal_test!();
    let mut session = HeadlessSession::start(&[VirtualDisplay::with_modes(
        "Established",
        &[(1280, 800, 60)],
    )]);
    session.settle();
    session.runtime.wayland.pending_client_events.clear();

    // Manager activation failure must remain strictly fatal and skip discovery.
    let mut discovery_ran = false;
    let err = session
        .runtime
        .activate_graphics_with(
            |_| Ok(false),
            |_| bail!("activate DRM device /dev/dri/card0"),
            |_| {
                discovery_ran = true;
                vec![0_u8]
            },
            |_, _| Ok(()),
            |_| Ok(()),
        )
        .expect_err("DRM manager activation failure must be fatal");
    assert!(err.to_string().contains("activate DRM device"));
    assert!(!discovery_ran);
    assert!(session.runtime.wayland.pending_client_events.is_empty());
    session.settle();
    assert!(session.generation_state()["notifications"]["items"]
        .as_array()
        .unwrap()
        .is_empty());

    // Protected display clear failure must remain strictly fatal and skip discovery.
    let err = session
        .runtime
        .activate_graphics_with(
            |_| Ok(false),
            |_| bail!("retain the protected display state during VT activation"),
            |_| {
                discovery_ran = true;
                vec![0_u8]
            },
            |_, _| Ok(()),
            |_| Ok(()),
        )
        .expect_err("protected display clear failure must be fatal");
    assert!(err
        .to_string()
        .contains("retain the protected display state"));
    assert!(!discovery_ran);

    // Stale VT activation must still roll back rather than activating the session.
    session.switch_away(compositor_vt() + 1);
    session.runtime.activate_session();
    assert_eq!(
        session.runtime.model.session(),
        crate::model::SessionState::Inactive
    );
    assert!(session.runtime.input_suspended);
}
