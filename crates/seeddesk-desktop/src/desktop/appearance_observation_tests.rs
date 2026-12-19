//! Adoption is a generation-owned Client event, not durable-file activity.
use super::*;
use seeddesk_core::clock::harness::HarnessClock;
use std::time::Duration;

struct Reset;

impl Drop for Reset {
    fn drop(&mut self) {
        // Join the real reader before the test's temporary store disappears.
        APPEARANCE_CLIENT.with(|held| *held.borrow_mut() = None);
        visual::adopt(visual::Snapshot::default());
        visual::settle_targets(None);
    }
}

fn observed(displays: &[DesktopDisplay]) -> (visual::Snapshot, String) {
    let WidgetValue::Resource {
        namespace,
        identity,
        incarnation,
        complete,
    } = adopted_appearance_value(displays)
    else {
        panic!("adoption has a resource value")
    };
    assert!(complete);
    assert_eq!(namespace, "appearance.adopted");
    (serde_json::from_str(&identity).unwrap(), incarnation)
}

fn release_poll(displays: &[DesktopDisplay], wanted: &visual::Snapshot) {
    let guard = seeddesk_test_seal::hang_guard::deadline(Duration::from_secs(5));
    while observed(displays).0 != *wanted {
        assert!(
            !seeddesk_test_seal::hang_guard::passed(guard),
            "Client never consumed the retained update"
        );
        poll_appearance();
        thread::yield_now();
    }
}

fn locked_adoption(state: &DesktopState) -> WidgetValue {
    let inventory = shell_ui_inventory(state);
    assert!(inventory.nodes_complete);
    assert_eq!(inventory.nodes_total, Some(inventory.nodes.len()));
    assert!(!inventory.nodes.iter().any(|node| node.role == "background"));
    let overlay = inventory
        .nodes
        .iter()
        .find(|node| node.role == "overlay" && node.label == "Lock screen")
        .unwrap();
    assert_eq!(
        overlay.control_id.as_deref(),
        Some("appearance-lock-background-1")
    );
    let output = &inventory.nodes[overlay.parent.unwrap()];
    assert_eq!(output.role, "output");
    assert_eq!(
        output.control_id.as_deref(),
        Some(format!("output:{}", state.displays[0].name).as_str())
    );
    assert!(matches!(output.value, Some(WidgetValue::Scope { .. })));
    seeddesk_core::widget_inspection::validate_widget_inventory_payload(&inventory).unwrap();
    overlay.value.clone().unwrap()
}

