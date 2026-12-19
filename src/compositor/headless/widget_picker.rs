//! The desktop picker across its real Wayland and generation boundaries.
//! The provider supplies only surface-local widgets; the broker authenticates
//! their window and the generation prepends context, walks and owns the click.

use super::probe::*;
use super::*;
use crate::widget_inspection::{
    WidgetInspectionPayload, WidgetNode, WidgetRegion, WidgetSelection, WidgetSource,
    WidgetSourcePurpose,
};
use smithay::backend::input::{Axis, AxisSource};
use smithay::input::pointer::AxisFrame;

fn hierarchy() -> WidgetInspectionPayload {
    let sources = (1..=4)
        .map(|line| WidgetSource {
            build_id: "provider-revision".to_owned(),
            file: format!("fixtures/{}/widget.rs", "nested_".repeat(40)),
            line,
            column: 1,
            purpose: WidgetSourcePurpose::Definition,
        })
        .collect::<Vec<_>>();
    WidgetInspectionPayload {
        build_id: "provider-revision".to_owned(),
        nodes: [
            (
                "Client root",
                "window",
                Rect {
                    x: 0,
                    y: 0,
                    width: 500,
                    height: 300,
                },
            ),
            (
                "Header",
                "container",
                Rect {
                    x: 0,
                    y: 0,
                    width: 500,
                    height: 100,
                },
            ),
            (
                "Point at...",
                "button",
                Rect {
                    x: 50,
                    y: 25,
                    width: 150,
                    height: 50,
                },
            ),
        ]
        .into_iter()
        .map(|(label, role, rectangle)| WidgetNode {
            label: label.to_owned(),
            role: role.to_owned(),
            interactive: role == "button",
            sources: sources.clone(),
            region: WidgetRegion::logical(rectangle),
        })
        .collect(),
    }
}

fn start() -> (HeadlessSession, Probe, usize, u64, Rect) {
    let mut session = HeadlessSession::start(&[VirtualDisplay::new("Virtual-1", 1400, 900)]);
    let mut client = session.connect_as(ProbeIdentity::new("mutator", 100));
    let window = client.create_window(&mut session, "Pointing client", (500, 300), None);
    let canonical = session.window_id("Pointing client");
    let rectangle = session.client_rectangle(canonical);
    client.offer_widget_inspection(&mut session, window, hierarchy());
    session.move_pointer(crate::model::Point {
        x: f64::from(rectangle.x + 100),
        y: f64::from(rectangle.y + 50),
    });
    session.roundtrip(&mut client);
    client.state.events.clear();
    (session, client, window, canonical, rectangle)
}

fn standing(session: &mut HeadlessSession) -> Option<WidgetSelection> {
    let generation = session.generation_state();
    let picker = &generation["widget_picker"];
    (!picker.is_null()).then(|| WidgetSelection {
        inspection: serde_json::from_value(picker["inspection"].clone()).expect("a hierarchy"),
        window: serde_json::from_value(picker["window"].clone()).expect("a canonical window"),
        selected: serde_json::from_value(picker["selected"].clone()).expect("a selected depth"),
    })
}

fn await_hierarchy(session: &mut HeadlessSession, client: &mut Probe) -> WidgetSelection {
    session.wait_for(
        "the real client's hierarchy to replace the desktop context",
        |session| {
            session.roundtrip(client);
            standing(session).is_some_and(|selection| {
                selection
                    .inspection
                    .nodes
                    .last()
                    .is_some_and(|node| node.label == "Point at...")
            })
        },
    );
    standing(session).unwrap()
}

fn no_picker_input(client: &Probe) {
    assert!(
        client
            .state
            .events
            .iter()
            .all(|event| !matches!(event, ProbeEvent::Button { .. } | ProbeEvent::Key { .. })),
        "the modal picker leaked input to its client: {:?}",
        client.state.events
    );
}

