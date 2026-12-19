use super::*;
use crate::desktop_protocol::{SceneRect, WindowFrame};

fn point(x: f64, y: f64) -> crate::model::Point {
    crate::model::Point { x, y }
}

fn two_outputs() -> [Rect; 2] {
    [rect(0, 0, 1920, 1080), rect(1920, 0, 1920, 1080)]
}

const BOTTOM_RIGHT_ANCHOR: WindowAnchor = WindowAnchor {
    horizontal: HorizontalAnchor::Right,
    vertical: VerticalAnchor::Bottom,
};

#[test]
fn removing_a_window_immediately_owes_the_generation_a_reconciliation() {
    let mut windows = vec![3, 5, 8];
    let mut windows_changed = false;
    let mut state_revision = 11;

    let removed =
        remove_canonical_window(&mut windows, &mut windows_changed, &mut state_revision, 1);

    assert_eq!(removed, 5);
    assert_eq!(windows, [3, 8]);
    assert!(
        windows_changed,
        "a removed client surface must recompose its generation-owned chrome before the next frame"
    );
    assert_eq!(state_revision, 12);
}

#[test]
fn one_client_hears_its_own_windows_in_the_order_the_desktop_draws_them() {
    let windows = [("lower", true), ("other client", true), ("upper", true)];

    let order = client_windows_front_to_back(
        &windows,
        |window| window.0 != "other client",
        |window| window.1,
    )
    .copied()
    .collect::<Vec<_>>();

    assert_eq!(
        order,
        [("upper", true), ("lower", true)],
        "a server is told its own windows front to back, and hears nothing about another client's"
    );
}

#[test]
fn a_withheld_window_stands_behind_every_window_the_desktop_is_showing() {
    // The middle window is one the generation put away — another virtual
    // desktop's, say. Its X window stays mapped, so its server would go on
    // handing it the pointer inside the window standing in front of it.
    let windows = [("front", true), ("away", false), ("top", true)];

    let order = client_windows_front_to_back(&windows, |_| true, |window| window.1)
        .copied()
        .collect::<Vec<_>>();

    assert_eq!(
        order,
        [("top", true), ("front", true), ("away", false)],
        "a window the desktop is withholding must come behind every window it is showing"
    );
}

pub(super) fn application_identity(
    application_id: &str,
    launch_pid: u32,
) -> ApplicationConnectionIdentity {
    ApplicationConnectionIdentity {
        application_id: application_id.to_owned(),
        launch_pid,
        instance: DesktopApplicationInstance::Launch {
            serial: u64::from(launch_pid),
        },
        launch_context: 0,
        clipboard_without_focus: false,
        desktop_tools: false,
    }
}

fn application_placement(application: &str, launch_pid: u32, x: i32) -> ApplicationPlacement {
    ApplicationPlacement {
        rectangle: rect(x, 2, 300, 200),
        application: Some(application.to_owned()),
        launch_context: 0,
        launch_pid: Some(launch_pid),
        arrival: WindowArrival::Launched,
        desktop_initiated: true,
        size: LaunchSize::Desktop,
    }
}

#[test]
fn wayland_placement_matches_the_connections_registered_application() {
    let alpha = application_placement("alpha", 101, 10);
    let beta = application_placement("beta", 202, 20);
    let mut pending = VecDeque::from([alpha.clone(), beta.clone()]);

    assert_eq!(
        take_application_placement(&mut pending, Some(&application_identity("beta", 202))),
        beta
    );
    assert_eq!(pending, VecDeque::from([alpha]));
}

#[test]
fn reconnecting_wayland_client_keeps_identity_without_a_launch_placement() {
    let mut pending = VecDeque::new();
    let mut identity = application_identity("mutator", 303);
    identity.launch_context = 73;
    let placement = take_application_placement(&mut pending, Some(&identity));

    assert_eq!(placement.application.as_deref(), Some("mutator"));
    assert_eq!(placement.launch_pid, Some(303));
    assert_eq!(
        placement.launch_context, 73,
        "every later connection from the launch keeps its opaque context"
    );
    assert_eq!(
        placement.rectangle,
        default_application_placement().rectangle
    );
    assert!(pending.is_empty());
}

