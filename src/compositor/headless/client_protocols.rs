//! What an ordinary program is told about where and how it stands, end to end
//! on a headless session: which display each of its surfaces shows on, the
//! keyboard's modifiers and repeat, the whole display given and taken back,
//! and where the desktop places a menu that would not fit.
//!
//! These are the probe's own protocols held against the broker, so that a
//! scenario reading them reads what the broker really said: every one of
//! them is something a real toolkit acts on — a surface's display picks the
//! scale it draws at, the modifiers and the repeat drive its text fields, a
//! fullscreen configure resizes it, and a popup's placement is where its menu
//! is drawn.

use super::probe::*;
use super::*;

/// The shift bit of the XKB modifier mask the broker serializes.
const SHIFT_MASK: u32 = 1;
/// The control bit in the default XKB keymap the probe receives.
const CONTROL_MASK: u32 = 1 << 2;

fn outer(session: &HeadlessSession, window: u64) -> Rect {
    session.window_record(window).rectangle
}

#[test]
fn a_programs_surface_is_told_which_display_it_shows_on_as_it_is_carried_to_another() {
    seeddesk_test_seal::seal_test!();
    let displays = [
        VirtualDisplay::new("Virtual-1", 1280, 800),
        VirtualDisplay::new("Virtual-2", 1024, 768),
    ];
    let configured = serde_json::to_vec(&serde_json::json!({
        "schema": 2,
        "displays": [
            { "name": "Virtual-1", "enabled": true, "x": 0, "y": 0,
              "mode": { "width": 1280, "height": 800, "refresh_mhz": 60000 },
              "scale_percent": 150, "primary": true },
            { "name": "Virtual-2", "enabled": true, "x": 854, "y": 0,
              "mode": { "width": 1024, "height": 768, "refresh_mhz": 60000 },
              "scale_percent": 150, "primary": false }
        ],
        "generation": { "hidden_bars": [] }
    }))
    .unwrap();
    let mut session = HeadlessSession::start_with(HeadlessStart::new(&displays).store(configured));
    let layout = session.layout();
    let (first, second) = (layout[0], layout[1]);
    let mut editor = session.connect_as(ProbeIdentity::new("editor", 1));
    let window = editor.create_window(&mut session, "Editor", (500, 300), None);
    let id = session.window_id("Editor");
    session.roundtrip(&mut editor);
    let mut names = editor.output_names();
    names.sort();
    assert_eq!(names, ["Virtual-1", "Virtual-2"]);
    assert_eq!(
        editor.window_outputs(window),
        BTreeSet::from(["Virtual-1".to_owned()]),
        "the window's surface was not told the one display it stands on"
    );

    // Descendants can be assembled before their root acquires its mapped
    // parent. GetSubsurface announces the inherited output and render scale
    // to the complete tree at that first attachment.
    use ::wayland_client::Proxy;
    let parent = editor.create_surface();
    let child = editor.create_surface();
    let _parent_scale = editor.observe_fractional_scale(&parent);
    let _child_scale = editor.observe_fractional_scale(&child);
    let _child_role = editor.subsurface(&child, &parent);
    session.roundtrip(&mut editor);
    let outputs_before = editor.state.surface_outputs.len();
    let scales_before = editor.state.fractional_scales.len();
    let _parent_role = editor.subsurface(&parent, &editor.window_surface(window));
    session.roundtrip(&mut editor);
    for surface in [&parent, &child] {
        let id = surface.id().protocol_id();
        assert!(editor.state.surface_outputs[outputs_before..].contains(&(
            id,
            "Virtual-1".into(),
            true
        )));
        assert!(editor.state.fractional_scales[scales_before..].contains(&(id, 180)));
    }

    let standing = outer(&session, id);
    let title_bar = session.client_rectangle(id).y - standing.y;
    let grab = point(
        f64::from(standing.x + standing.width / 2),
        f64::from(standing.y + title_bar / 2),
    );
    let travel = f64::from(second.x + 100 - standing.x);
    session.move_pointer(grab);
    session.button(true);
    for step in 1..=16 {
        let done = f64::from(step) / 16.0;
        session.move_pointer(point((grab.x + travel * done).round(), grab.y));
    }
    session.button(false);
    session.roundtrip(&mut editor);
    let carried = outer(&session, id);
    assert!(
        carried.x >= second.x && carried.x + carried.width <= second.x + second.width,
        "the window was not carried wholly onto the second display: {carried:?} beside {first:?}"
    );
    assert_eq!(
        editor.window_outputs(window),
        BTreeSet::from(["Virtual-2".to_owned()]),
        "the carried window's surface was not moved to the display it stands on"
    );
    let told = editor
        .state
        .events
        .iter()
        .filter(|event| {
            matches!(
                event,
                ProbeEvent::SurfaceEnter { .. } | ProbeEvent::SurfaceLeave { .. }
            )
        })
        .cloned()
        .collect::<Vec<_>>();
    assert_eq!(
        told,
        [
            ProbeEvent::SurfaceEnter {
                window,
                output: "Virtual-1".to_owned()
            },
            ProbeEvent::SurfaceLeave {
                window,
                output: "Virtual-1".to_owned()
            },
            ProbeEvent::SurfaceEnter {
                window,
                output: "Virtual-2".to_owned()
            },
        ],
        "the window's surface was told something else of its displays"
    );
}