#[test]
fn held_client_adoption_rejects_store_only_updates_and_restoration_until_manual_settling() {
    seeddesk_test_seal::seal_test!();
    let directory = tempfile::tempdir().unwrap();
    let clock = HarnessClock::install(directory.path());
    let _reset = Reset;
    let store = Store::new(directory.path().join("appearance"));
    let before = store.load().unwrap();
    APPEARANCE_CLIENT
        .with(|held| *held.borrow_mut() = Some(visual::Client::new(store.clone()).unwrap()));
    let mut state = crate::desktop::tests::click_focus_state();
    state.windows.clear();
    refresh_scene(&mut state);
    assert_eq!(
        observed(&state.displays),
        (before.clone(), "settled".into())
    );
    let inventory = shell_ui_inventory(&state);
    let background = inventory
        .nodes
        .iter()
        .find(|node| node.role == "background")
        .unwrap();
    assert_eq!(
        background.control_id.as_deref(),
        Some("appearance-background-1")
    );
    assert_eq!(
        background.value,
        Some(adopted_appearance_value(&state.displays))
    );
    assert!(inventory
        .nodes
        .iter()
        .filter(|node| node.role == "output")
        .all(|node| matches!(node.value, Some(WidgetValue::Scope { .. }))));
    seeddesk_core::widget_inspection::validate_widget_inventory_payload(&inventory).unwrap();

    let wanted = store
        .commit(
            0,
            visual::Preferences {
                interface_font: visual::InterfaceFont::Serif,
                text_size: visual::TextSize::from_percent(130),
                ..visual::Preferences::default()
            },
        )
        .unwrap();
    assert_eq!(store.load().unwrap(), wanted);
    // No Client::poll is permitted in this interval. The worker may publish
    // whenever it likes; neither that publication nor unrelated inventory can
    // advance the snapshot held by the actual generation Client.
    assert_eq!(
        observed(&state.displays),
        (before.clone(), "settled".into())
    );
    assert_eq!(shell_ui_inventory(&state).nodes, inventory.nodes);
    release_poll(&state.displays, &wanted);
    assert_eq!(
        observed(&state.displays),
        (wanted.clone(), "settling".into())
    );
    clock.advance(visual::TARGET_SETTLE - Duration::from_micros(1));
    poll_appearance();
    assert_eq!(observed(&state.displays).1, "settling");
    clock.advance(Duration::from_micros(1));
    poll_appearance();
    assert_eq!(
        observed(&state.displays),
        (wanted.clone(), "settled".into())
    );

    lock_desktop(&mut state);
    refresh_scene(&mut state);
    let retained = locked_adoption(&state);
    assert_eq!(retained, adopted_appearance_value(&state.displays));
    seeddesk_atomic_file::write(store.path(), serde_json::to_vec(&before).unwrap()).unwrap();
    assert_eq!(
        locked_adoption(&state),
        retained,
        "a restored store did not reach the locked Client yet"
    );
    assert_eq!(store.load().unwrap(), before);
    assert_eq!(
        observed(&state.displays),
        (wanted, "settled".into()),
        "restoring the file must not manufacture an adopted receipt"
    );
    release_poll(&state.displays, &before);
    assert_eq!(
        observed(&state.displays),
        (before.clone(), "settling".into())
    );
    clock.advance(visual::TARGET_SETTLE);
    poll_appearance();
    assert_eq!(observed(&state.displays), (before, "settled".into()));
    assert_ne!(locked_adoption(&state), retained);
    assert_eq!(
        locked_adoption(&state),
        adopted_appearance_value(&state.displays)
    );
}

#[test]
fn adopted_resource_hides_unadmitted_output_keys_and_oversized_snapshots() {
    seeddesk_test_seal::seal_test!();
    let directory = tempfile::tempdir().unwrap();
    let _reset = Reset;
    let store = Store::new(directory.path().join("appearance"));
    let state = crate::desktop::tests::click_focus_state();
    let unknown = WidgetValue::Resource {
        namespace: String::new(),
        identity: String::new(),
        incarnation: String::new(),
        complete: false,
    };
    assert_eq!(adopted_appearance_value(&state.displays), unknown);
    let mut preferences = visual::Preferences::default();
    preferences
        .outputs
        .insert("/private/user-choice".into(), visual::Background::BuiltIn);
    store.commit(0, preferences.clone()).unwrap();
    APPEARANCE_CLIENT
        .with(|held| *held.borrow_mut() = Some(visual::Client::new(store.clone()).unwrap()));
    assert_eq!(adopted_appearance_value(&state.displays), unknown);
    assert!(
        !serde_json::to_string(&adopted_appearance_value(&state.displays))
            .unwrap()
            .contains("/private/user-choice")
    );

    preferences.outputs.clear();
    let displays: Vec<_> = (0..64)
        .map(|index| {
            let mut display = state.displays[0].clone();
            display.name = format!("Virtual-{index}");
            preferences.outputs.insert(
                display.name.clone(),
                visual::Background::Image {
                    asset: "0123456789abcdef0123456789abcdef".into(),
                    placement: visual::Placement::Fill,
                    position: [500; 2],
                    backing: [0; 3],
                },
            );
            display
        })
        .collect();
    store.commit(1, preferences).unwrap();
    APPEARANCE_CLIENT.with(|held| *held.borrow_mut() = Some(visual::Client::new(store).unwrap()));
    assert_eq!(
        adopted_appearance_value(&displays),
        unknown,
        "a truncated snapshot cannot stand in for complete adoption"
    );
}
