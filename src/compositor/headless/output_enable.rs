//! Real display trial, Keep, topology fallback and input ownership with
//! connected-but-disabled virtual connectors. Native scanout release and
//! physical driver allocation remain hardware evidence, not a headless claim.

use super::probe::*;
use super::*;

fn slots(session: &HeadlessSession, disabled: &str) -> Vec<DisplayConfiguration> {
    let mut slots = session.runtime.current_display_configuration();
    let mut x = 0;
    let mut primary = false;
    for slot in &mut slots {
        slot.enabled = slot.name != disabled;
        slot.primary = slot.enabled && !primary;
        primary |= slot.primary;
        slot.mirror_of = None;
        slot.x = x;
        slot.y = 0;
        if slot.enabled {
            x += oriented_display_size(slot.mode, slot.scale_percent, slot.orientation)
                .unwrap()
                .0;
        }
    }
    slots
}

fn request(session: &mut HeadlessSession, disabled: &str) -> u64 {
    let slots = slots(session, disabled);
    let state = session.runtime.wayland.desktop_persistent_state.clone();
    session.runtime.begin_display_trial(&slots, 15, state);
    let DisplayChange::Pending { id, .. } = session.display_change() else {
        panic!(
            "display enable trial was refused: {:?}",
            session.display_change()
        );
    };
    id
}

fn kept(session: &mut HeadlessSession, id: u64) {
    session.runtime.resolve_display_trial(id, true);
    session.wait_for("the exact display-enable Keep receipt", |session| matches!(session.display_change(), DisplayChange::Finished { id: finished, outcome: DisplayChangeOutcome::Kept } if finished == id));
}

#[test]
fn connected_disabled_outputs_reenable_and_roll_back_without_unplugging() {
    seeddesk_test_seal::seal_test!();
    let displays = [
        VirtualDisplay::new("A", 1280, 800),
        VirtualDisplay::new("B", 1024, 768),
    ];
    let mut session = HeadlessSession::start(&displays);
    let mut program = session.connect_as(ProbeIdentity::new("program", 1));
    program.create_window(&mut session, "Working document", (500, 300), None);
    let identity = session.window_id("Working document");
    let original = session.runtime.current_display_configuration();
    let stored = session.stored();
    let id = request(&mut session, "A");
    assert_eq!(
        session
            .displays()
            .iter()
            .map(|d| d.name.as_str())
            .collect::<Vec<_>>(),
        ["B"]
    );
    assert_eq!(session.layout().len(), 1);
    assert_eq!(session.runtime.disabled_display_inventory()[0].name, "A");
    assert_eq!(session.client_outputs()[0].name, "B");
    assert_eq!(
        session.stored(),
        stored,
        "Apply persisted an unanswered trial"
    );
    session.runtime.resolve_display_trial(id, false);
    assert_eq!(session.runtime.current_display_configuration(), original);
    assert!(session.runtime.disabled_display_inventory().is_empty());
    assert_eq!(session.client_outputs().len(), 2);
    assert_eq!(session.window_id("Working document"), identity);
    let id = request(&mut session, "B");
    kept(&mut session, id);
    assert_eq!(session.displays()[0].name, "A");
    assert_eq!(session.runtime.disabled_display_inventory()[0].name, "B");
    // An explicit enable-A/disable-B exchange and its inverse require no
    // discovery event. The saved disabled choice also survives a new session.
    let saved = session.stored().unwrap();
    let id = request(&mut session, "A");
    kept(&mut session, id);
    assert_eq!(session.displays()[0].name, "B");
    assert_eq!(session.window_id("Working document"), identity);
    drop(program);
    drop(session);
    let session = HeadlessSession::start_with(
        HeadlessStart::new(&displays).store(serde_json::to_vec(&saved).unwrap()),
    );
    assert_eq!(session.displays()[0].name, "A");
    assert_eq!(session.runtime.disabled_display_inventory()[0].name, "B");
}