#[test]
fn a_program_is_told_its_modifiers_repeat_fullscreen_and_where_its_menu_stands() {
    seeddesk_test_seal::seal_test!();
    let mut session = HeadlessSession::start_default();
    let display = session.layout()[0];
    let mut editor = session.connect_as(ProbeIdentity::new("editor", 1));
    let window = editor.create_window(&mut session, "Editor", (600, 400), None);
    let id = session.window_id("Editor");
    let floating = session.client_rectangle(id);
    session.click(middle(floating));
    session.roundtrip(&mut editor);

    let (delay, rate) = session.runtime.wayland.keyboard_repeat;
    assert_eq!(
        editor.state.repeat_info,
        Some((rate, delay)),
        "the program was not told the repeat the broker announces"
    );

    session.key(keys::LEFT_SHIFT, true);
    session.roundtrip(&mut editor);
    let held = editor
        .modifiers()
        .expect("the program was told the modifiers");
    assert_ne!(
        held.0 & SHIFT_MASK,
        0,
        "a held Shift was not told: {held:?}"
    );
    session.key(keys::LEFT_SHIFT, false);
    session.roundtrip(&mut editor);
    let released = editor
        .modifiers()
        .expect("the program was told the modifiers");
    assert_eq!(released.0, 0, "a released Shift was still told held");

    editor.set_fullscreen(&mut session, window);
    let told = editor.configure(window);
    assert!(told.fullscreen);
    assert_eq!((told.width, told.height), (display.width, display.height));
    editor.draw(&mut session, window);
    assert_eq!(session.client_rectangle(id), display);
    editor.unset_fullscreen(&mut session, window);
    assert!(!editor.configure(window).fullscreen);
    editor.draw(&mut session, window);
    assert_eq!(
        session.client_rectangle(id),
        floating,
        "leaving the whole display did not give the window back where it stood"
    );

    let placed = session.client_rectangle(id);
    let width = display.x + display.width - (placed.x + placed.width) + 200;
    let popup = editor.create_popup(
        &mut session,
        window,
        Rect {
            x: placed.width - 1,
            y: 20,
            width: 1,
            height: 1,
        },
        (width, 120),
    );
    let (x, y, popup_width, popup_height) = editor.state.popups[popup]
        .placed
        .expect("the desktop placed the menu");
    assert_eq!((popup_width, popup_height), (width, 120));
    let left = placed.x + x;
    assert!(
        left >= display.x && left + popup_width <= display.x + display.width,
        "the menu stands off the display: {left}..{} on {display:?}",
        left + popup_width
    );
    assert!(
        y >= 0 && placed.y + y + popup_height <= display.y + display.height,
        "the menu was moved off its anchor's height: {y}"
    );
    assert!(!editor.state.popups[popup].dismissed);
    editor.close_popup(&mut session, popup);
}

