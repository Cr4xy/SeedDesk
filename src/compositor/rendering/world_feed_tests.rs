use super::*;

const VOICELESS: WorldFacts = WorldFacts {
    now_ms: 0.0,
    windows: Vec::new(),
    displays: Vec::new(),
    withheld: false,
    pointer_withheld: false,
    host_card_shown: false,
    audio_enabled: false,
    still: false,
    handling: false,
    deform_granted: true,
    chrome: WorldChrome {
        link_controls: false,
        react_to_windows: false,
        slots: Vec::new(),
        impulses: Vec::new(),
    },
};

fn running() -> WorldFeed {
    let mut feed = WorldFeed::default();
    assert!(feed.answered(true, true), "a world began");
    feed
}

fn window(id: u64, x: f32) -> WorldWindow {
    WorldWindow {
        id,
        rect: [x, 0.0, 200.0, 100.0],
        shown: true,
        focused: false,
        minimized: false,
        maximized: false,
        surface: Some(id + 1000),
        transition: None,
    }
}

/// What a world calls window `id` while no other has that name.
fn named(id: u64) -> u64 {
    u64::from(window_hash(id))
}

fn at(now_ms: f64, windows: Vec<WorldWindow>) -> WorldFacts {
    WorldFacts {
        now_ms,
        windows,
        ..VOICELESS
    }
}

struct Step {
    events: Vec<WireWorldEvent>,
    windows: Vec<WireWindowRect>,
    bends: Vec<WireWindowLatticeRequest>,
    audio: bool,
    geometry: bool,
    deform: bool,
    withheld: bool,
    card: bool,
    chrome_slots: Vec<seeddesk_core::renderer_protocol::WireChromeSlot>,
    links: bool,
    titles: bool,
    owes: bool,
}

fn step(feed: &mut WorldFeed, facts: &WorldFacts) -> Option<Step> {
    let (message, owes) = feed.step(facts);
    let message = message?;
    message.validate().unwrap();
    let RendererMessage::WorldStepInput {
        now_ms,
        events,
        windows,
        lattice_requests,
        audio_enabled,
        allow_window_geometry,
        allow_window_deform,
        pointer_withheld,
        host_card_shown,
        chrome_slots,
        allow_link_controls,
        allow_window_title_slots,
    } = message
    else {
        panic!("a world is stepped by WorldStepInput");
    };
    assert_eq!(now_ms, None, "SubmitFrame advances the world");
    Some(Step {
        events,
        windows,
        bends: lattice_requests,
        audio: audio_enabled,
        geometry: allow_window_geometry,
        deform: allow_window_deform,
        withheld: pointer_withheld,
        card: host_card_shown,
        chrome_slots,
        links: allow_link_controls,
        titles: allow_window_title_slots,
        owes,
    })
}

/// A theme not granted bending windows bends none: neither one dragged nor one
/// on its way through a transition, and the daemon is told it may not.
#[test]
fn a_theme_not_granted_bending_windows_bends_none() {
    for granted in [false, true] {
        let mut feed = running();
        let facts = |now, windows| WorldFacts {
            deform_granted: granted,
            ..at(now, windows)
        };
        let first = step(&mut feed, &facts(0.0, vec![window(1, 0.0)])).unwrap();
        assert_eq!(first.deform, granted);
        let dragged = WorldFacts {
            handling: true,
            ..facts(16.0, vec![window(1, 24.0)])
        };
        let drag = step(&mut feed, &dragged).unwrap();
        assert_eq!(drag.deform, granted);
        assert_eq!(drag.bends.len(), usize::from(granted), "granted {granted}");

        let mut opening = window(2, 400.0);
        opening.transition = Some(WorldTransition {
            track: 3,
            progress: 0.4,
            fades_out: false,
            toward: None,
            morph: None,
        });
        let shown = step(&mut feed, &facts(40.0, vec![window(1, 24.0), opening])).unwrap();
        assert_eq!(
            shown
                .bends
                .iter()
                .any(|bend| bend.mode == WireWindowLatticeMode::Open),
            granted,
            "granted {granted}"
        );
        assert_eq!(shown.deform, granted);
    }
}

#[test]
fn without_a_world_nothing_is_kept_or_sent() {
    let mut feed = WorldFeed::default();
    feed.pointer_moved([1.0, 1.0], 1.0);
    feed.pointer_pressed(272, [1.0, 1.0], 2.0);
    assert!(!feed.answered(false, true));
    assert!(step(&mut feed, &at(3.0, vec![window(1, 0.0)])).is_none());
    assert!(feed.events.is_empty() && feed.held.is_empty());
}

#[test]
fn a_world_is_told_the_layout_once_and_an_unchanged_session_costs_no_message() {
    let mut feed = running();
    let facts = WorldFacts {
        displays: vec![WorldDisplay {
            output_id: 7,
            bounds: [0.0, 0.0, 800.0, 600.0],
            scale: 1.5,
        }],
        audio_enabled: true,
        ..at(10.0, vec![window(1, 0.0)])
    };
    let first = step(&mut feed, &facts).unwrap();
    assert!(
        matches!(
            first.events[..],
            [WireWorldEvent::DisplayLayoutChanged { output_id: 7, .. }]
        ),
        "a window that was there before the world did not open: {:?}",
        first.events
    );
    assert_eq!(first.windows.len(), 1);
    assert!(first.audio && first.geometry && first.deform);
    assert!(!first.withheld && !first.card && !first.owes);
    assert!(step(&mut feed, &facts).is_none());

    // The next world knows none of it, whichever theme or daemon brings it.
    feed.theme_staged();
    assert!(!feed.answered(true, false), "the old world runs on");
    assert!(feed.answered(true, true));
    assert_eq!(step(&mut feed, &facts).unwrap().events.len(), 1);
    feed.daemon_replaced();
    assert!(!feed.active());
    assert!(step(&mut feed, &facts).is_none());
    assert!(feed.answered(true, true));
    assert!(step(&mut feed, &facts).is_some());
    assert!(!feed.answered(false, true));
    assert!(step(&mut feed, &facts).is_none());
}