#[test]
fn only_the_window_a_launch_placed_says_the_desktop_placed_it() {
    let mut launch = application_placement("terminal", 404, 44);
    launch.launch_context = 91;
    let mut pending = VecDeque::from([launch.clone()]);
    let mut identity = application_identity("terminal", 404);
    identity.launch_context = 91;

    let first = take_application_placement(&mut pending, Some(&identity));
    assert_eq!(first.rectangle, launch.rectangle);
    assert_eq!(first.arrival, WindowArrival::Launched);
    assert_eq!(first.launch_context, 91);

    let second = take_application_placement(&mut pending, Some(&identity));
    assert_eq!(second.rectangle, default_application_placement().rectangle);
    assert_eq!(second.arrival, WindowArrival::Opened);
    assert_eq!(
        second.launch_context, 91,
        "consuming the one launch rectangle must not consume launch identity"
    );
    assert_eq!(
        take_application_placement(&mut pending, None).arrival,
        WindowArrival::Opened,
        "a connection belonging to no launch at all never placed anything either"
    );
}

#[test]
fn a_window_nobody_asked_for_is_never_told_a_size() {
    assert_eq!(default_application_placement().size, LaunchSize::Program);
    let mut pending = VecDeque::new();
    assert_eq!(
        take_application_placement(&mut pending, Some(&application_identity("reader", 808))).size,
        LaunchSize::Program,
    );

    let sized = application_placement("terminal", 404, 44);
    let mut pending = VecDeque::from([sized.clone()]);
    let identity = application_identity("terminal", 404);
    assert_eq!(sized.size, LaunchSize::Desktop);
    assert_eq!(
        take_application_placement(&mut pending, Some(&identity)).size,
        LaunchSize::Desktop,
    );
    assert_eq!(
        take_application_placement(&mut pending, Some(&identity)).size,
        LaunchSize::Program,
        "the windows that program opens after the one the launch placed are its own"
    );
}

#[test]
fn a_clients_own_size_is_awaited_exactly_once() {
    // A client the desktop sized was never asked, so nothing is waited for
    // and nothing is ever reported as its own choice.
    assert_eq!(
        ClientSize::STATED,
        ClientSize {
            asked: None,
            awaited: false,
        }
    );
    // A client that has been asked answers by drawing, and everything the
    // broker would declare about its size waits for that.
    assert_eq!(
        ClientSize::AWAITED,
        ClientSize {
            asked: None,
            awaited: true,
        }
    );
    // An X client sized its window before asking to be mapped, so the
    // answer is already there and nothing waits for it.
    let size = WindowSize {
        width: 372,
        height: 528,
    };
    assert_eq!(
        ClientSize::asked(size),
        ClientSize {
            asked: Some(size),
            awaited: false,
        }
    );
}

#[test]
fn a_frame_laid_around_a_client_leaves_it_the_size_it_asked_for() {
    let asked = rect(40, 60, 372, 528);
    for frame in [
        WindowFrame::NONE,
        WindowFrame::top(32),
        WindowFrame {
            top: 30,
            right: 2,
            bottom: 4,
            left: 2,
        },
    ] {
        assert_eq!(
            frame.inset(frame.outset(asked)),
            asked,
            "a window built around a client must hand that client its own rectangle back"
        );
    }
}

#[test]
fn unrelated_wayland_client_cannot_steal_a_pending_launch() {
    let launch = application_placement("terminal", 404, 44);
    for application in [None, Some(application_identity("other", 505))] {
        let mut pending = VecDeque::from([launch.clone()]);
        let placement = take_application_placement(&mut pending, application.as_ref());
        assert_eq!(pending, VecDeque::from([launch.clone()]));
        assert_ne!(placement.rectangle, launch.rectangle);
        assert_eq!(
            placement.application.as_deref(),
            application
                .as_ref()
                .map(|identity| identity.application_id.as_str())
        );
    }
}

#[test]
fn reconnecting_instance_cannot_steal_a_second_same_application_launch() {
    let second_launch = application_placement("mutator", 602, 44);
    let mut pending = VecDeque::from([second_launch.clone()]);

    let reconnect =
        take_application_placement(&mut pending, Some(&application_identity("mutator", 601)));

    assert_eq!(pending, VecDeque::from([second_launch.clone()]));
    assert_eq!(reconnect.application.as_deref(), Some("mutator"));
    assert_eq!(reconnect.launch_pid, Some(601));
    assert_ne!(reconnect.rectangle, second_launch.rectangle);
}

#[test]
fn same_application_launches_take_their_own_placements_out_of_order() {
    let first = application_placement("mutator", 701, 10);
    let second = application_placement("mutator", 702, 20);
    let mut pending = VecDeque::from([first.clone(), second.clone()]);

    assert_eq!(
        take_application_placement(&mut pending, Some(&application_identity("mutator", 702))),
        second
    );
    assert_eq!(
        take_application_placement(&mut pending, Some(&application_identity("mutator", 701))),
        first
    );
    assert!(pending.is_empty());
}

