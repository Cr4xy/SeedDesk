//! Transient orientation uses the real output owner without writing the
//! person's kept layout. Native DRM scanout and sensor hardware remain outside
//! this deterministic virtual-output evidence.
use super::*;
use crate::desktop_protocol::{DisplayPower, PowerOutcome};

fn start() -> HeadlessSession {
    let mut session = HeadlessSession::start(&[VirtualDisplay::new("card0-eDP-1", 1280, 800)]);
    identify_builtin_monitor(&mut session);
    session
}

fn identify_builtin_monitor(session: &mut HeadlessSession) {
    let physical = session.displays()[0].physical.clone().unwrap();
    session.set_physical_display_facts(
        0,
        crate::desktop_protocol::DisplayMonitorIdentity::Edid {
            fingerprint: "a".repeat(64),
            manufacturer: "SDD".into(),
            product_code: 1,
            serial_number: Some(1),
        },
        physical.capabilities,
    );
}

#[test]
fn automatic_orientation_updates_live_layout_without_a_trial_or_durable_write() {
    seeddesk_test_seal::seal_test!();
    let mut session = start();
    let target = session.displays()[0].physical_target().unwrap();
    let stored = session.stored();
    let preferences = session.runtime.wayland.desktop_persistent_state.clone();
    assert_eq!(
        session
            .runtime
            .apply_automatic_orientation(&target, DisplayOrientation::Portrait),
        PowerOutcome::Accepted
    );
    assert_eq!(
        session.displays()[0].orientation,
        DisplayOrientation::Portrait
    );
    assert_eq!(session.layout()[0].width, 800);
    assert_eq!(session.layout()[0].height, 1280);
    assert!(session.runtime.display_trial.is_none() && session.runtime.display_save.is_none());
    assert_eq!(session.stored(), stored);
    assert_eq!(
        session.runtime.wayland.desktop_persistent_state,
        preferences
    );
}

#[test]
fn automatic_orientation_rejects_stale_external_off_and_trial_targets_without_mutation() {
    seeddesk_test_seal::seal_test!();
    let mut session = start();
    let target = session.displays()[0].physical_target().unwrap();
    let before = session.runtime.current_display_configuration();
    let mut stale = target.clone();
    stale.incarnation += 1;
    assert_eq!(
        session
            .runtime
            .apply_automatic_orientation(&stale, DisplayOrientation::Portrait),
        PowerOutcome::DeviceChanged
    );
    let mut external = target.clone();
    external.name = "card0-HDMI-A-1".into();
    assert_eq!(
        session
            .runtime
            .apply_automatic_orientation(&external, DisplayOrientation::Portrait),
        PowerOutcome::DeviceChanged
    );
    session.runtime.wayland.desktop_power.display_power = DisplayPower::Off;
    assert_eq!(
        session
            .runtime
            .apply_automatic_orientation(&target, DisplayOrientation::Portrait),
        PowerOutcome::Unavailable
    );
    session.runtime.wayland.desktop_power.display_power = DisplayPower::On;
    let state = session.runtime.wayland.desktop_persistent_state.clone();
    session.runtime.begin_display_trial(&before, 15, state);
    let current = session.displays()[0].physical_target().unwrap();
    assert_eq!(
        session
            .runtime
            .apply_automatic_orientation(&current, DisplayOrientation::Portrait),
        PowerOutcome::Unavailable
    );
    assert_eq!(session.runtime.current_display_configuration(), before);
}

#[test]
fn automatic_orientation_preserves_disabled_slots_and_active_output_alignment() {
    seeddesk_test_seal::seal_test!();
    let mut session = HeadlessSession::start(&[
        VirtualDisplay::new("card0-eDP-1", 1280, 800),
        VirtualDisplay::new("card0-DP-1", 1280, 800),
    ]);
    identify_builtin_monitor(&mut session);
    let mut configuration = session.runtime.current_display_configuration();
    for slot in &mut configuration {
        slot.enabled = slot.name == "card0-eDP-1";
        slot.primary = slot.enabled;
        slot.x = 0;
        slot.y = 0;
    }
    session
        .runtime
        .apply_display_configuration(&configuration)
        .unwrap();
    let disabled = session.runtime.disabled_display_inventory();
    let target = session.displays()[0].physical_target().unwrap();
    assert_eq!(
        session
            .runtime
            .apply_automatic_orientation(&target, DisplayOrientation::Portrait),
        PowerOutcome::Accepted
    );
    assert_eq!(session.displays().len(), 1);
    assert_eq!(session.layout().len(), 1);
    assert_eq!(session.displays()[0].name, "card0-eDP-1");
    assert_eq!(session.runtime.disabled_display_inventory(), disabled);
    assert!(
        !session
            .runtime
            .current_display_configuration()
            .iter()
            .find(|slot| slot.name == "card0-DP-1")
            .unwrap()
            .enabled
    );
}