#[test]
fn disabled_output_trial_timeout_restores_scanout_and_rejects_all_disabled() {
    seeddesk_test_seal::seal_test!();
    let mut session = HeadlessSession::start(&[
        VirtualDisplay::new("A", 1280, 800),
        VirtualDisplay::new("B", 1024, 768),
    ]);
    let original = session.runtime.current_display_configuration();
    request(&mut session, "B");
    session.advance(Duration::from_secs(15));
    assert_eq!(session.runtime.current_display_configuration(), original);
    assert!(session.runtime.disabled_display_inventory().is_empty());
    let mut invalid = original.clone();
    for slot in &mut invalid {
        slot.enabled = false;
        slot.primary = false;
    }
    let state = session.runtime.wayland.desktop_persistent_state.clone();
    session.runtime.begin_display_trial(&invalid, 15, state);
    assert!(matches!(
        session.display_change(),
        DisplayChange::Finished {
            outcome: DisplayChangeOutcome::ApplyFailed,
            ..
        }
    ));
    assert_eq!(session.runtime.current_display_configuration(), original);
}

#[test]
fn topology_during_a_kept_save_uses_new_intent_and_keeps_a_reenable_path() {
    seeddesk_test_seal::seal_test!();
    let displays = [
        VirtualDisplay::new("A", 1280, 800),
        VirtualDisplay::new("B", 1024, 768),
    ];
    let mut session = HeadlessSession::start(&displays);
    let (release, held) = std::sync::mpsc::channel();
    let writes = session.hold_store_writes(held);
    let id = request(&mut session, "B");
    session.runtime.resolve_display_trial(id, true);
    assert!(matches!(
        session.display_change(),
        DisplayChange::Saving { .. }
    ));
    assert!(!session.runtime.desktop_store.display("B").unwrap().enabled);
    session.runtime.disconnect_output(OutputKey::Virtual(0));
    session.runtime.finish_topology_change().unwrap();
    assert_eq!(
        session.displays()[0].name,
        "B",
        "removing the sole enabled output left connected hardware unusable"
    );
    session
        .runtime
        .connect_virtual_output(0, &displays[0])
        .unwrap();
    session.runtime.finish_topology_change().unwrap();
    assert_eq!(session.displays()[0].name, "A");
    assert_eq!(
        session.runtime.disabled_display_inventory()[0].name,
        "B",
        "topology resurrected intent from before Keep"
    );
    assert!(matches!(
        session.display_change(),
        DisplayChange::Saving { .. }
    ));
    release.send(()).unwrap();
    session.wait_for("the kept enable choice to reach its receipt", |session| matches!(session.display_change(), DisplayChange::Finished { id: finished, outcome: DisplayChangeOutcome::Kept } if finished == id));
    assert!(!writes.outlasted.load(Ordering::Acquire));
}