#[test]
fn exited_launch_discards_only_its_exact_pending_placement() {
    let old = application_placement("mutator", 801, 10);
    let exited = application_placement("mutator", 802, 20);
    let other = application_placement("terminal", 802, 30);
    let mut pending = VecDeque::from([old.clone(), exited, other.clone()]);

    assert!(discard_application_placement(
        &mut pending,
        Some("mutator"),
        Some(802)
    ));
    assert_eq!(pending, VecDeque::from([old, other]));
    assert!(!discard_application_placement(
        &mut pending,
        Some("mutator"),
        Some(802)
    ));
}

#[test]
fn repeated_exit_before_map_does_not_accumulate_or_survive_pid_reuse() {
    let mut pending = VecDeque::new();
    for pid in 900..1_900 {
        pending.push_back(application_placement("mutator", pid, pid as i32));
        assert!(discard_application_placement(
            &mut pending,
            Some("mutator"),
            Some(pid)
        ));
        assert!(pending.is_empty());
    }

    let reused = application_placement("mutator", 900, 77);
    pending.push_back(reused.clone());
    assert_eq!(
        take_application_placement(&mut pending, Some(&application_identity("mutator", 900))),
        reused
    );
}

/// One launch is one wait, even when it opens more than one connection/window.
#[test]
fn a_launch_wait_is_measured_in_two_stages_and_ends_once() {
    let mut pending = VecDeque::new();
    assert!(begin_launch_timing(
        &mut pending,
        "terminal",
        "terminal",
        401,
        crate::clock::measurement()
    )
    .is_none());
    assert!(begin_launch_timing(
        &mut pending,
        "terminal",
        "terminal",
        402,
        crate::clock::measurement()
    )
    .is_none());
    let (key, _) = launch_connected(&mut pending, 402).unwrap();
    assert_eq!(key, "terminal");
    assert!(launch_connected(&mut pending, 402).is_none());
    assert_eq!(
        launch_drawn(&mut pending, "terminal", 402).unwrap().0,
        "terminal"
    );
    assert_eq!(
        pending
            .iter()
            .map(|timing| timing.launch_pid)
            .collect::<Vec<_>>(),
        vec![401]
    );
    assert!(launch_drawn(&mut pending, "terminal", 402).is_none());
    assert!(launch_ended(&mut pending, 402).is_none());
}

#[test]
fn installed_programs_keep_distinct_keys_and_exact_out_of_order_launches() {
    let mut pending = VecDeque::new();
    let app_key = |launcher: &str, app_id: &str| {
        launch_measurement_key(
            launcher,
            &LaunchActivationTarget::ApplicationId {
                app_id: app_id.into(),
            },
        )
    };
    let first = app_key("launcher", "org.example.First");
    let second = app_key("launcher", "org.example.Second");
    assert_ne!(first, second);
    assert_eq!(first, app_key("another-launcher", "org.example.First"));
    assert_ne!(first, app_key("launcher", "org.example.first"));
    for stage in ["process", "window", "ended", "lost"] {
        assert!(performance::valid_sample_name(&format!("{first}.{stage}")));
    }
    // This digest also fixes the identity used by the human-readable reader.
    assert_eq!(
        app_key("launcher", "abc"),
        "entry.ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
    );
    assert!(begin_launch_timing(
        &mut pending,
        "launcher",
        &first,
        501,
        crate::clock::measurement()
    )
    .is_none());
    assert!(begin_launch_timing(
        &mut pending,
        "launcher",
        &second,
        503,
        crate::clock::measurement() - Duration::from_secs(2)
    )
    .is_none());
    assert!(launch_drawn(&mut pending, "launcher", 999).is_none());
    assert!(launch_drawn(&mut pending, "other", 503).is_none());
    let (key, elapsed) = launch_drawn(&mut pending, "launcher", 503).unwrap();
    assert_eq!(key, second);
    assert!(elapsed >= Duration::from_secs(2));
    assert_eq!(
        launch_drawn(&mut pending, "launcher", 501).unwrap().0,
        first
    );
    assert!(pending.is_empty());
    assert_eq!(
        launch_measurement_key("notepad", &LaunchActivationTarget::RegisteredApplication),
        "notepad"
    );
    assert_eq!(
        launch_measurement_key("opener", &LaunchActivationTarget::SystemSelectedApplication),
        "opener"
    );
}