#[test]
fn a_client_hierarchy_is_authenticated_walked_and_delivered_without_leaking_the_click() {
    seeddesk_test_seal::seal_test!();
    let (mut session, mut client, window, canonical, rectangle) = start();
    let pick = client.pick_widget(&mut session);
    let leaf = await_hierarchy(&mut session, &mut client);
    assert_eq!(client.state.widget_queries.len(), 1);
    let (queried_window, _, x, y) = client.state.widget_queries[0];
    assert_eq!((queried_window, x, y), (window, 100.0, 50.0));
    assert_eq!(leaf.window, Some(canonical));
    assert_eq!(leaf.inspection.application_id, "mutator");
    assert_eq!(leaf.inspection.build_id, "provider-revision");
    let ancestors = leaf.inspection.desktop_ancestors;
    assert_eq!(
        leaf.inspection.nodes[..ancestors]
            .iter()
            .map(|node| node.role.as_str())
            .collect::<Vec<_>>(),
        ["output", "window"],
        "the generation must identify the display and canonical window above the client hierarchy"
    );
    assert_eq!(
        leaf.inspection.nodes.len(),
        ancestors + hierarchy().nodes.len()
    );
    assert_eq!(leaf.selected, leaf.inspection.nodes.len() - 1);
    for (actual, local) in leaf.inspection.nodes[ancestors..]
        .iter()
        .zip(hierarchy().nodes)
    {
        assert_eq!(actual.label, local.label);
        assert_eq!(actual.sources, local.sources);
        let local_rect = local.region.spans[0].rectangle;
        let unit = crate::desktop_protocol::SCENE_UNITS_PER_PIXEL;
        assert_eq!(
            actual.region,
            WidgetRegion::logical(Rect {
                x: rectangle.x + local_rect.x / unit,
                y: rectangle.y + local_rect.y / unit,
                width: local_rect.width / unit,
                height: local_rect.height / unit,
            })
        );
    }

    session.tap(103); // Up chooses the parent.
    assert_eq!(standing(&mut session).unwrap().selected, leaf.selected - 1);
    session.tap(108); // Down restores the leaf.
    assert_eq!(standing(&mut session), Some(leaf.clone()));
    let (time, _) = session.input_time();
    session.inject(InputMessage::PointerAxis {
        frame: AxisFrame::new(time)
            .source(AxisSource::Wheel)
            .value(Axis::Vertical, -15.0),
    });
    assert_eq!(standing(&mut session).unwrap().selected, leaf.selected - 1);
    let (time, _) = session.input_time();
    session.inject(InputMessage::PointerAxis {
        frame: AxisFrame::new(time)
            .source(AxisSource::Wheel)
            .value(Axis::Vertical, 15.0),
    });
    assert_eq!(standing(&mut session), Some(leaf.clone()));
    session.roundtrip(&mut client);
    assert_eq!(
        client.state.widget_queries.len(),
        1,
        "walking asked the client for a replacement hierarchy"
    );

    session.button(true);
    session.roundtrip(&mut client);
    assert!(
        client.state.widget_picks[pick].answer.is_none(),
        "the pick completed before its confirming release"
    );
    assert!(standing(&mut session).is_some());
    session.button(false);
    session.roundtrip(&mut client);
    assert_eq!(client.state.widget_picks[pick].answer, Some(Ok(leaf)));
    assert!(
        client.state.widget_picks[pick].chunks > 0,
        "the long hierarchy never crossed the chunked result path"
    );
    assert!(standing(&mut session).is_none());
    no_picker_input(&client);
    client.destroy_widget_pick(&mut session, pick);

    // A synchronized positive completion fences the absence above. The same
    // client's next ordinary press and key must arrive after the modal claim.
    session.click(middle(rectangle));
    session.tap(30);
    session.roundtrip(&mut client);
    assert!(client.last_press().is_some());
    assert!(client.keys().contains(&(30, true)));
}

#[test]
fn busy_cancelled_and_destroyed_picks_release_the_modal_claim_without_attaching() {
    seeddesk_test_seal::seal_test!();
    let (mut session, mut client, _, _, rectangle) = start();
    let first = client.pick_widget(&mut session);
    await_hierarchy(&mut session, &mut client);
    let busy = client.pick_widget(&mut session);
    assert_eq!(
        client.state.widget_picks[busy].answer,
        Some(Err("Another desktop picker is already in use.".to_owned()))
    );
    assert!(client.state.widget_picks[first].answer.is_none());
    session.tap(1); // Escape cancels the original.
    session.roundtrip(&mut client);
    assert_eq!(
        client.state.widget_picks[first].answer,
        Some(Err("cancelled".to_owned()))
    );
    assert!(standing(&mut session).is_none());
    no_picker_input(&client);
    client.destroy_widget_pick(&mut session, first);
    client.destroy_widget_pick(&mut session, busy);

    let abandoned = client.pick_widget(&mut session);
    await_hierarchy(&mut session, &mut client);
    client.destroy_widget_pick(&mut session, abandoned);
    assert!(standing(&mut session).is_none());
    assert!(client.state.widget_picks[abandoned].answer.is_none());
    session.click(middle(rectangle));
    session.roundtrip(&mut client);
    assert!(
        client.last_press().is_some(),
        "destroying the picker left its input claim behind"
    );
}