#[test]
fn disabled_calibration_rebinds_only_to_the_same_verified_monitor() {
    seeddesk_test_seal::seal_test!();
    use crate::desktop_protocol::{DisplayMonitorIdentity, OutputColorDeclaration};
    use seeddesk_core::color::{
        ColorMatrix, SdrImageDescription, SdrPrimaries, SdrTransfer, TransferCurve,
    };
    let mut session = HeadlessSession::start(&[
        VirtualDisplay::new("A", 1280, 800),
        VirtualDisplay::new("B", 1024, 768),
    ]);
    session.enable_software_rendering();
    let capabilities = session.displays()[1]
        .physical
        .as_ref()
        .unwrap()
        .capabilities
        .clone();
    let monitor = |fingerprint: &str| DisplayMonitorIdentity::Edid {
        fingerprint: fingerprint.repeat(64),
        manufacturer: "TST".into(),
        product_code: 1,
        serial_number: Some(1),
    };
    session.set_physical_display_facts(1, monitor("a"), capabilities.clone());
    session.runtime.update_desktop_environment();
    let original = OutputColorDeclaration {
        target: session.displays()[1].physical_target().unwrap(),
        encoding: SdrImageDescription::named(SdrPrimaries::Srgb, SdrTransfer::CompoundPower24),
        linear_adjustment: ColorMatrix::identity(),
        calibration: Some(std::array::from_fn(|_| TransferCurve::identity())),
        profile: None,
    };
    session
        .runtime
        .prepare_output_colors(std::slice::from_ref(&original), None)
        .unwrap();
    session.runtime.adopt_output_colors(
        std::slice::from_ref(&original),
        session.runtime.wayland.state_revision,
    );
    session.runtime.wayland.desktop_appearance.output_colors = vec![original.clone()];
    request(&mut session, "B");
    assert!(session.runtime.disabled_outputs["B"].color.is_some());
    let next = slots(&session, "A");
    session.runtime.apply_display_configuration(&next).unwrap();
    let restored = session
        .runtime
        .wayland
        .desktop_appearance
        .output_colors
        .iter()
        .find(|color| color.target.name == "B")
        .unwrap();
    assert_eq!(restored.calibration, original.calibration);
    assert_ne!(restored.target.incarnation, original.target.incarnation);
    assert!(restored.target.matches_display(&session.displays()[0]));
    let next = slots(&session, "B");
    session.runtime.apply_display_configuration(&next).unwrap();
    session.set_physical_display_facts(1, monitor("b"), capabilities.clone());
    assert!(session.runtime.disabled_outputs["B"].color.is_none());
    // Returning to the old fingerprint cannot resurrect custody once an
    // observed replacement invalidated it during the disabled interval.
    session.set_physical_display_facts(1, monitor("a"), capabilities);
    let next = slots(&session, "A");
    session.runtime.apply_display_configuration(&next).unwrap();
    assert!(
        !session
            .runtime
            .wayland
            .desktop_appearance
            .output_colors
            .iter()
            .any(|color| color.target.name == "B"),
        "Enable retargeted retained calibration to a different EDID"
    );
    let next = slots(&session, "B");
    session.runtime.apply_display_configuration(&next).unwrap();
    session.runtime.disconnect_output(OutputKey::Virtual(1));
    session.runtime.finish_topology_change().unwrap();
    assert!(
        !session.runtime.disabled_outputs.contains_key("B"),
        "unplug retained calibration custody"
    );
}

fn slots_enabling(session: &HeadlessSession, enabled: &[&str]) -> Vec<DisplayConfiguration> {
    let mut slots = session.runtime.current_display_configuration();
    let mut x = 0;
    let mut primary = false;
    for slot in &mut slots {
        slot.enabled = enabled.contains(&slot.name.as_str());
        slot.primary = slot.enabled && !primary;
        primary |= slot.primary;
        slot.mirror_of = None;
        slot.x = x;
        slot.y = 0;
        if slot.enabled {
            x += oriented_display_size(slot.mode, slot.scale_percent, slot.orientation)
                .unwrap()
                .0;
        }
    }
    slots
}

fn request_enabling(session: &mut HeadlessSession, enabled: &[&str]) -> u64 {
    let slots = slots_enabling(session, enabled);
    let state = session.runtime.wayland.desktop_persistent_state.clone();
    session.runtime.begin_display_trial(&slots, 15, state);
    let DisplayChange::Pending { id, .. } = session.display_change() else {
        panic!(
            "display enable trial was refused: {:?}",
            session.display_change()
        );
    };
    id
}