/// A full tracker and a process exit are explicit incomplete observations.
#[test]
fn launches_that_never_draw_neither_accumulate_nor_mistime_a_later_window() {
    let mut pending = VecDeque::new();
    let mut displaced = 0;
    for pid in 0..MAX_PENDING_LAUNCH_TIMINGS as u32 * 3 {
        if let Some((key, _)) = begin_launch_timing(
            &mut pending,
            "terminal",
            "terminal",
            pid,
            crate::clock::measurement(),
        ) {
            assert_eq!(key, "terminal");
            displaced += 1;
        }
        assert!(pending.len() <= MAX_PENDING_LAUNCH_TIMINGS);
    }
    assert_eq!(displaced, MAX_PENDING_LAUNCH_TIMINGS * 2);
    assert_eq!(pending.len(), MAX_PENDING_LAUNCH_TIMINGS);
    assert_eq!(
        pending.back().unwrap().launch_pid,
        MAX_PENDING_LAUNCH_TIMINGS as u32 * 3 - 1
    );
    let mut pending = VecDeque::new();
    assert!(begin_launch_timing(
        &mut pending,
        "terminal",
        "terminal",
        601,
        crate::clock::measurement()
    )
    .is_none());
    assert_eq!(launch_ended(&mut pending, 601).unwrap().0, "terminal");
    assert!(launch_ended(&mut pending, 601).is_none());
    assert!(launch_drawn(&mut pending, "terminal", 601).is_none());
}

/// Guards against round-trip answers overwriting live pointer travel during a drag, which made
/// dragged windows require a farther push than a bare cursor.
#[test]
fn a_motion_round_trip_asks_for_no_placement_however_far_the_mouse_travels() {
    let raised_at = point(800.0, 400.0);
    let live = point(812.0, 407.0);
    let event = DesktopEvent::PointerMotion {
        position: raised_at,
    };
    let handed = agreed_desktop_pointer(&event, live);
    assert_eq!(
        handed, live,
        "a motion is answered about where the mouse is now, not where it was a frame ago"
    );
    assert_eq!(
        generation_pointer_placement(handed, handed),
        None,
        "a generation echoing the pointer it was handed must not move the mouse"
    );
}

#[test]
fn a_click_is_answered_about_the_position_the_button_went_down_at() {
    let pressed_at = point(100.0, 200.0);
    let event = DesktopEvent::PointerButton {
        origin: crate::desktop_protocol::PointerButtonOrigin::Native,
        source_time: crate::desktop_protocol::InputTime {
            epoch: 1,
            micros: 1_000_000,
        },
        press_sequence: 1,

        position: pressed_at,
        button: 272,
        state: DesktopPointerButtonState::Pressed,
        target_window: None,
    };
    let handed = agreed_desktop_pointer(&event, point(141.0, 263.0));
    assert_eq!(
        handed, pressed_at,
        "a click belongs to where the mouse stood when it went down"
    );
    assert_eq!(
        generation_pointer_placement(handed, handed),
        None,
        "answering about the press position is not a request to move the mouse back to it"
    );
}

#[test]
fn an_event_that_is_not_the_pointers_is_answered_about_the_live_position() {
    let live = point(5.0, 6.0);
    assert_eq!(
        agreed_desktop_pointer(
            &DesktopEvent::Wake {
                elapsed_micros: 16_000
            },
            live
        ),
        live
    );
}

#[test]
fn a_pointer_the_generation_was_never_handed_places_the_mouse() {
    let handed = point(10.0, 10.0);
    let chosen = point(900.0, 500.0);
    assert_eq!(
        generation_pointer_placement(handed, chosen),
        Some(chosen),
        "a generation may still put the pointer somewhere of its own choosing"
    );
}

#[test]
fn each_scene_plane_states_both_of_the_things_it_decides() {
    // Chrome sits under client popups/tray icons and takes pointer focus; Modal sits above them and
    // takes spans; Inspection stays above while leaving hover-only focus on the client beneath;
    // Exclusive locks both everywhere.
    assert!(!ScenePlane::Chrome.above_clients());
    assert!(ScenePlane::Chrome.claims_pointer_focus());
    assert!(!ScenePlane::Chrome.cuts_inlay_slots());
    assert!(ScenePlane::Modal.above_clients());
    assert!(ScenePlane::Modal.claims_pointer_focus());
    assert!(ScenePlane::Modal.cuts_inlay_slots());
    assert!(ScenePlane::Inspection.above_clients());
    assert!(!ScenePlane::Inspection.claims_pointer_focus());
    assert!(ScenePlane::Inspection.cuts_inlay_slots());
    assert!(ScenePlane::Exclusive.above_clients());
    assert!(ScenePlane::Exclusive.claims_pointer_focus());
    assert!(!ScenePlane::Exclusive.cuts_inlay_slots());
    assert_eq!(ScenePlane::default(), ScenePlane::Chrome);
}