#[test]
fn windows_open_move_and_close_without_anything_but_numbers() {
    let mut feed = running();
    step(&mut feed, &at(0.0, vec![window(1, 0.0)])).unwrap();
    let moved = step(&mut feed, &at(20.0, vec![window(1, 10.0), window(2, 50.0)])).unwrap();
    assert_eq!(
        moved.events,
        [
            WireWorldEvent::WindowMoved {
                window_id: named(1),
                rect: [10.0, 0.0, 200.0, 100.0],
                velocity: [500.0, 0.0],
                timestamp_ms: 20.0,
            },
            WireWorldEvent::WindowOpened {
                window_id: named(2),
                rect: [50.0, 0.0, 200.0, 100.0],
                timestamp_ms: 20.0,
            },
        ]
    );
    // On another virtual desktop a window is neither shown nor closed.
    let mut away = window(2, 60.0);
    away.shown = false;
    let hidden = step(&mut feed, &at(40.0, vec![window(1, 10.0), away])).unwrap();
    assert!(hidden.events.is_empty());
    assert_eq!(hidden.windows.len(), 1);
    let closed = step(&mut feed, &at(60.0, vec![window(1, 10.0)])).unwrap();
    assert_eq!(
        closed.events,
        [WireWorldEvent::WindowClosed {
            window_id: named(2),
            timestamp_ms: 60.0
        }]
    );
}

#[test]
fn what_is_withheld_never_reaches_the_world_and_a_held_button_is_let_go() {
    let mut feed = running();
    step(&mut feed, &at(0.0, vec![window(1, 0.0)])).unwrap();
    feed.pointer_pressed(272, [5.0, 5.0], 1.0);
    step(&mut feed, &at(2.0, vec![window(1, 0.0)])).unwrap();

    feed.pointer_moved([6.0, 6.0], 3.0);
    let private = WorldFacts {
        withheld: true,
        host_card_shown: true,
        audio_enabled: true,
        ..at(4.0, vec![window(1, 90.0), window(2, 0.0)])
    };
    let shut = step(&mut feed, &private).unwrap();
    assert!(shut.events.is_empty() && shut.windows.is_empty() && shut.bends.is_empty());
    assert!(shut.withheld && shut.card);
    assert!(!shut.audio && !shut.geometry && !shut.deform);

    // Its release comes from the daemon; the real one, made in private, never.
    feed.pointer_released(272, 5.0);
    let after = step(&mut feed, &at(500.0, vec![window(1, 90.0)])).unwrap();
    assert!(
        matches!(
            after.events[..],
            [WireWorldEvent::WindowMoved {
                velocity: [0.0, 0.0],
                ..
            }]
        ),
        "only what changed in all: {:?}",
        after.events
    );
}

#[test]
fn a_display_leaving_the_daemon_withholds_the_pointer_for_one_step() {
    let mut feed = running();
    step(&mut feed, &at(0.0, Vec::new())).unwrap();
    feed.pointer_pressed(272, [5.0, 5.0], 1.0);
    step(&mut feed, &at(2.0, Vec::new())).unwrap();
    feed.pointer_moved([9.0, 9.0], 3.0);
    feed.withhold_pointer();
    let shut = step(&mut feed, &at(4.0, Vec::new())).unwrap();
    assert!(shut.withheld && shut.owes && shut.events.is_empty());
    let open = step(&mut feed, &at(5.0, Vec::new())).unwrap();
    assert!(!open.withheld && !open.owes);
}

#[test]
fn a_release_is_told_at_the_last_place_the_world_knew() {
    let mut feed = running();
    feed.pointer_pressed(272, [5.0, 6.0], 1.0);
    feed.pointer_released(273, 2.0);
    feed.pointer_released(272, 3.0);
    let told = step(&mut feed, &at(4.0, Vec::new())).unwrap().events;
    assert_eq!(told.len(), 2, "a release without its press is left out");
    assert_eq!(
        told[1],
        WireWorldEvent::PointerButton {
            button: 272,
            pressed: false,
            pos: [5.0, 6.0],
            timestamp_ms: 3.0
        }
    );
}

#[test]
fn a_full_queue_thins_motion_reports_the_loss_and_keeps_every_release() {
    let mut feed = running();
    feed.pointer_pressed(272, [0.0, 0.0], 0.0);
    for sample in 1..1000_u32 {
        feed.pointer_moved([sample as f32, 0.0], f64::from(sample));
    }
    feed.pointer_released(272, 1000.0);
    let told = step(&mut feed, &at(1001.0, Vec::new())).unwrap().events;
    assert_eq!(told.len(), MAX_WORLD_STEP_EVENTS);
    assert_eq!(
        told[0],
        WireWorldEvent::OverflowResync { dropped_count: 746 }
    );
    assert!(matches!(
        told[1],
        WireWorldEvent::PointerButton { pressed: true, .. }
    ));
    assert!(matches!(
        told[255],
        WireWorldEvent::PointerButton { pressed: false, .. }
    ));

    // Even clicks alone never cost a release its place.
    for button in 0..400 {
        feed.pointer_pressed(button, [0.0; 2], 0.0);
    }
    for button in 0..200 {
        feed.pointer_released(button, 1.0);
    }
    let told = step(&mut feed, &at(1002.0, Vec::new())).unwrap().events;
    assert_eq!(
        told.iter().filter(|event| ends_something(event)).count(),
        200
    );
}

