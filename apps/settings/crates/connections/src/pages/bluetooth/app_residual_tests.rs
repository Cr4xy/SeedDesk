use super::*;
#[allow(unused_imports)]
use crate::pages::bluetooth::model::{
    DevicePresentation as _, KindPresentation as _, SnapshotPresentation as _,
    StatePresentation as _,
};
use crate::pages::bluetooth::{
    fixture::{self, observe},
    model::ServiceBinding,
};

#[test]
fn adapter_removal_and_reappearance_keep_the_selected_identity_and_device_context() {
    let mut app = fixture::app();
    let mut all = app.snapshot.clone();
    let mut second = all.adapters[0].clone();
    second.path = "/org/bluez/hci1".into();
    all.adapters.push(second);
    let mut device = all.devices[0].clone();
    device.path = "/org/bluez/hci1/device".into();
    device.adapter = "/org/bluez/hci1".into();
    all.devices.push(device);
    observe(&mut app, all.clone());
    app.next_adapter();
    app.selected = Some("/org/bluez/hci1/device".into());
    let mut without_first = all.clone();
    without_first.adapters.remove(0);
    observe(&mut app, without_first);
    assert_eq!(app.adapter().unwrap().path, "/org/bluez/hci1");
    assert_eq!(app.adapter_at(), Some(0));
    assert_eq!(app.selection().unwrap().adapter, "/org/bluez/hci1");
    observe(&mut app, all.clone());
    assert_eq!(app.adapter_at(), Some(1));
    assert_eq!(app.selection().unwrap().adapter, "/org/bluez/hci1");
    let mut without_selected = all.clone();
    without_selected.adapters.pop();
    // A surviving device record cannot become another radio's selection.
    observe(&mut app, without_selected);
    assert!(app.adapter_missing());
    assert!(app.selection().is_none());
    assert!(!app.enabled(Target::Power));
    assert!(!app.enabled(Target::Connect));
    assert!(
        app.enabled(Target::Adapter),
        "one remaining radio can be explicitly chosen"
    );
    observe(&mut app, all.clone());
    assert_eq!(app.adapter_at(), Some(1));
    assert!(
        app.selection().is_none(),
        "a removed selection never returns on its own"
    );
    all.adapters.pop();
    observe(&mut app, all);
    assert!(!super::super::layout::compute(&app)
        .header
        .next_adapter
        .is_empty());
    fixture::press(&mut app, Target::Adapter);
    assert_eq!(app.adapter_at(), Some(0));
}

#[test]
fn reused_paths_on_a_replacement_owner_or_bus_require_a_fresh_adapter_choice() {
    let mut snapshot = fixture::app().snapshot;
    snapshot.owner = ":1.4".into();
    snapshot.binding = ServiceBinding::new("a".repeat(32), ":1.4".into());
    let mut app = App::new(fixture::text());
    observe(&mut app, snapshot.clone());
    app.selected = Some(fixture::MOUSE.into());
    snapshot.owner = ":1.5".into();
    snapshot.binding = ServiceBinding::new("a".repeat(32), ":1.5".into());
    observe(&mut app, snapshot.clone());
    assert!(app.adapter_missing());
    assert!(app.selection().is_none());
    app.next_adapter();
    assert!(app.adapter().is_some());
    snapshot.binding = ServiceBinding::new("b".repeat(32), ":1.5".into());
    observe(&mut app, snapshot);
    assert!(
        app.adapter_missing(),
        "a restarted bus can reuse the unique owner name"
    );
    app.next_adapter();
    assert!(app.adapter().is_some());
    app.update(Update::Discovery {
        owner: ":1.5".into(),
        bus_id: Some("a".repeat(32)),
        adapters: vec!["/org/bluez/hci0".into()],
    });
    assert!(
        !app.searching(),
        "an old bus's receipt does not grant the replacement's lease"
    );
}

#[test]
fn external_discovery_is_not_a_stoppable_search_and_does_not_start_our_timeout() {
    let mut app = fixture::app();
    fixture::discovery_stopped(&mut app);
    assert!(app.adapter().unwrap().discovering);
    assert_eq!(app.search_label(), "Search for devices");
    let now = Instant::now();
    app.tick(now);
    app.tick(now + SEARCH_LIMIT);
    assert!(app.effects.is_empty());
    fixture::press(&mut app, Target::Search);
    assert!(matches!(
        app.effects.as_slice(),
        [Effect::Ask(Ask::Search { on: true, .. })]
    ));
    let ask = match app.effects.pop().unwrap() {
        Effect::Ask(ask) => ask,
        _ => unreachable!(),
    };
    let ticket = app.ordinary_ticket(&ask).unwrap();
    app.update(Update::OrdinarySettled {
        id: ticket.id,
        ask,
        refusal: Some("controlled refusal".into()),
    });
    assert_eq!(app.search_label(), "Search for devices");
}

#[test]
fn an_exact_late_receipt_cannot_complete_an_equal_newer_request() {
    let mut app = fixture::app();
    let ask = Ask::Power {
        adapter: app.adapter().unwrap().path.clone(),
        label: "radio".into(),
        on: false,
    };
    app.request(ask.clone());
    let first = app.ordinary_ticket(&ask).unwrap();
    app.request(ask.clone());
    let second = app.ordinary_ticket(&ask).unwrap();
    app.update(Update::Superseded(first.id));
    app.update(Update::OrdinarySettled {
        id: first.id,
        ask: ask.clone(),
        refusal: None,
    });
    assert!(app
        .requests
        .iter()
        .any(|r| r.id == second.id && r.answered.is_none()));
    app.update(Update::OrdinarySettled {
        id: second.id,
        ask,
        refusal: None,
    });
    assert!(app
        .requests
        .iter()
        .any(|r| r.id == second.id && r.answered.is_some()));
}

#[test]
fn an_adapter_that_disappears_and_returns_revokes_the_held_press() {
    let mut app = fixture::app();
    let original = app.snapshot.clone();
    let (x, y) = fixture::centre_of(&app, Target::Power);
    app.pointer_moved(x, y);
    app.press();
    let mut absent = original.clone();
    absent.adapters.clear();
    observe(&mut app, absent);
    observe(&mut app, original);
    app.release();
    assert!(
        app.effects.is_empty(),
        "the old press grants no authority after removal"
    );
}

#[test]
fn a_released_lease_replaces_its_answered_overlay_even_if_another_window_still_searches() {
    let mut app = fixture::app();
    let ask = Ask::Search {
        adapter: app.adapter().unwrap().path.clone(),
        label: "radio".into(),
        on: true,
    };
    app.request(ask.clone());
    let ticket = app.ordinary_ticket(&ask).unwrap();
    app.update(Update::OrdinarySettled {
        id: ticket.id,
        ask,
        refusal: None,
    });
    fixture::discovery_stopped(&mut app);
    assert!(app.adapter().unwrap().discovering);
    assert!(!app.searching());
    assert_eq!(app.search_label(), "Search for devices");
    assert_ne!(app.status().text, "Searching for devices.");
}