#[test]
fn the_exclusive_plane_claims_the_pointer_where_its_scene_covers_nothing() {
    let uncovered = point(10.0, 500.0);
    assert!(modal_pointer_claim_at(
        ScenePlane::Exclusive,
        &[],
        &[],
        uncovered
    ));
    assert!(!modal_pointer_claim_at(
        ScenePlane::Modal,
        &[],
        &[],
        uncovered
    ));
    assert!(!modal_pointer_claim_at(
        ScenePlane::Inspection,
        &[],
        &[],
        uncovered
    ));
    assert!(!modal_pointer_claim_at(
        ScenePlane::Chrome,
        &[],
        &[],
        uncovered
    ));
}

#[test]
fn pointer_opaque_shell_elements_claim_the_pointer_from_clients() {
    let shell = SolidSceneElement {
        rectangle: SceneRect::from_logical(rect(0, 1046, 1920, 34)),
        rgba: [22, 22, 22, 255],
        pointer_opaque: true,
    };
    let decoration = SolidSceneElement {
        rectangle: SceneRect::from_logical(rect(0, 0, 1920, 34)),
        rgba: [70, 70, 70, 255],
        pointer_opaque: false,
    };
    let scene = vec![decoration, shell];
    let inside_shell = point(10.0, 1050.0);
    let inside_decoration = point(10.0, 10.0);
    assert!(point_claimed_by_shell(&scene, &[], inside_shell));
    for plane in [
        ScenePlane::Modal,
        ScenePlane::Inspection,
        ScenePlane::Exclusive,
    ] {
        assert!(modal_pointer_claim_at(plane, &scene, &[], inside_shell));
    }
    assert!(
        !modal_pointer_claim_at(ScenePlane::Chrome, &scene, &[], inside_shell),
        "ordinary shell chrome leaves higher client surfaces interactive"
    );
    assert!(
        !point_claimed_by_shell(&scene, &[], inside_decoration),
        "a pointer-transparent decoration must leave client routing alone"
    );
    assert!(!point_claimed_by_shell(&scene, &[], point(10.0, 500.0)));
}

#[test]
fn modal_button_capture_swallows_pairs_without_stealing_the_opening_release() {
    let mut held = Vec::new();
    assert!(modal_pointer_button_captured(
        &mut held,
        true,
        272,
        ButtonState::Pressed
    ));
    // Closing between the pair does not leak an unmatched release.
    assert!(modal_pointer_button_captured(
        &mut held,
        false,
        272,
        ButtonState::Released
    ));
    assert!(held.is_empty());

    // A press delivered just before the modal opened keeps its release.
    assert!(!modal_pointer_button_captured(
        &mut held,
        false,
        272,
        ButtonState::Pressed
    ));
    assert!(!modal_pointer_button_captured(
        &mut held,
        true,
        272,
        ButtonState::Released
    ));
}

#[test]
fn widget_query_queue_keeps_one_in_flight_and_only_the_newest_waiting_point() {
    let query = |query| PendingWidgetQuery {
        picker: 7,
        query,
        window: 11,
        local_point: point(f64::from(query), 2.0),
        origin: point(3.0, 4.0),
    };
    let mut pending = WidgetQueryQueue::default();

    assert_eq!(pending.enqueue(query(1)).unwrap().query, 1);
    assert!(pending.enqueue(query(2)).is_none());
    assert!(pending.enqueue(query(3)).is_none());
    assert!(pending.take_answer(2).is_none());
    assert_eq!(pending.take_answer(1).unwrap().query, 1);
    assert_eq!(pending.promote().unwrap().query, 3);
    assert_eq!(pending.take_answer(3).unwrap().local_point.x, 3.0);
    assert!(pending.promote().is_none());
}

#[test]
fn a_popup_is_constrained_to_the_output_its_own_window_sits_on() {
    let outputs = two_outputs();
    let right = outputs[1];
    let on_the_right = rect(2000, 100, 800, 600);
    assert_eq!(popup_constraint_output(on_the_right, &outputs), Some(right));
    let straddling = rect(1600, 100, 800, 600);
    assert_eq!(
        popup_constraint_output(straddling, &outputs),
        Some(right),
        "a window across a seam belongs to the output holding its center"
    );
    let overlapping_only = rect(3800, 100, 800, 600);
    assert_eq!(
        popup_constraint_output(overlapping_only, &outputs),
        Some(right),
        "a window whose center left every output still uses the one it overlaps"
    );
    assert_eq!(
        popup_constraint_output(
            Rect {
                x: 9000,
                ..overlapping_only
            },
            &outputs
        ),
        None
    );
    assert_eq!(popup_constraint_output(on_the_right, &[]), None);
}