/// However little is left to drop, a step too long to send gets shorter every
/// time or is given up: the loop that shortens it always ends.
#[test]
fn a_step_too_long_to_send_sheds_its_oldest_events_and_always_ends() {
    let closed = |window_id| WireWorldEvent::WindowClosed {
        window_id,
        timestamp_ms: 0.0,
    };
    let message = |count: u64| RendererMessage::WorldStepInput {
        now_ms: None,
        events: (0..count).map(closed).collect(),
        windows: Vec::new(),
        lattice_requests: Vec::new(),
        audio_enabled: false,
        allow_window_geometry: true,
        allow_window_deform: false,
        pointer_withheld: false,
        host_card_shown: false,
        chrome_slots: Vec::new(),
        allow_link_controls: false,
        allow_window_title_slots: false,
    };
    let length = |message: &RendererMessage| match message {
        RendererMessage::WorldStepInput { events, .. } => events.len(),
        _ => unreachable!(),
    };
    for count in [0, 1, 2, 3, 4, 255] {
        let asked = std::cell::RefCell::new(Vec::new());
        let mut feed = running();
        step(&mut feed, &at(0.0, Vec::new())).unwrap();
        let never = feed.fit(message(count), |message| {
            asked
                .borrow_mut()
                .push(serde_json::to_string(message)?.len());
            assert!(asked.borrow().len() < 20, "{count} events never end");
            Ok::<_, serde_json::Error>(false)
        });
        assert!(never.unwrap().is_none());
        let asked = asked.into_inner();
        assert!(
            asked.windows(2).all(|pair| pair[1] < pair[0]),
            "{count} events: {asked:?}"
        );
        assert!(
            step(&mut feed, &at(1.0, Vec::new())).is_some(),
            "what was not sent is said again"
        );
    }
    let fitted = running()
        .fit(message(9), |message| Ok::<_, ()>(length(message) <= 5))
        .unwrap();
    let Some(RendererMessage::WorldStepInput { events, .. }) = fitted else {
        panic!("a shorter step is sent");
    };
    assert_eq!(
        events[0],
        WireWorldEvent::OverflowResync { dropped_count: 5 }
    );
    assert_eq!(events[1..], [5, 6, 7, 8].map(closed));
}

#[test]
fn an_overflow_among_withheld_events_is_never_reported() {
    let mut feed = running();
    step(&mut feed, &at(0.0, Vec::new())).unwrap();
    for sample in 1..1000_u32 {
        feed.pointer_moved([sample as f32, 0.0], f64::from(sample));
    }
    let private = WorldFacts {
        withheld: true,
        ..at(1000.0, Vec::new())
    };
    assert!(step(&mut feed, &private).unwrap().events.is_empty());
    let after = step(&mut feed, &at(1001.0, Vec::new())).unwrap();
    assert!(after.events.is_empty(), "{:?}", after.events);
}

#[test]
fn the_onscreen_keyboard_withholds_the_pointer_and_leaves_the_windows() {
    let mut feed = running();
    assert!(feed.pointer_pressed(272, [1.0, 1.0], 1.0));
    assert!(!feed.pointer_pressed(272, [1.0, 1.0], 2.0));
    let typing = WorldFacts {
        pointer_withheld: true,
        ..at(3.0, vec![window(1, 0.0)])
    };
    let told = step(&mut feed, &typing).unwrap();
    assert!(told.withheld && told.geometry && told.events.is_empty());
    assert_eq!(told.windows.len(), 1);
    assert!(!feed.pointer_released(272, 4.0), "let go of already");
}

#[test]
fn too_many_windows_keep_the_focused_and_the_topmost() {
    let mut windows: Vec<WorldWindow> = (0..100).map(|id| window(id, 0.0)).collect();
    windows[0].focused = true;
    let told = step(&mut running(), &at(0.0, windows)).unwrap().windows;
    assert_eq!(told.len(), MAX_WORLD_STEP_WINDOWS);
    assert_eq!(
        (told[0].id, told[1].id, told[63].id),
        (named(0), named(37), named(99))
    );
}

#[test]
fn a_dragged_window_bends_until_it_rests_and_a_resized_one_by_its_edges() {
    let mut feed = running();
    let held = |now, windows| WorldFacts {
        handling: true,
        ..at(now, windows)
    };
    step(&mut feed, &held(0.0, vec![window(1, 0.0)])).unwrap();
    let drag = step(&mut feed, &held(10.0, vec![window(1, 12.0)])).unwrap();
    assert_eq!(drag.bends.len(), 1);
    assert_eq!(drag.bends[0].surface_id, 1001);
    assert_eq!(drag.bends[0].mode, WireWindowLatticeMode::Drag);
    assert_eq!(drag.bends[0].progress, 0.5);
    assert!(drag.owes, "the bend has yet to come to rest");
    // Another display draws between two moves of the window.
    assert!(step(&mut feed, &held(12.0, vec![window(1, 12.0)])).is_none());
    let rest = step(&mut feed, &held(110.0, vec![window(1, 12.0)])).unwrap();
    assert_eq!(rest.bends[0].progress, 0.0);
    assert!(!rest.owes);

    step(&mut feed, &held(200.0, vec![window(1, 13.0)]));
    let mut wider = window(1, 13.0);
    wider.rect[2] = 224.0;
    let resize = step(&mut feed, &held(210.0, vec![wider])).unwrap();
    assert_eq!(resize.bends[0].mode, WireWindowLatticeMode::Resize);
    assert_eq!(resize.bends[0].progress, 1.0);

    wider.rect[0] += 5.0;
    let still = WorldFacts {
        still: true,
        ..held(220.0, vec![wider])
    };
    let still = step(&mut feed, &still).unwrap();
    assert!(!still.deform && still.bends.is_empty() && !still.owes);
    let let_go = step(&mut feed, &at(230.0, vec![wider])).unwrap();
    assert!(
        let_go.bends.is_empty(),
        "nothing settles that was not bent: Reduce motion was on"
    );
}