/// A held modifier survives another key's complete lifetime. The broker
/// sends a held repeating key once; its announced repeat schedule belongs to
/// the client, and the final release still reaches that client.
#[test]
fn held_control_and_a_repeating_key_keep_their_lifetimes_at_the_client() {
    seeddesk_test_seal::seal_test!();
    const U: u32 = 22;
    const BACKSPACE: u32 = 14;
    let mut session = HeadlessSession::start_default();
    let (mut editor, _) =
        session.open_window_as(ProbeIdentity::new("editor", 1), "Editor", (600, 400));
    session.click_window_titled("Editor");
    editor.forget_events(&mut session);

    session.key(keys::LEFT_CTRL, true);
    session.roundtrip(&mut editor);
    assert_eq!(editor.modifiers().unwrap().0 & CONTROL_MASK, CONTROL_MASK);
    session.key(U, true);
    session.key(U, false);
    session.advance(Duration::from_secs(2));
    session.roundtrip(&mut editor);
    assert_eq!(
        editor.modifiers().unwrap().0 & CONTROL_MASK,
        CONTROL_MASK,
        "releasing U released the Control still held by the person"
    );
    session.key(keys::LEFT_CTRL, false);
    session.roundtrip(&mut editor);
    assert_eq!(editor.modifiers().unwrap().0, 0);
    assert_eq!(
        editor.keys(),
        [
            (keys::LEFT_CTRL, true),
            (U, true),
            (U, false),
            (keys::LEFT_CTRL, false)
        ]
    );

    editor.forget_events(&mut session);
    let (rate, delay) = editor
        .state
        .repeat_info
        .expect("the client was given a repeat schedule");
    assert!(
        rate > 0 && delay > 0,
        "the desktop disabled ordinary key repeat"
    );
    session.key(BACKSPACE, true);
    session.advance(Duration::from_millis(u64::try_from(delay).unwrap()) + Duration::from_secs(2));
    session.roundtrip(&mut editor);
    assert_eq!(
        editor.keys(),
        [(BACKSPACE, true)],
        "the broker synthesized client-owned repeats or released a held key"
    );
    session.key(BACKSPACE, false);
    session.advance(Duration::from_secs(2));
    session.roundtrip(&mut editor);
    assert_eq!(
        editor.keys(),
        [(BACKSPACE, true), (BACKSPACE, false)],
        "the balanced Backspace hold did not end at the client"
    );
}

