//! Kept connector intent survives a temporary fallback, through the real
//! topology/layout and display Keep paths. Virtual connectors replace only
//! hardware discovery; no disk or hotplug timing determines these outcomes.

use super::*;

fn configuration(session: &HeadlessSession) -> Vec<DisplayConfiguration> {
    session
        .runtime
        .sorted_surface_keys()
        .into_iter()
        .map(|key| {
            let surface = session.runtime.surface(key).unwrap();
            DisplayConfiguration {
                adaptive_sync: Default::default(),
                enabled: true,
                name: surface.output.name(),
                x: surface.rectangle.x,
                y: surface.rectangle.y,
                mode: display_mode_of(&surface.mode),
                scale_percent: surface.scale_percent,
                primary: surface.primary,
                orientation: surface.orientation,
                mirror_of: surface.mirror_of.clone(),
            }
        })
        .collect()
}

fn keep(session: &mut HeadlessSession, requested: &[DisplayConfiguration]) {
    let persistent = session.runtime.wayland.desktop_persistent_state.clone();
    session
        .runtime
        .begin_display_trial(requested, 15, persistent);
    let DisplayChange::Pending { id, .. } = session.display_change() else {
        panic!("valid arrangement did not start a trial");
    };
    session.runtime.resolve_display_trial(id, true);
    session.wait_for("the exact display Keep receipt", |session| {
        matches!(session.display_change(), DisplayChange::Finished {
            id: finished, outcome: DisplayChangeOutcome::Kept,
        } if finished == id)
    });
}

fn remove(session: &mut HeadlessSession, index: u32) {
    session.runtime.disconnect_output(OutputKey::Virtual(index));
    session.runtime.finish_topology_change().unwrap();
}

fn connect(session: &mut HeadlessSession, index: u32, display: &VirtualDisplay) {
    session
        .runtime
        .connect_virtual_output(index, display)
        .unwrap();
    session.runtime.finish_topology_change().unwrap();
}

#[test]
fn kept_mirror_returns_after_its_source_temporarily_disappears() {
    seeddesk_test_seal::seal_test!();
    let displays = [
        VirtualDisplay::new("A", 1280, 800),
        VirtualDisplay::new("B", 1280, 800),
    ];
    let mut session = HeadlessSession::start(&displays);
    let mut requested = configuration(&session);
    requested[0].mirror_of = Some("B".into());
    requested[0].primary = false;
    requested[1].x = 0;
    requested[1].primary = true;
    keep(&mut session, &requested);
    let stored = session.stored();
    remove(&mut session, 1);
    assert!(session.displays()[0].mirror_of.is_none());
    assert_eq!(session.layout().len(), 1);
    assert_eq!(session.stored(), stored);
    connect(&mut session, 1, &displays[1]);
    let inventory = session.displays();
    assert!(inventory.iter().find(|d| d.name == "B").unwrap().primary);
    assert_eq!(
        inventory
            .iter()
            .find(|d| d.name == "A")
            .unwrap()
            .mirror_of
            .as_deref(),
        Some("B")
    );
    assert_eq!(session.layout()[0], session.layout()[1]);
    assert_eq!(session.client_outputs().len(), 1);
    assert_eq!(
        session.stored(),
        stored,
        "hotplug rewrote accepted preferences"
    );
}

#[test]
fn kept_vertical_layout_returns_after_middle_connector_fallback() {
    seeddesk_test_seal::seal_test!();
    let displays = [
        VirtualDisplay::new("A", 1280, 800),
        VirtualDisplay::new("B", 1280, 800),
        VirtualDisplay::new("C", 1280, 800),
    ];
    let mut session = HeadlessSession::start(&displays);
    let mut requested = configuration(&session);
    for (index, slot) in requested.iter_mut().enumerate() {
        slot.x = 0;
        slot.y = i32::try_from(index).unwrap() * 800;
    }
    keep(&mut session, &requested);
    let stored = session.stored();
    remove(&mut session, 1);
    assert_eq!(session.layout()[1].x, 1280);
    connect(&mut session, 1, &displays[1]);
    assert_eq!(configuration(&session), requested);
    assert_eq!(session.stored(), stored);
}

#[test]
fn a_later_keep_replaces_fallback_intent_without_forgetting_absent_connectors() {
    seeddesk_test_seal::seal_test!();
    let displays = [
        VirtualDisplay::new("A", 1280, 800),
        VirtualDisplay::new("B", 1280, 800),
        VirtualDisplay::new("C", 1280, 800),
    ];
    let mut session = HeadlessSession::start(&displays);
    let mut original = configuration(&session);
    for (index, slot) in original.iter_mut().enumerate() {
        slot.x = 0;
        slot.y = i32::try_from(index).unwrap() * 800;
    }
    keep(&mut session, &original);
    remove(&mut session, 1);
    let later = configuration(&session);
    keep(&mut session, &later);
    let stored = session.stored();
    assert_eq!(
        session.runtime.desktop_store.display("B"),
        Some(&original[1])
    );
    connect(&mut session, 1, &displays[1]);
    // A and C's later horizontal choice remains part of the now-valid layout.
    let current = configuration(&session);
    assert_eq!((current[2].x, current[2].y), (1280, 0));
    assert_eq!(session.stored(), stored);
    remove(&mut session, 1);
    assert_eq!(configuration(&session), later);
}

#[test]
fn returning_mode_changes_do_not_discard_independent_saved_positions() {
    seeddesk_test_seal::seal_test!();
    let mut session = HeadlessSession::start(&[
        VirtualDisplay::new("A", 1280, 800),
        VirtualDisplay::new("B", 1280, 800),
    ]);
    let mut requested = configuration(&session);
    requested[1].x = 0;
    requested[1].y = 800;
    keep(&mut session, &requested);
    let stored = session.stored();
    remove(&mut session, 1);
    connect(&mut session, 1, &VirtualDisplay::new("B", 1024, 768));
    let current = configuration(&session);
    assert_eq!((current[1].x, current[1].y), (0, 800));
    assert_eq!(current[1].mode.width, 1024);
    assert_eq!(
        session.stored(),
        stored,
        "unsupported saved mode was overwritten"
    );
}