#[test]
fn a_geometrically_invalid_provider_answer_falls_back_and_the_same_client_can_pick_again() {
    seeddesk_test_seal::seal_test!();
    let (mut session, mut client, window, canonical, _) = start();
    let mut invalid = hierarchy();
    invalid.nodes.last_mut().unwrap().region = WidgetRegion::logical(Rect {
        x: 400,
        y: 200,
        width: 10,
        height: 10,
    });
    client.offer_widget_inspection(&mut session, window, invalid);
    let failed = client.pick_widget(&mut session);
    session.roundtrip(&mut client);
    let fallback = standing(&mut session).unwrap();
    assert_eq!(fallback.window, Some(canonical));
    assert_eq!(
        fallback.inspection.nodes.len(),
        fallback.inspection.desktop_ancestors,
        "an invalid client answer entered the selection"
    );
    session.tap(28);
    session.roundtrip(&mut client);
    assert_eq!(client.state.widget_picks[failed].answer, Some(Ok(fallback)));
    client.destroy_widget_pick(&mut session, failed);

    client.offer_widget_inspection(&mut session, window, hierarchy());
    let valid = client.pick_widget(&mut session);
    let leaf = await_hierarchy(&mut session, &mut client);
    session.tap(28);
    session.roundtrip(&mut client);
    assert_eq!(client.state.widget_picks[valid].answer, Some(Ok(leaf)));
    client.destroy_widget_pick(&mut session, valid);
}

#[test]
fn retained_completed_and_refused_objects_never_occupy_or_cancel_the_active_picker() {
    seeddesk_test_seal::seal_test!();
    let (mut session, mut client, _, _, _) = start();
    let first = client.pick_widget(&mut session);
    await_hierarchy(&mut session, &mut client);
    for _ in 0..64 {
        let refused = client.pick_widget(&mut session);
        assert!(matches!(
            client.state.widget_picks[refused].answer,
            Some(Err(_))
        ));
        let refused = client.pick_window_process(&mut session);
        assert!(matches!(
            client.state.window_process_picks[refused],
            Some(Err(_))
        ));
        assert!(matches!(
            session.runtime.wayland.active_desktop_pick,
            Some(ActiveDesktopPick::Widget(_))
        ));
    }
    session.tap(keys::ESCAPE);
    session.roundtrip(&mut client);
    assert!(session.runtime.wayland.active_desktop_pick.is_none());
    assert!(matches!(
        client.state.widget_picks[first].answer,
        Some(Err(_))
    ));

    // Old resources remain valid protocol objects, without remaining in an
    // active inventory. Destroying them cannot cancel this later pick.
    let current = client.pick_window_process(&mut session);
    assert!(matches!(
        session.runtime.wayland.active_desktop_pick,
        Some(ActiveDesktopPick::WindowProcess(_))
    ));
    for old in 0..client.state.widget_picks.len() {
        client.destroy_widget_pick(&mut session, old);
    }
    for old in 0..current {
        client.destroy_window_process_pick(&mut session, old);
    }
    session.roundtrip(&mut client);
    assert!(client.state.window_process_picks[current].is_none());
    assert!(session.runtime.wayland.active_desktop_pick.is_some());
    assert_eq!(
        session.standing_picker_purpose(),
        "window_process",
        "the desktop is not standing the process picker this program still holds"
    );
    client.destroy_window_process_pick(&mut session, current);
    session.roundtrip(&mut client);
    assert!(session.runtime.wayland.active_desktop_pick.is_none());
    session.wait_for(
        "the desktop to close the picker its program abandoned",
        |session| session.generation_state()["widget_picker"].is_null(),
    );
    let final_pick = client.pick_widget(&mut session);
    await_hierarchy(&mut session, &mut client);
    session.tap(keys::ESCAPE);
    session.roundtrip(&mut client);
    assert!(matches!(
        client.state.widget_picks[final_pick].answer,
        Some(Err(_))
    ));
    client.destroy_widget_pick(&mut session, final_pick);
}