/// Drags window 1 until 10 ms and lets go of it at 20 ms.
fn dropped(feed: &mut WorldFeed) -> Step {
    step(feed, &at(0.0, vec![window(1, 0.0)])).unwrap();
    let held = WorldFacts {
        handling: true,
        ..at(10.0, vec![window(1, 24.0)])
    };
    assert_eq!(step(feed, &held).unwrap().bends[0].progress, 1.0);
    step(feed, &at(20.0, vec![window(1, 24.0)])).unwrap()
}

#[test]
fn a_window_let_go_of_settles_for_as_long_as_the_world_moves() {
    let mut feed = running();
    let settling = dropped(&mut feed);
    assert_eq!(settling.bends[0].mode, WireWindowLatticeMode::Drag);
    assert_eq!(settling.bends[0].progress, 0.0);
    assert!(!settling.owes, "the world asks for its own frames");

    // It asks for every frame, and is asked nothing new meanwhile.
    assert_eq!(feed.next_frame(1, Some(0), 21.0), Some(0));
    for now in [40.0, 1000.0, 2519.0] {
        assert!(step(&mut feed, &at(now, vec![window(1, 24.0)])).is_none());
        assert_eq!(feed.next_frame(1, Some(0), now), Some(0));
    }
    // A world that never rests is held to the bound.
    let flat = step(&mut feed, &at(2520.0, vec![window(1, 24.0)])).unwrap();
    assert!(flat.bends.is_empty());
    assert_eq!(feed.next_frame(1, Some(9000), 2521.0), Some(9000));
}

#[test]
fn a_world_at_rest_costs_one_frame_after_a_drag_and_none_beyond() {
    let mut feed = running();
    dropped(&mut feed);
    // Its answer to the release may not know of it yet.
    assert_eq!(feed.next_frame(1, None, 21.0), Some(99));
    assert!(step(&mut feed, &at(60.0, vec![window(1, 24.0)])).is_none());
    // One display showing something protected does not end what another shows.
    assert_eq!(feed.next_frame(2, Some(5), 60.0), Some(5));
    assert_eq!(feed.next_frame(1, None, 61.0), Some(2459));
    assert!(step(&mut feed, &at(130.0, vec![window(1, 24.0)])).is_none());
    feed.output_gone(2);
    assert_eq!(feed.next_frame(1, None, 131.0), Some(0), "the last one");
    let flat = step(&mut feed, &at(132.0, vec![window(1, 24.0)])).unwrap();
    assert!(flat.bends.is_empty() && !flat.owes);
    assert_eq!(feed.next_frame(1, None, 133.0), None);
}

#[test]
fn settling_ends_for_a_new_drag_a_transition_or_a_press_that_moves_nothing() {
    let held = |now, x| WorldFacts {
        handling: true,
        ..at(now, vec![window(1, x)])
    };
    // A press that drags nothing neither prolongs it nor keeps frames coming.
    let mut feed = running();
    dropped(&mut feed);
    feed.next_frame(1, None, 21.0);
    assert!(step(&mut feed, &held(50.0, 24.0)).is_none());
    assert!(step(&mut feed, &held(125.0, 24.0))
        .unwrap()
        .bends
        .is_empty());
    assert_eq!(feed.next_frame(1, None, 126.0), None);

    // Taken up again, it is dragged and no longer let go of.
    let mut feed = running();
    dropped(&mut feed);
    let again = step(&mut feed, &held(30.0, 72.0)).unwrap();
    assert_eq!(again.bends[0].progress, 1.0);
    assert_eq!(feed.next_frame(1, None, 31.0), None);

    // Let go of and minimised at once, it is minimised.
    let mut feed = running();
    dropped(&mut feed);
    let mut small = window(1, 24.0);
    small.minimized = true;
    small.transition = Some(WorldTransition {
        track: 9,
        progress: 0.2,
        fades_out: true,
        toward: Some([-300.0, 400.0]),
        morph: None,
    });
    let shrinking = step(&mut feed, &at(40.0, vec![small])).unwrap();
    assert_eq!(shrinking.bends[0].mode, WireWindowLatticeMode::Minimise);
    assert_eq!(shrinking.bends[0].toward, Some([-300.0, 400.0]));
    assert_eq!(feed.next_frame(1, None, 41.0), None);
}