#[test]
fn display_trial_rollback_rescues_just_active_connector_when_previous_enable_fails() {
    seeddesk_test_seal::seal_test!();
    let mut session = HeadlessSession::start(&[
        VirtualDisplay::new("A", 1280, 800),
        VirtualDisplay::new("B", 1024, 768),
        VirtualDisplay::new("C", 800, 600),
    ]);
    let mut program = session.connect_as(ProbeIdentity::new("program", 1));
    program.create_window(&mut session, "Working document", (400, 300), None);
    let identity = session.window_id("Working document");

    // Establish A as the sole kept enabled display (B and C are disabled; note
    // B sorts ahead of C alphabetically).
    let keep_a = request_enabling(&mut session, &["A"]);
    kept(&mut session, keep_a);
    let stored_before = session.stored();
    assert_eq!(session.displays()[0].name, "A");

    let trial_c = request_enabling(&mut session, &["C"]);
    assert_eq!(session.displays().len(), 1);
    assert_eq!(session.displays()[0].name, "C");

    // Reverting tries to disable C and re-enable A. Refuse A so rollback hits
    // zero active surfaces and must rescue a connected connector, preferring
    // the just-active output C over alphabetically-earlier B.
    session
        .runtime
        .refused_virtual_enables
        .insert("A".to_owned());
    session.runtime.resolve_display_trial(trial_c, false);

    assert_eq!(
        session
            .displays()
            .iter()
            .map(|display| display.name.as_str())
            .collect::<Vec<_>>(),
        ["C"],
        "rollback must rescue the just-active output C before other disabled connectors"
    );
    assert!(session.displays()[0].primary);
    assert_eq!(session.displays()[0].mirror_of, None);
    assert_eq!(
        session
            .runtime
            .disabled_outputs
            .keys()
            .map(String::as_str)
            .collect::<Vec<_>>(),
        ["A", "B"]
    );
    assert!(matches!(
        session.display_change(),
        DisplayChange::Finished {
            id,
            outcome: DisplayChangeOutcome::RecoveryFailed
        } if id == trial_c
    ));
    assert_eq!(session.client_outputs().len(), 1);
    assert_eq!(session.client_outputs()[0].name, "C");
    assert_eq!(session.window_id("Working document"), identity);
    assert_eq!(
        session.stored(),
        stored_before,
        "temporary zero-surface rescue must not overwrite stored choices"
    );
}

#[test]
fn display_trial_rollback_falls_back_to_other_connected_connector_when_just_active_fails() {
    seeddesk_test_seal::seal_test!();
    let mut session = HeadlessSession::start(&[
        VirtualDisplay::new("A", 1280, 800),
        VirtualDisplay::new("B", 1024, 768),
        VirtualDisplay::new("C", 800, 600),
    ]);
    let keep_a = request_enabling(&mut session, &["A"]);
    kept(&mut session, keep_a);
    let trial_c = request_enabling(&mut session, &["C"]);

    // Refuse both the pre-trial output A and the just-active output C so
    // rescue must fall back to the remaining connected connector B.
    session
        .runtime
        .refused_virtual_enables
        .insert("A".to_owned());
    session
        .runtime
        .refused_virtual_enables
        .insert("C".to_owned());
    session.runtime.resolve_display_trial(trial_c, false);

    assert_eq!(
        session
            .displays()
            .iter()
            .map(|display| display.name.as_str())
            .collect::<Vec<_>>(),
        ["B"],
        "rollback must fall back to another connected connector when just-active also fails"
    );
    assert!(session.displays()[0].primary);
    assert_eq!(
        session
            .runtime
            .disabled_outputs
            .keys()
            .map(String::as_str)
            .collect::<Vec<_>>(),
        ["A", "C"]
    );
    assert!(matches!(
        session.display_change(),
        DisplayChange::Finished {
            id,
            outcome: DisplayChangeOutcome::RecoveryFailed
        } if id == trial_c
    ));

    // Shared rescue helper also rescues B during stored enablement restoration
    // when stored enabled output A cannot be enabled.
    let err = session
        .runtime
        .restore_stored_output_enablement()
        .expect_err("stored output A is still refused");
    assert!(err
        .to_string()
        .contains("injected virtual display enable refusal"));
    assert_eq!(session.runtime.surface_count(), 1);
    assert_eq!(session.displays()[0].name, "B");
}