#[test]
fn a_callback_clock_follows_window_movement_and_live_output_removal() {
    let outputs = two_outputs();
    let left = outputs[0];
    let mut window = rect(100, 100, 800, 600);
    assert_eq!(callback_output_index(window, &outputs), Some(0));

    window.x = 2000;
    assert_eq!(callback_output_index(window, &outputs), Some(1));

    // Removing the selected output cannot leave a dead output handle as
    // the surface's clock. While the now-off-output window is being
    // reconciled, the first surviving display supplies liveness.
    assert_eq!(callback_output_index(window, &[left]), Some(0));
    assert_eq!(callback_output_index(window, &[]), None);
}

#[test]
fn a_drag_icon_follows_its_pointer_hotspot_across_outputs() {
    let outputs = two_outputs();

    assert_eq!(
        output_for_point_index(point(1919.9, 500.0), &outputs),
        Some(0)
    );
    assert_eq!(
        output_for_point_index(point(1920.0, 500.0), &outputs),
        Some(1),
        "the surface changes scale when its hotspot crosses the seam"
    );
    assert_eq!(output_for_point_index(point(-1.0, 500.0), &outputs), None);
}

#[test]
fn a_drag_icon_origin_rounds_the_fractional_pointer_position() {
    assert_eq!(
        dnd_icon_origin(point(42.49, 19.5)),
        SmithayPoint::from((42, 20))
    );
}

#[test]
fn a_client_cursor_places_its_hotspot_on_the_pointer() {
    assert_eq!(
        cursor_surface_origin(point(42.49, 19.5), SmithayPoint::from((7, 11))),
        SmithayPoint::from((35, 9))
    );
}

fn showing(rectangle: Rect, offset: SmithayPoint<i32, Logical>) -> ShownWindow {
    ShownWindow {
        offset,
        size: Some(SmithaySize::from((rectangle.width, rectangle.height))),
    }
}

#[test]
fn a_shadowed_window_is_drawn_from_the_surface_its_geometry_lands_on_the_rectangle() {
    let rectangle = rect(2000, 150, 800, 600);
    // A client-side-decorated window draws its shadow outside the window
    // geometry it declared, so its surface starts above and left of the
    // window and the broker draws it from there.
    let shadow = SmithayPoint::<i32, Logical>::from((26, 23));
    let shown = showing(rectangle, shadow);
    let origin = window_surface_origin(rectangle, WindowAnchor::default(), shown);
    assert_eq!(origin, SmithayPoint::from((1974, 127)));
    assert_eq!(
        origin + shadow,
        SmithayPoint::from((rectangle.x, rectangle.y)),
        "the window itself has to land on the rectangle the generation gave it"
    );
    // A client showing the size it was given lands on the rectangle from
    // whichever side it is held against, so a window that has caught up
    // with its resize is placed by the rectangle alone.
    for anchor in every_anchor() {
        assert_eq!(
            window_surface_origin(rectangle, anchor, shown),
            origin,
            "a window showing its own rectangle is drawn at it however it is anchored"
        );
    }
    assert_eq!(
        window_surface_origin(
            rectangle,
            WindowAnchor::default(),
            showing(rectangle, SmithayPoint::default())
        ),
        SmithayPoint::from((rectangle.x, rectangle.y))
    );
    // A client that has committed nothing has no size to hold against
    // anything, and is placed at the rectangle from every side.
    for anchor in every_anchor() {
        assert_eq!(
            window_surface_origin(rectangle, anchor, ShownWindow::default()),
            SmithayPoint::from((rectangle.x, rectangle.y))
        );
    }
}

#[test]
fn declared_window_geometry_is_clamped_to_the_current_committed_tree() {
    let rect = |x, y, w, h| SmithayRectangle::new((x, y).into(), (w, h).into());
    let bounds = rect(-4, -24, 808, 628);
    let inside = rect(0, 0, 800, 600);
    assert_eq!(effective_window_geometry(Some(inside), bounds), inside);
    assert_eq!(
        effective_window_geometry(Some(rect(-100, -100, 1000, 1000)), bounds),
        bounds
    );
    assert_eq!(
        effective_window_geometry(Some(rect(900, 900, 10, 10)), bounds),
        bounds
    );
    for declaration in [None, Some(rect(0, 0, 0, 10)), Some(rect(0, 0, 10, 0))] {
        assert_eq!(effective_window_geometry(declaration, bounds), bounds);
    }
    let raw = Some(rect(0, 0, 800, 600));
    assert_eq!(
        effective_window_geometry(raw, rect(0, 0, 100, 100)),
        rect(0, 0, 100, 100)
    );
    assert_eq!(
        effective_window_geometry(raw, bounds),
        inside,
        "growth intersects the original declaration again"
    );
    assert_eq!(
        drawn_window(effective_window_geometry(raw, rect(0, 0, 0, 0))),
        ShownWindow::default()
    );
}