/// A theme that only changes something every ten seconds swings nothing, and
/// what is typed on the onscreen keyboard shows in no window.
#[test]
fn a_slow_clock_or_the_onscreen_keyboard_does_not_prolong_settling() {
    let mut feed = running();
    dropped(&mut feed);
    assert_eq!(feed.next_frame(1, Some(10_000), 21.0), Some(99));
    let flat = step(&mut feed, &at(120.0, vec![window(1, 24.0)])).unwrap();
    assert!(flat.bends.is_empty());
    assert_eq!(feed.next_frame(1, Some(9_900), 121.0), Some(9_900));

    let mut feed = running();
    dropped(&mut feed);
    assert_eq!(feed.next_frame(1, Some(16), 21.0), Some(16));
    let typing = WorldFacts {
        pointer_withheld: true,
        ..at(40.0, vec![window(1, 24.0)])
    };
    assert!(step(&mut feed, &typing).unwrap().bends.is_empty());
    let after = step(&mut feed, &at(60.0, vec![window(1, 24.0)])).unwrap();
    assert!(after.bends.is_empty(), "it does not take up again");
    assert_eq!(feed.next_frame(1, None, 61.0), None);
}

#[test]
fn a_window_moved_by_no_hand_is_not_bent() {
    let mut feed = running();
    step(&mut feed, &at(0.0, vec![window(1, 0.0)])).unwrap();
    let moved = step(&mut feed, &at(10.0, vec![window(1, 24.0)])).unwrap();
    assert!(moved.bends.is_empty() && moved.events.len() == 1);
}

/// What a world keeps by name is always one window's, wherever it reads it.
#[test]
fn a_window_has_one_name_in_every_place_and_no_other_window_has_it() {
    let mut feed = running();
    step(&mut feed, &at(0.0, Vec::new())).unwrap();
    let dragged = |now, x| WorldFacts {
        handling: true,
        ..at(now, vec![window(7, x)])
    };
    let opened = step(&mut feed, &dragged(10.0, 0.0)).unwrap();
    let moved = step(&mut feed, &dragged(20.0, 5.0)).unwrap();
    let name = u64::from(moved.bends[0].window_id_hash);
    assert!(
        matches!(opened.events[..], [WireWorldEvent::WindowOpened { window_id, .. }] if window_id == name)
    );
    assert!(
        matches!(moved.events[..], [WireWorldEvent::WindowMoved { window_id, .. }] if window_id == name)
    );
    assert_eq!((opened.windows[0].id, moved.windows[0].id), (name, name));
    let closed = step(&mut feed, &at(30.0, Vec::new())).unwrap();
    assert!(
        matches!(closed.events[..], [WireWorldEvent::WindowClosed { window_id, .. }] if window_id == name)
    );

    // Two windows whose numbers hash alike are told apart all the same.
    let mut names = Names::default();
    let first = names.give(7);
    let second = names.give(7);
    assert_ne!(first, second);
    assert_eq!((first, names.0.len()), (window_hash(7), 2));
}

#[test]
fn a_target_no_window_can_have_is_bounded_or_left_out() {
    for (toward, told) in [
        ([1.0e9, -3.0], Some([MAX_WINDOW_LATTICE_TARGET, -3.0])),
        ([f32::NAN, 0.0], None),
    ] {
        let mut feed = running();
        step(&mut feed, &at(0.0, Vec::new())).unwrap();
        let mut opening = window(1, 0.0);
        opening.transition = Some(WorldTransition {
            track: 1,
            progress: 0.5,
            fades_out: false,
            toward: Some(toward),
            morph: None,
        });
        let bent = step(&mut feed, &at(10.0, vec![opening])).unwrap();
        assert_eq!(bent.bends[0].toward, told);
    }
}

#[test]
fn a_transition_is_named_by_what_the_window_did_when_it_began() {
    let shown = |mut window: WorldWindow, track, progress, fades_out| {
        window.transition = Some(WorldTransition {
            track,
            progress,
            fades_out,
            toward: None,
            morph: None,
        });
        window
    };
    let mode = |step: Option<Step>| step.unwrap().bends.first().map(|bend| bend.mode);
    let mut feed = running();
    step(&mut feed, &at(0.0, Vec::new())).unwrap();
    let opening = at(10.0, vec![shown(window(1, 0.0), 1, 0.25, false)]);
    assert_eq!(
        mode(step(&mut feed, &opening)),
        Some(WireWindowLatticeMode::Open)
    );
    let opened = at(400.0, vec![shown(window(1, 0.0), 1, 1.0, false)]);
    assert_eq!(mode(step(&mut feed, &opened)), None);

    let mut large = window(1, 0.0);
    large.maximized = true;
    let growing = at(1000.0, vec![shown(large, 2, 0.1, false)]);
    assert_eq!(
        mode(step(&mut feed, &growing)),
        Some(WireWindowLatticeMode::Maximise)
    );
    let mut small = large;
    small.minimized = true;
    // The flag may arrive a moment before the motion does.
    step(&mut feed, &at(2000.0, vec![small]));
    let shrinking = at(2016.0, vec![shown(small, 3, 0.1, true)]);
    assert_eq!(
        mode(step(&mut feed, &shrinking)),
        Some(WireWindowLatticeMode::Minimise)
    );
    let back = at(3000.0, vec![shown(large, 4, 0.1, false)]);
    assert_eq!(
        mode(step(&mut feed, &back)),
        Some(WireWindowLatticeMode::Unminimise)
    );
    let closing = at(9000.0, vec![shown(large, 5, 0.1, true)]);
    assert_eq!(
        mode(step(&mut feed, &closing)),
        Some(WireWindowLatticeMode::Close)
    );
    let mut framed = shown(large, 5, 0.2, true);
    framed.surface = None;
    assert_eq!(mode(step(&mut feed, &at(9010.0, vec![framed]))), None);
}