#[test]
fn an_inventory_provider_keeps_its_exact_evidence_and_reports_an_incomplete_prefix() {
    use crate::desktop_protocol::SCENE_UNITS_PER_PIXEL;
    use crate::widget_inspection::{
        widget_payload_parts, UiInventorySourceStatus, WidgetInteractionState, WidgetInventoryNode,
        WidgetInventoryPayload, WidgetRegion, WidgetSource, WidgetSourcePurpose,
    };
    seeddesk_test_seal::seal_test!();
    let mut session = HeadlessSession::start_default();
    let mut provider = session.connect_as(ProbeIdentity::new("inventory-fixture", 1));
    let window = provider.create_window(&mut session, "Inventory", (600, 400), None);
    let id = session.window_id("Inventory");
    let rectangle = Rect {
        x: 20,
        y: 40,
        width: 160,
        height: 32,
    };
    let build = "headless-inventory-build";
    let nodes = (0..48)
        .map(|index| WidgetInventoryNode {
            control_id: Some(format!("control-{index}")),
            value: None,
            parent: (index > 0).then_some(0),
            label: format!("Published control {index}"),
            role: if index == 0 { "container" } else { "button" }.to_owned(),
            interaction: WidgetInteractionState {
                interactive: index > 0,
                enabled: true,
                supports_press: index > 0,
                focused: Some(false),
                checked: None,
                selected: Some(index == 1),
                expanded: None,
            },
            sources: vec![WidgetSource {
                purpose: WidgetSourcePurpose::Action,
                file: "apps/inventory-fixture/src/controls.rs".to_owned(),
                line: 7,
                column: 11,
                build_id: build.to_owned(),
            }],
            region: WidgetRegion::logical(if index == 0 {
                Rect {
                    x: 0,
                    y: 0,
                    width: 600,
                    height: 400,
                }
            } else {
                rectangle
            }),
        })
        .collect::<Vec<_>>();
    let mut payload = WidgetInventoryPayload {
        authentication: None,
        build_id: build.to_owned(),
        nodes_total: Some(nodes.len()),
        nodes_complete: true,
        nodes,
    };
    assert!(
        widget_payload_parts(&serde_json::to_string(&payload).unwrap()).len() > 1,
        "the test must cross the provider's chunked wire path"
    );
    provider.offer_widget_inventory(&mut session, window, payload.clone());
    let collect = |session: &mut HeadlessSession, provider: &mut Probe| {
        let (received, _reader) = session.runtime.request_ui_inventory();
        let mut answer = None;
        session.wait_for(
            "the participating provider's complete inventory reply",
            |session| {
                session.roundtrip(provider);
                match received.try_recv() {
                    Ok(GenerationControlResponse::Inventory { inventory, .. }) => {
                        answer = Some(inventory)
                    }
                    Ok(GenerationControlResponse::Rejected { reason, .. }) => {
                        panic!("the inventory collector refused its provider: {reason}")
                    }
                    Ok(_) => panic!("the inventory collector answered with a different response"),
                    Err(mpsc::TryRecvError::Empty) => {}
                    Err(mpsc::TryRecvError::Disconnected) => {
                        panic!("the inventory collector disappeared")
                    }
                }
                answer.is_some()
            },
        );
        answer.unwrap()
    };
    let inventory = collect(&mut session, &mut provider);
    assert_eq!(inventory.schema, 1);
    assert!(
        inventory.complete && inventory.sources_complete,
        "{inventory:#?}"
    );
    assert_eq!(inventory.sources_total, inventory.sources.len());
    assert_eq!(inventory.sources[0].application_id, "seeddesk-desktop");
    assert_eq!(inventory.sources[0].window, None);
    let source = inventory
        .sources
        .iter()
        .find(|source| source.window == Some(id))
        .expect("the canonical application window is in the inventory");
    assert_eq!(source.application_id, "inventory-fixture");
    assert_eq!(source.status, UiInventorySourceStatus::Complete);
    assert_eq!(source.build_id.as_deref(), Some(build));
    assert!(source.nodes_complete);
    assert_eq!(source.nodes_total, Some(payload.nodes.len()));
    let origin = session.client_rectangle(id);
    for (published, collected) in payload.nodes.iter().zip(&source.nodes) {
        let mut expected = published.clone();
        for span in &mut expected.region.spans {
            span.rectangle.x += origin.x * SCENE_UNITS_PER_PIXEL;
            span.rectangle.y += origin.y * SCENE_UNITS_PER_PIXEL;
        }
        assert_eq!(
            *collected, expected,
            "the collector changed the provider's evidence"
        );
    }
    assert_eq!(source.nodes.len(), payload.nodes.len());
    assert!(provider
        .state
        .widget_inventory_requests
        .iter()
        .all(|(asked_window, limit)| *asked_window == window
            && usize::try_from(*limit).unwrap() >= payload.nodes.len()));

    // A pointer aimed from the collected scene region lands in the provider's
    // own local region. The application's tests prove what its control does.
    provider.forget_events(&mut session);
    let advertised = source.nodes[1].region.spans[0].rectangle;
    let units = f64::from(SCENE_UNITS_PER_PIXEL);
    session.click(point(
        f64::from(advertised.x + advertised.width / 2) / units,
        f64::from(advertised.y + advertised.height / 2) / units,
    ));
    session.roundtrip(&mut provider);
    assert!(provider.state.events.iter().any(|event| matches!(event,
        ProbeEvent::PointerAt { window: target, x, y } if *target == window
        && *x == f64::from(rectangle.x + rectangle.width / 2)
        && *y == f64::from(rectangle.y + rectangle.height / 2))));
    assert!(provider
        .state
        .events
        .iter()
        .any(|event| matches!(event, ProbeEvent::Button { pressed: true, .. })));
    assert!(provider
        .state
        .events
        .iter()
        .any(|event| matches!(event, ProbeEvent::Button { pressed: false, .. })));

    payload.nodes.truncate(2);
    payload.nodes_complete = false;
    provider.offer_widget_inventory(&mut session, window, payload.clone());
    let truncated = collect(&mut session, &mut provider);
    assert!(!truncated.complete && truncated.sources_complete);
    let source = truncated
        .sources
        .iter()
        .find(|source| source.window == Some(id))
        .unwrap();
    assert_eq!(source.status, UiInventorySourceStatus::Truncated);
    assert!(!source.nodes_complete);
    assert_eq!(source.nodes_total, Some(48));
    assert_eq!(source.nodes.len(), 2);
}

