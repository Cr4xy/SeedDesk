//! Physical operation custody and live display-trial checks on deterministic
//! virtual devices. KMS enumeration stays in the broker's hardware reader.

use super::*;
use crate::desktop_protocol::{
    DisplayHardwareFact as Fact, DisplayMonitorIdentity, DisplayPropertyRange, PhysicalOutputTarget,
};

fn start() -> HeadlessSession {
    HeadlessSession::start(&[VirtualDisplay::with_modes(
        "Virtual-1",
        &[(1280, 800, 60), (1024, 768, 60)],
    )])
}

fn target(session: &HeadlessSession) -> PhysicalOutputTarget {
    session.displays()[0]
        .physical_target()
        .expect("virtual hardware facts")
}

fn request(session: &HeadlessSession) -> DisplayConfiguration {
    let display = session.displays().remove(0);
    DisplayConfiguration {
        adaptive_sync: Default::default(),
        enabled: true,
        name: display.name,
        x: 0,
        y: 0,
        mode: display.modes[1],
        scale_percent: display.scale_percent,
        primary: true,
        orientation: display.orientation,
        mirror_of: None,
    }
}

fn begin(session: &mut HeadlessSession) -> u64 {
    let requested = request(session);
    let proposed = session.runtime.wayland.desktop_persistent_state.clone();
    session
        .runtime
        .begin_display_trial(&[requested], 15, proposed);
    match session.display_change() {
        DisplayChange::Pending { id, .. } => id,
        status => panic!("trial did not start: {status:?}"),
    }
}

fn replace_monitor(session: &mut HeadlessSession) {
    let physical = session.displays().remove(0).physical.unwrap();
    let (fingerprint, serial_number) = match physical.monitor {
        DisplayMonitorIdentity::Edid { serial_number, .. } => {
            ("b".repeat(64), serial_number.map(|serial| serial + 1))
        }
        _ => ("a".repeat(64), Some(42)),
    };
    session.set_physical_display_facts(
        0,
        DisplayMonitorIdentity::Edid {
            fingerprint,
            manufacturer: "SAM".into(),
            product_code: 7,
            serial_number,
        },
        physical.capabilities,
    );
}

fn change_capabilities(session: &mut HeadlessSession) {
    let physical = session.displays().remove(0).physical.unwrap();
    let mut capabilities = physical.capabilities;
    capabilities.max_bpc = Fact::Known {
        value: DisplayPropertyRange {
            minimum: 8,
            maximum: 12,
            current: 8,
        },
    };
    session.set_physical_display_facts(0, physical.monitor, capabilities);
}

#[test]
fn physical_queries_are_stable_and_capability_changes_expire_prior_targets() {
    seeddesk_test_seal::seal_test!();
    let mut session = start();
    let before = session.displays();
    let physical = before[0].physical.as_ref().unwrap();
    crate::desktop_protocol::validate_physical_display_info(physical).unwrap();
    let original = target(&session);
    assert_eq!(before, session.displays());
    session.set_physical_display_facts(0, physical.monitor.clone(), physical.capabilities.clone());
    assert_eq!(
        before,
        session.displays(),
        "unchanged hardware query advanced its revision"
    );
    change_capabilities(&mut session);
    let changed = target(&session);
    assert_eq!(changed.incarnation, original.incarnation);
    assert_eq!(
        changed.capability_revision,
        original.capability_revision + 1
    );
    assert!(!original.matches_display(&session.displays()[0]));
    let physical = session.displays().remove(0).physical.unwrap();
    session.set_physical_display_facts(0, physical.monitor, physical.capabilities);
    assert_eq!(changed, target(&session));
    replace_monitor(&mut session);
    let replaced = target(&session);
    assert_eq!(replaced.name, original.name);
    assert_ne!(replaced.incarnation, changed.incarnation);
    assert_ne!(replaced.monitor_fingerprint, changed.monitor_fingerprint);
    assert!(!changed.matches_display(&session.displays()[0]));
    replace_monitor(&mut session);
    assert_ne!(target(&session).incarnation, replaced.incarnation);
    assert_ne!(
        target(&session).monitor_fingerprint,
        replaced.monitor_fingerprint
    );
    assert!(!replaced.matches_display(&session.displays()[0]));
}

#[test]
fn physical_trial_keeps_its_own_expected_mode_and_lifetime_transition() {
    seeddesk_test_seal::seal_test!();
    let mut session = start();
    let original = target(&session);
    let wanted = request(&session).mode;
    let id = begin(&mut session);
    assert_eq!(session.displays()[0].mode, wanted);
    assert!(!original.matches_display(&session.displays()[0]));
    let pending = target(&session);
    session.runtime.resolve_display_trial(id, true);
    session.wait_for("physical trial save", |session| {
        matches!(session.display_change(), DisplayChange::Finished { .. })
    });
    assert!(matches!(
        session.display_change(),
        DisplayChange::Finished {
            outcome: DisplayChangeOutcome::Kept,
            ..
        }
    ));
    assert_eq!(target(&session), pending);
}

fn rejects_changed_hardware(inject: fn(&mut HeadlessSession)) {
    let mut session = start();
    let previous = session.displays()[0].mode;
    let id = begin(&mut session);
    inject(&mut session);
    session.runtime.resolve_display_trial(id, true);
    assert!(matches!(
        session.display_change(),
        DisplayChange::Finished {
            outcome: DisplayChangeOutcome::Recovered,
            ..
        }
    ));
    assert_eq!(session.displays()[0].mode, previous);
    assert!(session.runtime.display_trial.is_none());
}

#[test]
fn physical_trial_revalidates_monitor_before_keep() {
    seeddesk_test_seal::seal_test!();
    rejects_changed_hardware(replace_monitor);
}

#[test]
fn physical_trial_revalidates_capabilities_before_keep() {
    seeddesk_test_seal::seal_test!();
    rejects_changed_hardware(change_capabilities);
}

#[test]
fn physical_targets_expire_across_release_resume_and_connector_reconstruction() {
    seeddesk_test_seal::seal_test!();
    let mut session = start();
    let original = target(&session);
    let previous = session.displays()[0].mode;
    begin(&mut session);
    session.switch_away(1);
    assert!(!original.matches_display(&session.displays()[0]));
    session.switch_back();
    assert_eq!(session.displays()[0].mode, previous);
    assert!(session.runtime.display_trial.is_none());
    let resumed = target(&session);
    assert_ne!(resumed.incarnation, original.incarnation);
    session.runtime.disconnect_output(OutputKey::Virtual(0));
    session
        .runtime
        .connect_virtual_output(
            0,
            &VirtualDisplay::with_modes("Virtual-1", &[(1280, 800, 60), (1024, 768, 60)]),
        )
        .unwrap();
    assert!(!resumed.matches_display(&session.displays()[0]));
}