/// A morph's track as the desktop samples it, `from` microseconds into its
/// way: its theme's hold, then a wait for its program, then its travel, each
/// sample carrying the morph progress the window's effect reads.
fn morph_track(id: u64, from: u64, hold: u64, wait: u64, travel: u64) -> PresentationTrack {
    use crate::desktop_protocol::morph_progress;
    let whole = hold + wait + travel;
    let span = whole - from;
    let steps = span.div_ceil(8_000).clamp(1, 127);
    let step = span.div_ceil(steps);
    let samples = (0..=steps)
        .map(|index| {
            let elapsed = (from + index * step).min(whole);
            let progress = if elapsed < hold {
                let along = elapsed as f32 / hold as f32;
                morph_progress(true, 1.0 - along * along * (3.0 - 2.0 * along))
            } else if elapsed < hold + wait {
                morph_progress(true, 0.0)
            } else {
                let along = (elapsed - hold - wait) as f32 / travel as f32;
                morph_progress(false, 1.0 - (1.0 - along) * (1.0 - along))
            };
            crate::desktop_protocol::PresentationSample {
                opacity: 1000,
                scale: [1000, 1000],
                translation: [0, 0],
                progress: (progress * 1000.0).round() as u16,
            }
        })
        .collect();
    PresentationTrack {
        id,
        step_micros: u32::try_from(step).unwrap(),
        samples,
    }
}

/// A window's program that draws it at its new size midway through a morph
/// has the desktop hand the morph on a new track. The world goes on bending it
/// as the same morph, told how far the morph has come on one even clock
/// through its theme's hold and its travel, standing at the hold's end while
/// the window waits for its program. A morph with no hold of its own sets off
/// from where it stands.
#[test]
fn a_morph_handed_on_a_new_track_midway_goes_on_bending_evenly() {
    for hold in [110_000, 0] {
        const TRAVEL: u64 = 400_000;
        /// The longest the desktop waits for a program, assumed until it draws.
        const MOST_WAIT: u64 = 300_000;
        const REDRAWN: u64 = 150_000;
        for (maximized, mode) in [
            (true, WireWindowLatticeMode::Maximise),
            (false, WireWindowLatticeMode::Unmaximise),
        ] {
            let mut feed = running();
            let mut before = window(1, 0.0);
            before.maximized = !maximized;
            step(&mut feed, &at(0.0, vec![before])).unwrap();
            let waiting = morph_track(2, 0, hold, MOST_WAIT, TRAVEL);
            let drawn = morph_track(3, REDRAWN, hold, REDRAWN - hold, TRAVEL);
            let mut told = Vec::new();
            for elapsed in [
                0, 16_000, 55_000, 100_000, 140_000, 150_000, 200_000, 350_000, 540_000,
            ] {
                let track = if elapsed < REDRAWN { &waiting } else { &drawn };
                let into = elapsed - if elapsed < REDRAWN { 0 } else { REDRAWN };
                let mut shown = before;
                shown.maximized = maximized;
                shown.transition = Some(WorldTransition {
                    track: track.id,
                    progress: into as f32 / track.duration_micros() as f32,
                    fades_out: false,
                    toward: None,
                    morph: MorphStage::of(track, into),
                });
                let now = 1000.0 + elapsed as f64 / 1000.0;
                // A step that would tell the daemon nothing new sends nothing: the bend it
                // had stands.
                let bend = match step(&mut feed, &at(now, vec![shown])) {
                    Some(step) => step.bends.first().copied(),
                    None => told.last().copied(),
                }
                .unwrap_or_else(|| panic!("{mode:?} still bends {elapsed} µs in"));
                assert_eq!(bend.mode, mode, "{elapsed} µs in");
                // The morph's own clock: the hold, the wait at its end, the travel.
                let even = elapsed.min(hold) + elapsed.saturating_sub(REDRAWN);
                let expected = even as f32 / (hold + TRAVEL) as f32;
                assert!(
                    (bend.progress - expected).abs() < 0.02,
                    "{mode:?} held {hold} µs, {elapsed} µs in is told {} for {expected}",
                    bend.progress
                );
                told.push(bend);
            }
            let told: Vec<f32> = told.iter().map(|bend| bend.progress).collect();
            assert!(
                told.windows(2).all(|pair| pair[1] >= pair[0]),
                "{mode:?} never goes back: {told:?}"
            );
            assert!(
                told[told.len() - 1] > 0.9,
                "{mode:?} nears its end: {told:?}"
            );
        }
    }
}

#[test]
fn one_timer_waits_for_the_earliest_display_and_an_idle_world_has_none() {
    let start = seeddesk_core::clock::behaviour();
    let ms = Duration::from_millis;
    let mut wakes = WorldWakes::default();
    assert_eq!(wakes.answered(true, 1, None, start), WakeTimer::Keep);
    assert_eq!(wakes.answered(true, 1, Some(0), start), WakeTimer::Keep);
    assert_eq!(
        wakes.answered(true, 1, Some(250), start),
        WakeTimer::Arm(ms(250))
    );
    // A display showing something protected says nothing waits.
    assert_eq!(wakes.answered(true, 2, None, start), WakeTimer::Keep);
    assert_eq!(wakes.answered(true, 2, Some(900), start), WakeTimer::Keep);
    assert_eq!(
        wakes.answered(true, 1, Some(400), start + ms(50)),
        WakeTimer::Arm(ms(400))
    );
    assert_eq!(
        wakes.answered(true, 1, None, start + ms(60)),
        WakeTimer::Arm(ms(840))
    );
    assert_eq!(wakes.output_gone(2, start + ms(70)), WakeTimer::Cancel);
    assert_eq!(wakes.clear(), WakeTimer::Keep);
    assert_eq!(
        wakes.answered(true, 1, Some(u32::MAX), start),
        WakeTimer::Arm(ms(60_000))
    );
    wakes.fired();
    assert_eq!(wakes.answered(true, 1, None, start), WakeTimer::Keep);
    wakes.answered(true, 1, Some(5), start);
    assert_eq!(wakes.clear(), WakeTimer::Cancel);

    // Its theme brings no world, or its daemon was replaced.
    wakes.answered(true, 1, Some(500), start);
    wakes.answered(true, 2, Some(900), start);
    assert_eq!(
        wakes.answered(false, 1, None, start),
        WakeTimer::Cancel,
        "no other display keeps the timer"
    );
    assert_eq!(wakes.answered(false, 2, Some(5), start), WakeTimer::Keep);
}