#[test]
fn a_client_that_frames_itself_in_subsurfaces_shows_the_frame_it_drew() {
    // Models GLFW's fallback CSD frame without xdg window geometry: a 24px caption subsurface above
    // and 4px side/bottom border subsurfaces around the content surface.
    let caption = 24;
    let border = 4;
    let rectangle = rect(0, 0, 1920, 1046);
    let content = SmithaySize::<i32, Logical>::from((
        rectangle.width - border * 2,
        rectangle.height - caption - border,
    ));
    let drawn = SmithayRectangle::new(
        SmithayPoint::from((-border, -caption)),
        SmithaySize::from((content.w + border * 2, content.h + caption + border)),
    );
    let shown = drawn_window(drawn);
    assert_eq!(
        shown,
        ShownWindow {
            offset: SmithayPoint::from((-border, -caption)),
            size: Some(SmithaySize::from((rectangle.width, rectangle.height))),
        },
        "the window such a client shows is the frame it drew, not the content inside it"
    );
    // It is showing the size it was given, so it stands on its rectangle
    // from every side, and the title bar a person grabs is inside the
    // rectangle the pointer is resolved against.
    for anchor in every_anchor() {
        let origin = window_surface_origin(rectangle, anchor, shown);
        assert_eq!(
            origin + shown.offset,
            SmithayPoint::from((rectangle.x, rectangle.y)),
            "the top left of the frame has to land on the rectangle"
        );
        assert_eq!(
            origin,
            SmithayPoint::from((rectangle.x + border, rectangle.y + caption)),
            "which puts the content surface a frame inside it"
        );
    }
    // Maximized windows must include caption and border rather than measuring only the content
    // surface, which draws the title bar off the top of the screen.
    let content_alone = ShownWindow {
        offset: SmithayPoint::default(),
        size: Some(content),
    };
    let top_left = window_surface_origin(rectangle, WindowAnchor::default(), content_alone);
    assert!(
        top_left.y - caption < rectangle.y,
        "the title bar would be drawn above the rectangle, off the top of the screen"
    );
    assert_eq!(
        rectangle.bottom() - (top_left.y + content.h + border),
        caption,
        "and the window would stop a caption short of the bottom of its rectangle"
    );
    let top_right = window_surface_origin(
        rectangle,
        WindowAnchor {
            horizontal: HorizontalAnchor::Right,
            vertical: VerticalAnchor::Top,
        },
        content_alone,
    );
    assert_eq!(
        (top_right.x - border) - rectangle.x,
        border,
        "and a border short of the side it is not held against"
    );
}

#[test]
fn a_client_that_drew_nothing_shows_no_window() {
    for empty in [(0, 0), (0, 600), (800, 0)] {
        assert_eq!(
            drawn_window(SmithayRectangle::new(
                SmithayPoint::from((-4, -24)),
                SmithaySize::from(empty),
            )),
            ShownWindow::default(),
            "a surface tree covering {empty:?} is a window with nothing to measure"
        );
    }
}

fn every_anchor() -> Vec<WindowAnchor> {
    let mut anchors = Vec::new();
    for horizontal in [HorizontalAnchor::Left, HorizontalAnchor::Right] {
        for vertical in [VerticalAnchor::Top, VerticalAnchor::Bottom] {
            anchors.push(WindowAnchor {
                horizontal,
                vertical,
            });
        }
    }
    anchors
}