/// A pick grabs pointer and keyboard from every program until it ends, so only Mutator (widgets)
/// and Task Manager with Mutator (window process) may start one; other programs, desktop-launched
/// or not, are refused immediately without changing desktop state.
#[test]
fn only_the_mutator_points_at_widgets_and_only_task_manager_finds_a_window_s_process() {
    seeddesk_test_seal::seal_test!();
    assert_ne!(
        unsafe { libc::geteuid() },
        0,
        "the administrator may always pick, so this test must not run as user 0"
    );
    let mut session = HeadlessSession::start(&[VirtualDisplay::new("Virtual-1", 1400, 900)]);
    let refused = |session: &mut HeadlessSession, program: &mut Probe| {
        let pick = program.pick_widget(session);
        assert!(
            matches!(
                &program.state.widget_picks[pick].answer,
                Some(Err(reason)) if reason.contains("Only the Mutator")
            ),
            "a program other than the Mutator started a widget pick: {:?}",
            program.state.widget_picks[pick].answer
        );
        let process = program.pick_window_process(session);
        assert!(
            matches!(
                &program.state.window_process_picks[process],
                Some(Err(reason)) if reason.contains("Only Task Manager")
            ),
            "a program other than Task Manager picked a window's process: {:?}",
            program.state.window_process_picks[process]
        );
        assert!(session.runtime.wayland.active_desktop_pick.is_none());
        // The desktop's one standing picker serves widget and window picks
        // alike, so neither refused request left any picker standing.
        assert!(session.generation_state()["widget_picker"].is_null());
    };
    let mut launched = session.connect_as(ProbeIdentity::new("notepad", 7));
    refused(&mut session, &mut launched);
    let mut unregistered = session.connect();
    refused(&mut session, &mut unregistered);

    let mut task = session.connect_as(ProbeIdentity::new("task-manager", 8));
    let process = task.pick_window_process(&mut session);
    assert!(task.state.window_process_picks[process].is_none());
    assert!(matches!(
        session.runtime.wayland.active_desktop_pick,
        Some(ActiveDesktopPick::WindowProcess(_))
    ));
    session.tap(keys::ESCAPE);
    session.roundtrip(&mut task);
    assert!(session.runtime.wayland.active_desktop_pick.is_none());
    let pick = task.pick_widget(&mut session);
    assert!(
        matches!(&task.state.widget_picks[pick].answer, Some(Err(_))),
        "Task Manager started a widget pick"
    );
    assert!(session.runtime.wayland.active_desktop_pick.is_none());
}

#[test]
fn point_at_keeps_underlying_window_hover_motion_while_blocking_primary_press() {
    seeddesk_test_seal::seal_test!();
    let (mut session, mut client, window, _canonical, rectangle) = start();
    let pick = client.pick_widget(&mut session);
    let _leaf = await_hierarchy(&mut session, &mut client);
    assert_eq!(
        session.runtime.wayland.desktop_appearance.scene_plane,
        ScenePlane::Inspection,
        "Point at… must stand on the Inspection plane"
    );

    client.forget_events(&mut session);
    let first = crate::model::Point {
        x: f64::from(rectangle.x + 120),
        y: f64::from(rectangle.y + 60),
    };
    let second = crate::model::Point {
        x: f64::from(rectangle.x + 140),
        y: f64::from(rectangle.y + 70),
    };
    session.move_pointer(first);
    session.move_pointer(second);
    session.roundtrip(&mut client);
    let motions = client
        .state
        .events
        .iter()
        .filter(|event| matches!(event, ProbeEvent::PointerAt { window: w, .. } if *w == window))
        .count();
    assert!(
        motions >= 2,
        "the window under Point at… must keep receiving pointer motion on Inspection: {:?}",
        client.state.events
    );

    // A confirming primary press completes the pick and never reaches the
    // underlying window.
    session.button(true);
    session.button(false);
    session.roundtrip(&mut client);
    assert!(
        matches!(client.state.widget_picks[pick].answer, Some(Ok(_))),
        "the primary press must confirm the pick: {:?}",
        client.state.widget_picks[pick].answer
    );
    no_picker_input(&client);
    client.destroy_widget_pick(&mut session, pick);
}