fn chrome_rect(x: i32, y: i32, width: i32, height: i32) -> crate::model::Rect {
    crate::model::Rect {
        x,
        y,
        width,
        height,
    }
}

/// The desktop's slots on its second output, which stands right of the first: its panel
/// bar's spare strip linking windows 1 and 2, and window 1's title bar room in two pieces.
fn desktop_chrome(link_controls: bool, react_to_windows: bool) -> WorldChrome {
    use crate::desktop_protocol::{DesktopChromeSlot, DesktopChromeSlotKind};
    let output = chrome_rect(1920, 0, 1920, 1080);
    WorldChrome {
        link_controls,
        react_to_windows,
        slots: vec![
            (
                output,
                DesktopChromeSlot {
                    kind: DesktopChromeSlotKind::PanelBarSpare,
                    output_index: 1,
                    target_window: None,
                    edge: 0,
                    bounds: chrome_rect(2400, 1041, 300, 38),
                    anchor: chrome_rect(2000, 1077, 400, 3),
                    visible_clips: vec![
                        chrome_rect(2400, 1041, 300, 38),
                        chrome_rect(2000, 1077, 400, 3),
                    ],
                    linked_controls: vec![1, 2, 99],
                    active_control_index: Some(1),
                },
            ),
            (
                output,
                DesktopChromeSlot {
                    kind: DesktopChromeSlotKind::WindowTitleSpare,
                    output_index: 1,
                    target_window: Some(1),
                    edge: 0,
                    bounds: chrome_rect(2000, 4, 120, 30),
                    anchor: chrome_rect(1990, 0, 0, 0),
                    visible_clips: vec![chrome_rect(2000, 4, 40, 30), chrome_rect(2080, 4, 40, 30)],
                    linked_controls: Vec::new(),
                    active_control_index: None,
                },
            ),
        ],
        impulses: Vec::new(),
    }
}

fn two_displays() -> Vec<WorldDisplay> {
    vec![
        WorldDisplay {
            output_id: 7,
            bounds: [0.0, 0.0, 1920.0, 1080.0],
            scale: 1.0,
        },
        WorldDisplay {
            output_id: 9,
            bounds: [1920.0, 0.0, 1920.0, 1080.0],
            scale: 1.0,
        },
    ]
}

/// Each slot reaches the world only with its own permission, on the display its output is
/// drawn on, in that display's own pixels, naming windows by the world's names and its group
/// only for the daemon; nothing of it while input is withheld.
#[test]
fn chrome_slots_reach_a_world_only_with_their_permission_and_anonymous() {
    use seeddesk_core::renderer_protocol::{
        panel_bar_group, window_chrome_group, WindowChromePart, WireChromeSlotKind,
    };
    let windows = || vec![window(1, 1990.0), window(2, 2300.0)];
    for (links, titles) in [(false, false), (true, false), (false, true), (true, true)] {
        let mut feed = running();
        let facts = WorldFacts {
            displays: two_displays(),
            chrome: desktop_chrome(links, titles),
            ..at(0.0, windows())
        };
        let told = step(&mut feed, &facts).unwrap();
        assert_eq!((told.links, told.titles), (links, titles));
        let kinds: Vec<_> = told.chrome_slots.iter().map(|slot| slot.kind).collect();
        let mut expected = Vec::new();
        if links {
            expected.push(WireChromeSlotKind::PanelBarSpare);
        }
        if titles {
            expected.push(WireChromeSlotKind::WindowTitleSpare);
        }
        assert_eq!(kinds, expected, "links {links} titles {titles}");
        for slot in &told.chrome_slots {
            assert_eq!(slot.output_id, 9);
            match slot.kind {
                WireChromeSlotKind::PanelBarSpare => {
                    assert_eq!(slot.bounds, [480.0, 1041.0, 300.0, 38.0]);
                    assert_eq!(slot.anchor, [80.0, 1077.0, 400.0, 3.0]);
                    assert_eq!(slot.target_group_id, panel_bar_group(1));
                    // A window the world was not told of is no name of its.
                    assert_eq!(slot.linked_controls, vec![named(1), named(2), 0]);
                    assert_eq!(slot.active_control_index, Some(1));
                    assert_eq!(slot.anonymized_target_id, 0);
                }
                WireChromeSlotKind::WindowTitleSpare => {
                    assert_eq!(
                        slot.visible_clips,
                        vec![[80.0, 4.0, 40.0, 30.0], [160.0, 4.0, 40.0, 30.0]]
                    );
                    assert_eq!(
                        slot.target_group_id,
                        window_chrome_group(1, WindowChromePart::Bar).unwrap()
                    );
                    assert_eq!(slot.anonymized_target_id, named(1));
                    assert_eq!(slot.anchor, [70.0, 0.0, 0.0, 0.0]);
                }
            }
        }
        // Unchanged, nothing is sent again; withheld, every slot is withdrawn.
        assert!(step(&mut feed, &facts).is_none());
        let withheld = step(
            &mut feed,
            &WorldFacts {
                withheld: true,
                ..facts.clone()
            },
        );
        if links || titles {
            let withheld = withheld.unwrap();
            assert!(withheld.chrome_slots.is_empty() && !withheld.links && !withheld.titles);
        }
    }
}

