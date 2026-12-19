//! The real SeedTerm Client and inventory, with publication independent of
//! adoption. The detached tab tests no shell, Wayland presentation or PTY.
use super::*;
use crate::test_support::{window, ManualClock};
use seeddesk_app_ui::inventory::Value;
use seeddesk_test_seal::hang_guard;
use seeddesk_ui::appearance::{self as visual, Client, Preferences, Snapshot, Store};
use std::time::Duration;

fn receipt(app: &App, client: &Client) -> (serde_json::Value, String, bool) {
    let inventory = appearance_inventory(app, 128, client);
    assert!(!serde_json::to_string(&inventory)
        .unwrap()
        .contains("PRIVATE_TERMINAL_CONTENT"));
    let terminal = inventory
        .nodes
        .iter()
        .find(|node| node.control_id.as_deref() == Some("seedterm-appearance"))
        .unwrap();
    let Some(Value::Resource {
        namespace,
        identity,
        incarnation,
        complete,
    }) = &terminal.value
    else {
        panic!("the actual terminal node has no appearance receipt")
    };
    assert!(complete);
    assert_eq!(namespace, "appearance.typography");
    assert!(
        !identity.contains("outputs")
            && !identity.contains("background")
            && !identity.contains("asset")
    );
    (
        serde_json::from_str(identity).unwrap(),
        incarnation.clone(),
        terminal.interaction.enabled,
    )
}

fn release(app: &mut App, client: &mut Client, wanted: &Snapshot) {
    // Only a stall guard reads real time. Adoption and settling use the
    // manually advanced clock, independent of the real filesystem watcher.
    let guard = hang_guard::deadline(Duration::from_secs(5));
    while client.snapshot() != wanted {
        assert!(
            !hang_guard::passed(guard),
            "SeedTerm's Client never adopted the update"
        );
        if client.poll(ManualClock::now()) && client.layout_changed() {
            app.appearance_changed();
        }
        std::thread::yield_now();
    }
}

#[test]
fn terminal_receipt_waits_for_its_actual_client_and_releases_only_after_manual_settling() {
    let Some(environment) =
        seeddesk_app_storage::test_support::isolated_test("terminal-appearance")
    else {
        return;
    };
    ManualClock::install(&environment, hang_guard::now());
    let store = Store::new(environment.root.join("appearance"));
    let before = store.load().unwrap();
    let mut client = Client::new(store.clone()).unwrap();
    let mut app = window();
    app.tab_mut()
        .unwrap()
        .screen
        .feed(b"PRIVATE_TERMINAL_CONTENT");
    let initial = receipt(&app, &client);
    assert_eq!(
        initial.0,
        serde_json::json!({
            "schema": 1, "revision": 0, "accent": "original", "interface_font": "original",
            "monospace_font": "regular", "text_size": 100,
        })
    );
    assert_eq!(initial.1, "settled");
    assert!(initial.2);
    let original_size = app.text_size;
    let wanted = store
        .commit(
            0,
            Preferences {
                interface_font: visual::InterfaceFont::Serif,
                text_size: visual::TextSize::from_percent(130),
                ..Preferences::default()
            },
        )
        .unwrap();
    // Holding Client::poll is a deterministic consumer delay. Even if the
    // worker has published, a settings-file read cannot satisfy this receipt.
    assert_eq!(store.load().unwrap(), wanted);
    assert_eq!(receipt(&app, &client), initial);
    assert_eq!(app.text_size, original_size);
    release(&mut app, &mut client, &wanted);
    let adopted = receipt(&app, &client);
    assert_eq!(adopted.0["revision"], 1);
    assert_eq!(adopted.0["text_size"], 130);
    assert_eq!(adopted.0["interface_font"], "serif");
    assert_eq!(adopted.1, "settling");
    assert!(!adopted.2);
    assert!(
        app.text_size > original_size,
        "the actual pane was not relaid out"
    );
    ManualClock::advance(visual::TARGET_SETTLE - Duration::from_micros(1));
    client.poll(ManualClock::now());
    assert_eq!(receipt(&app, &client).1, "settling");
    ManualClock::advance(Duration::from_micros(1));
    client.poll(ManualClock::now());
    assert_eq!(receipt(&app, &client).1, "settled");
    assert!(receipt(&app, &client).2);

    seeddesk_atomic_file::write(store.path(), serde_json::to_vec(&before).unwrap()).unwrap();
    assert_eq!(
        receipt(&app, &client).0,
        adopted.0,
        "the restored store bypassed the held Client"
    );
    release(&mut app, &mut client, &before);
    assert_eq!(receipt(&app, &client).1, "settling");
    ManualClock::advance(visual::TARGET_SETTLE);
    client.poll(ManualClock::now());
    assert_eq!(receipt(&app, &client), initial);
    assert_eq!(app.text_size, original_size);
    assert_eq!(
        app.tabs.len(),
        1,
        "adoption replaced the retained terminal tab"
    );
    drop(client); // Join the filesystem worker before the private home retires.
}