#[test]
fn a_window_resized_by_its_top_left_corner_holds_the_corner_it_is_not_grabbed_by() {
    let start = rect(400, 300, 800, 600);
    let dragged = rect(440, 330, 760, 570);
    let anchor = window_anchor(start, dragged, WindowAnchor::default());
    assert_eq!(anchor, BOTTOM_RIGHT_ANCHOR);
    let lagging = showing(start, SmithayPoint::default());
    let origin = window_surface_origin(dragged, anchor, lagging);
    assert_eq!(
        origin,
        SmithayPoint::from((start.x, start.y)),
        "a window whose client has not answered yet has not moved at all"
    );
    assert_eq!(
        (origin.x + start.width, origin.y + start.height),
        (dragged.right(), dragged.bottom()),
        "the corner the pointer is not holding stays exactly where it was"
    );
    assert_eq!(
        window_surface_origin(dragged, anchor, showing(dragged, SmithayPoint::default())),
        SmithayPoint::from((dragged.x, dragged.y))
    );
    let partway = ShownWindow {
        offset: SmithayPoint::default(),
        size: Some(SmithaySize::from((780, 585))),
    };
    let origin = window_surface_origin(dragged, anchor, partway);
    assert_eq!(origin, SmithayPoint::from((420, 315)));
    assert_eq!(
        (origin.x + 780, origin.y + 585),
        (dragged.right(), dragged.bottom())
    );
}

#[test]
fn a_window_resized_by_its_bottom_right_corner_holds_its_origin() {
    let start = rect(400, 300, 800, 600);
    let dragged = Rect {
        width: 760,
        height: 570,
        ..start
    };
    let anchor = window_anchor(start, dragged, WindowAnchor::default());
    assert_eq!(anchor, WindowAnchor::default());
    assert_eq!(
        window_surface_origin(dragged, anchor, showing(start, SmithayPoint::default())),
        SmithayPoint::from((start.x, start.y)),
        "the grabbed edges are the only ones that move, whenever the client answers"
    );
}

#[test]
fn a_window_that_moves_keeps_the_sides_it_was_being_drawn_from() {
    let resized = rect(440, 330, 760, 570);
    // A drag moves both edges of both axes and changes neither length, so
    // it says nothing about which side a client still catching up with an
    // earlier resize is drawn from.
    let moved = Rect {
        x: 900,
        y: 120,
        ..resized
    };
    assert_eq!(
        window_anchor(resized, moved, BOTTOM_RIGHT_ANCHOR),
        BOTTOM_RIGHT_ANCHOR
    );
    assert_eq!(
        window_anchor(resized, moved, WindowAnchor::default()),
        WindowAnchor::default()
    );
    // A left edge dragged past the work area's left bound stops there, so
    // the window both moves and changes width in one step, and the right
    // edge it is not grabbed by is still the one that held still.
    let bounded = Rect {
        x: 0,
        width: resized.right(),
        ..resized
    };
    assert_eq!(
        window_anchor(resized, bounded, WindowAnchor::default()).horizontal,
        HorizontalAnchor::Right
    );
}

#[test]
fn a_window_given_a_wholly_new_rectangle_grows_from_its_top_left() {
    let floating = rect(440, 330, 760, 570);
    let work_area = rect(0, 40, 1920, 1040);
    // Maximizing or display rearrangement leaves no shared edge to hold, so the anchor resets to
    // default and the window draws out from its new rectangle.
    for rectangle in [work_area, rect(2000, 700, 600, 400)] {
        let anchor = window_anchor(floating, rectangle, BOTTOM_RIGHT_ANCHOR);
        assert_eq!(anchor, WindowAnchor::default());
        assert_eq!(
            window_surface_origin(
                rectangle,
                anchor,
                showing(floating, SmithayPoint::default())
            ),
            SmithayPoint::from((rectangle.x, rectangle.y))
        );
    }
}

#[test]
fn the_popup_constraint_target_is_stated_in_parent_window_geometry_space() {
    let output = rect(1920, 0, 1920, 1080);
    let window = rect(2000, 150, 800, 600);
    // A positioner anchors against the parent's declared window geometry,
    // and that geometry is exactly the rectangle: whatever shadow the
    // client draws around it was already taken off the surface origin.
    let target = popup_constraint_target(output, window, SmithayPoint::default());
    assert_eq!(
        target,
        SmithayRectangle::new((-80, -150).into(), (1920, 1080).into())
    );
}

/// Guards against anchoring submenus to the toplevel window's origin instead of the parent menu's,
/// which overestimates available screen space and opens submenus off-screen.
#[test]
fn a_submenu_is_offered_the_output_from_its_own_parent_menus_origin() {
    let output = rect(0, 0, 1920, 1080);
    let window = rect(1120, 100, 800, 600);
    let ancestors = SmithayPoint::from((620, 40));

    let target = popup_constraint_target(output, window, ancestors);

    assert_eq!(
        target,
        SmithayRectangle::new((-1740, -140).into(), (1920, 1080).into())
    );
    assert_eq!(target.loc.x + target.size.w, 180);
    assert_eq!(target.loc.y + target.size.h, 940);
}