/// A bar button's completed action reaches the world once, as its window's world name, only
/// while the theme's access names linking controls; one taken up without that is never told
/// later, and a repeated click is told again.
#[test]
fn control_impulses_are_told_once_and_only_with_linking_controls() {
    use crate::desktop_protocol::{DesktopControlImpulse, DesktopControlTransition};
    let impulse = |seq, transition| DesktopControlImpulse {
        seq,
        output_index: 1,
        control_window_id: 2,
        transition,
    };
    let controls = |told: &Step| -> Vec<(u64, f32)> {
        told.events
            .iter()
            .filter_map(|event| match *event {
                WireWorldEvent::ControlStateChanged { control_id, value } => {
                    Some((control_id, value))
                }
                _ => None,
            })
            .collect()
    };
    let mut feed = running();
    let windows = || vec![window(1, 0.0), window(2, 300.0)];
    let mut chrome = desktop_chrome(false, false);
    chrome.impulses = vec![impulse(10, DesktopControlTransition::Hide)];
    let facts = WorldFacts {
        displays: two_displays(),
        chrome,
        ..at(0.0, windows())
    };
    let first = step(&mut feed, &facts).unwrap();
    assert!(controls(&first).is_empty());
    // Granted afterwards, the impulse taken up before stays untold.
    let mut granted = facts.clone();
    granted.chrome.link_controls = true;
    let later = step(&mut feed, &granted).unwrap();
    assert!(controls(&later).is_empty());
    // A new click is told, as the window's name, with its transition's value.
    granted.chrome.impulses = vec![
        impulse(10, DesktopControlTransition::Hide),
        impulse(11, DesktopControlTransition::Switch),
    ];
    let told = step(&mut feed, &granted).unwrap();
    assert_eq!(controls(&told), vec![(named(2), 0.5)]);
    // The same answer adopted again tells nothing more; the same click repeated does.
    assert!(step(&mut feed, &granted).is_none());
    granted.chrome.impulses = vec![impulse(12, DesktopControlTransition::Switch)];
    assert_eq!(
        controls(&step(&mut feed, &granted).unwrap()),
        vec![(named(2), 0.5)]
    );
    // Another daemon's world is not told an impulse the last one was.
    feed.daemon_replaced();
    assert!(feed.answered(true, true));
    let fresh = step(&mut feed, &granted).unwrap();
    assert!(controls(&fresh).is_empty());
    // Nothing while input is withheld.
    granted.chrome.impulses = vec![impulse(13, DesktopControlTransition::Show)];
    let withheld = step(
        &mut feed,
        &WorldFacts {
            withheld: true,
            ..granted.clone()
        },
    );
    assert!(withheld.is_none_or(|told| controls(&told).is_empty()));
}

/// Impulses are renumbered on the broker's own count as answers are adopted: an answer adopted
/// again tells nothing again, and a desktop that restarts and counts from 1 again is heard at
/// once, by every feed, each impulse once.
#[test]
fn control_impulses_survive_a_desktop_that_restarts_its_count() {
    use crate::desktop_protocol::{DesktopControlImpulse, DesktopControlTransition};
    let impulse = |seq, transition| DesktopControlImpulse {
        seq,
        output_index: 1,
        control_window_id: 2,
        transition,
    };
    let told = |feed: &mut WorldFeed, ledger: &ImpulseLedger| {
        let mut chrome = desktop_chrome(true, false);
        chrome.impulses = ledger.kept().to_vec();
        let facts = WorldFacts {
            displays: two_displays(),
            chrome,
            ..at(0.0, vec![window(1, 0.0), window(2, 300.0)])
        };
        step(feed, &facts).map_or_else(Vec::new, |step| {
            step.events
                .into_iter()
                .filter_map(|event| match event {
                    WireWorldEvent::ControlStateChanged { value, .. } => Some(value),
                    _ => None,
                })
                .collect::<Vec<_>>()
        })
    };
    let mut ledger = ImpulseLedger::default();
    let (mut first, mut second) = (running(), running());
    assert!(told(&mut first, &ledger).is_empty());
    assert!(told(&mut second, &ledger).is_empty());
    // The desktop's own numbers run high before its restart.
    ledger.adopt(&[impulse(9_000_000, DesktopControlTransition::Hide)]);
    ledger.adopt(&[impulse(9_000_000, DesktopControlTransition::Hide)]);
    assert_eq!(told(&mut first, &ledger), vec![-1.0]);
    ledger.adopt(&[]);
    // Restarted, it counts from 1 again; both feeds hear it, once.
    ledger.adopt(&[impulse(1, DesktopControlTransition::Show)]);
    assert_eq!(told(&mut first, &ledger), vec![1.0]);
    assert_eq!(told(&mut second, &ledger), vec![-1.0, 1.0]);
    assert!(told(&mut first, &ledger).is_empty());
    // The same click repeated is a new impulse.
    ledger.adopt(&[impulse(2, DesktopControlTransition::Switch)]);
    assert_eq!(told(&mut first, &ledger), vec![0.5]);
    assert_eq!(ledger.kept().len(), 3);
    assert!(ledger
        .kept()
        .windows(2)
        .all(|pair| pair[0].seq < pair[1].seq));
}