/// Guards against torn UI inventories during footage recording when a newly launched program (e.g.,
/// from File Explorer) maps a window mid-collection; the broker refuses the torn pass and retries.
#[test]
fn an_inventory_torn_by_a_window_shown_meanwhile_is_collected_again() {
    use crate::widget_inspection::{
        WidgetInteractionState, WidgetInventoryNode, WidgetInventoryPayload, WidgetRegion,
        WidgetSource, WidgetSourcePurpose,
    };
    seeddesk_test_seal::seal_test!();
    let mut session = HeadlessSession::start_default();
    let mut provider = session.connect_as(ProbeIdentity::new("inventory-fixture", 1));
    let window = provider.create_window(&mut session, "Inventory", (600, 400), None);
    let build = "headless-inventory-build";
    let payload = WidgetInventoryPayload {
        authentication: None,
        build_id: build.to_owned(),
        nodes_total: Some(1),
        nodes_complete: true,
        nodes: vec![WidgetInventoryNode {
            control_id: Some("only".to_owned()),
            value: None,
            parent: None,
            label: "Published control".to_owned(),
            role: "button".to_owned(),
            interaction: WidgetInteractionState {
                interactive: true,
                enabled: true,
                supports_press: true,
                focused: Some(false),
                checked: None,
                selected: None,
                expanded: None,
            },
            sources: vec![WidgetSource {
                purpose: WidgetSourcePurpose::Action,
                file: "apps/inventory-fixture/src/controls.rs".to_owned(),
                line: 7,
                column: 11,
                build_id: build.to_owned(),
            }],
            region: WidgetRegion::logical(Rect {
                x: 20,
                y: 40,
                width: 160,
                height: 32,
            }),
        }],
    };
    provider.offer_widget_inventory(&mut session, window, payload);
    let mut late = session.connect_as(ProbeIdentity::new("late-fixture", 2));
    let mut shown = false;
    let inventory = session.ui_inventory_between(|session| {
        if !std::mem::replace(&mut shown, true) {
            late.create_window(session, "Late", (300, 200), None);
        }
        session.roundtrip(&mut provider);
    });
    let late_window = session.window_id("Late");
    assert!(
        inventory
            .sources
            .iter()
            .any(|source| source.window == Some(late_window)),
        "the inventory collected again names the window shown meanwhile: {inventory:#?}"
    );
    assert!(
        inventory
            .sources
            .iter()
            .flat_map(|source| &source.nodes)
            .any(|node| node.label == "Published control"),
        "the provider's controls are in the inventory collected again"
    );
    assert!(
        provider.state.widget_inventory_requests.len() >= 2,
        "the first collection was refused and a second one asked the provider again"
    );
}
