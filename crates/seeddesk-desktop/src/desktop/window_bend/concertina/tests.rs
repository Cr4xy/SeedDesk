use super::*;
use crate::desktop::tests::{
    attach_portal_monitor_share, desk_state, rect, validated_wake, AppearanceGuard,
};
use seeddesk_core::desktop_protocol::{validate_migration, DesktopDragId, WindowDecoration};
use seeddesk_scene::{decode_batch, NodeKind, SceneBudget, SceneTree};
use seeddesk_ui::appearance as visual;
use theme_access::{grant_for_test, Operation};

const GRANTS: [Operation; 3] = [ReadPointer, ReactToWindows, DeformWindows];

fn guard() -> AppearanceGuard {
    guard_for(false)
}

fn guard_for(repository: bool) -> AppearanceGuard {
    shown_text::reset();
    retained_scene::reset_session();
    let base = if repository {
        AppearanceGuard::repository_theme("concertina", |_| {})
    } else {
        AppearanceGuard::theme("concertina", |_| {})
    };
    base.with_cleanup(|| {
        discard_concertina();
        let _ = take_armed_title_bar_press();
        shown_text::reset();
        retained_scene::reset_session();
        reset_portal_indicators();
        invalidate_scene_refresh_cache();
    })
}

fn desk() -> DesktopState {
    desk_with_neighbour(false)
}

fn desk_with_neighbour(extra: bool) -> DesktopState {
    let mut state = desk_state();
    state.windows.retain(|w| w.mapped);
    for w in &mut state.windows {
        w.decoration = WindowDecoration::Server;
        w.rectangle = if w.id == 1 {
            rect(100, 170, 400, 320)
        } else {
            rect(580, 100, 300, 520)
        };
        w.title = if w.id == 1 { "Traveller" } else { "Ledger" }.into();
    }
    if extra {
        let mut next = state.windows.iter().find(|w| w.id == 2).unwrap().clone();
        next.id = 3;
        next.rectangle.x += 45;
        state.windows.push(next);
    }
    let mut state = migrate_state(state);
    grant_for_test(&mut state, &GRANTS);
    state.pointer = Point { x: 166., y: 183. };
    focus_and_raise(&mut state, 1);
    refresh_scene(&mut state);
    state
}

fn grip(state: &mut DesktopState) {
    carry_window_by_its_title_bar(state, 1, PRIMARY_POINTER_BUTTON);
    refresh_scene(state);
}

fn travel(state: &mut DesktopState, dx: i32) {
    state.pointer.x += f64::from(dx);
    continue_window_drag(state);
    refresh_scene(state);
}

fn flat(state: &DesktopState) {
    let gpu = &state.appearance.gpu_scene;
    assert!(gpu.windows.iter().all(|w| w.deform.is_none()));
    assert!(gpu
        .scene_presentations
        .iter()
        .chain(&gpu.capture_presentations)
        .all(|p| p.deform.is_none()));
    assert!(bent_presentation(1).is_none());
    assert_eq!(bends_wake(), None);
}

fn forgot(state: &DesktopState) {
    flat(state);
    assert!(BENDS.with(|b| b.borrow().concertina.is_none()));
}

fn folded(state: &DesktopState) -> &Deformation {
    let gpu = &state.appearance.gpu_scene;
    let t = gpu
        .windows
        .iter()
        .find(|w| w.window == 1)
        .expect("carried window");
    assert!(gpu.accepts_window_input(1) && t.takes_input());
    let bend = t.deform.as_ref().unwrap();
    assert_eq!(bend.frames.len(), 1);
    assert_eq!(bend.lattice, [9, 2]);
    for plane in [&gpu.scene_presentations, &gpu.capture_presentations] {
        assert!(plane
            .iter()
            .any(|r| r.deform.as_ref() == Some(bend) && r.track == t.track));
    }
    assert_eq!(bends_wake(), None);
    bend
}

#[test]
fn concertina_retraces_contact_with_no_wake_and_releases_immediately() {
    let _guard = guard();
    let mut state = desk();
    grip(&mut state);
    travel(&mut state, 80);
    flat(&state);
    let before = state.clone();
    travel(&mut state, 108);
    let bend = folded(&state).clone();
    let unit = SCENE_UNITS_PER_PIXEL;
    assert_eq!(bend.frames[0].offsets[8][0], -108 * unit);
    let at = [state.pointer.x, state.pointer.y].map(|n| n * f64::from(unit));
    assert_eq!(bend.displacement(at).0, [0.; 2]);
    assert_eq!(
        state.windows.iter().find(|w| w.id == 1).unwrap().rectangle,
        rect(288, 170, 400, 320)
    );
    let mut baseline = before;
    baseline.pointer = state.pointer;
    continue_window_drag(&mut baseline);
    validate_migration(&baseline, &state).unwrap();
    let id = bent_presentation(1).unwrap().track.id;
    state = validated_wake(state, 5_000_000);
    assert_eq!(*folded(&state), bend);
    assert_eq!(bent_presentation(1).unwrap().track.id, id);
    // Let any face transition newly observed at the settled position finish.
    state = validated_wake(state, 2_000_000);
    assert_eq!(*folded(&state), bend);
    assert_eq!(state.wake_after_micros, None);
    travel(&mut state, -79);
    assert_eq!(folded(&state).frames[0].offsets[8][0], -29 * unit);
    travel(&mut state, 79);
    assert_eq!(*folded(&state), bend);
    travel(&mut state, -120);
    flat(&state);
    travel(&mut state, 120);
    assert_eq!(*folded(&state), bend);
    update_generation_state(&mut state, |g| g.drag = None);
    refresh_scene(&mut state);
    forgot(&state);
    assert!(state.appearance.gpu_scene.accepts_window_input(1));
    grip(&mut state);
    travel(&mut state, 6);
    flat(&state);
}

#[test]
fn concertina_requires_every_grant_and_forgets_replaced_or_private_inputs() {
    for mask in 0..7 {
        let _guard = guard();
        let mut state = desk();
        let subset: Vec<_> = GRANTS
            .into_iter()
            .enumerate()
            .filter_map(|(i, op)| (mask & (1 << i) != 0).then_some(op))
            .collect();
        grant_for_test(&mut state, &subset);
        grip(&mut state);
        travel(&mut state, 140);
        forgot(&state);
        grant_for_test(&mut state, &GRANTS);
        refresh_scene(&mut state);
        travel(&mut state, -100);
        travel(&mut state, 100);
        folded(&state);
        grant_for_test(&mut state, &subset);
        refresh_scene(&mut state);
        forgot(&state);
    }
    for mode in 0..13 {
        let _guard = guard();
        let _guard = guard_for(matches!(mode, 0 | 1 | 7));
        let mut state = desk();
        grip(&mut state);
        travel(&mut state, 150);
        folded(&state);
        match mode {
            0 => state.target_geometry.caret_sensitive = true,
            1 => state.target_geometry.host_card_shown = true,
            2 => update_generation_state(&mut state, |g| g.lock = Some(Lock::default())),
            3 => {
                Arc::make_mut(state.theme_access.as_mut().unwrap()).preview_owner =
                    Some("b".repeat(32))
            }
            4 | 5 => state
                .remote_input
                .push(seeddesk_core::window_access::RemoteWindowInput {
                    window: if mode == 4 { 1 } else { 2 },
                    paused: mode == 4,
                    pointer: None,
                    regions: vec![],
                    label: String::new(),
                    tint: 0,
                }),
            6 => update_generation_state(&mut state, |g| {
                g.drag.as_mut().unwrap().drag_id = Some(DesktopDragId(5))
            }),
            7 => {
                update_generation_state(&mut state, |g| g.power.notice = Some(PowerNotice::Failed))
            }
            8 => state.appearance.scene_plane = ScenePlane::Exclusive,
            _ => {
                let mut snapshot = visual::current();
                match mode {
                    9 => snapshot.preferences.high_contrast = true,
                    10 => snapshot.preferences.reduced_motion = true,
                    11 => snapshot.preferences.screen_effects = false,
                    _ => snapshot = visual::Snapshot::default(),
                }
                visual::adopt(snapshot);
            }
        }
        compose_desktop(&mut state, None);
        forgot(&state);
    }
    // Built-in Concertina keeps folding over cards, sensitive fields and notices.
    for mode in 0..3 {
        let _guard = guard();
        let mut state = desk();
        grip(&mut state);
        travel(&mut state, 150);
        folded(&state);
        match mode {
            0 => state.target_geometry.caret_sensitive = true,
            1 => state.target_geometry.host_card_shown = true,
            _ => {
                update_generation_state(&mut state, |g| g.power.notice = Some(PowerNotice::Failed))
            }
        }
        compose_desktop(&mut state, None);
        folded(&state);
    }
}

#[test]
fn concertina_only_meets_stationary_ordinary_sides_from_outside() {
    for mode in 0..8 {
        let _guard = guard();
        let mut state = desk();
        let wall = state.windows.iter_mut().find(|w| w.id == 2).unwrap();
        match mode {
            0 => wall.parent = Some(1),
            1 => wall.client_modal = true,
            2 => wall.mapped = false,
            3 => wall.rectangle.x = 390,
            4 => wall.rectangle.y = 680,
            5 => state.pointer.y += 86.,
            _ => {}
        }
        grip(&mut state);
        if mode == 6 {
            state
                .windows
                .iter_mut()
                .find(|w| w.id == 2)
                .unwrap()
                .rectangle
                .x += 1;
        }
        travel(&mut state, if mode == 7 { 430 } else { 146 });
        flat(&state);
    }
    let _guard = guard();
    let mut state = desk();
    state
        .windows
        .iter_mut()
        .find(|w| w.id == 1)
        .unwrap()
        .rectangle
        .x = 940;
    state.pointer.x = 1190.;
    grip(&mut state);
    travel(&mut state, -135);
    assert_eq!(
        folded(&state).frames[0].offsets[0][0],
        75 * SCENE_UNITS_PER_PIXEL
    );
    update_generation_state(&mut state, |g| g.drag.as_mut().unwrap().offset_x -= 25.);
    refresh_scene(&mut state);
    flat(&state);
}

#[test]
fn concertina_yields_to_chrome_fallback_and_window_transitions() {
    let _guard = guard();
    let mut state = desk();
    grip(&mut state);
    {
        let _scope = UnpresentedScope::enter();
        travel(&mut state, 130);
        forgot(&state);
    }
    travel(&mut state, -120);
    travel(&mut state, 120);
    folded(&state);
    minimize_window(&mut state, 1);
    refresh_scene(&mut state);
    forgot(&state);
    assert!(minimising_windows().contains(&1));
    state = validated_wake(state, 700_000);
    restore_window(&mut state, 1);
    refresh_scene(&mut state);
    assert!(state
        .appearance
        .gpu_scene
        .windows
        .iter()
        .any(|w| w.window == 1 && w.track.is_some() && !w.takes_input()));
    state = validated_wake(state, 700_000);
    assert!(state.appearance.gpu_scene.accepts_window_input(1));
    forgot(&state);
}

fn hold_title(state: &mut DesktopState) {
    let bounds = shown_text::shown()
        .lines()
        .iter()
        .find(|l| &*l.text == "Ledger")
        .unwrap()
        .bounds();
    state.pointer = Point {
        x: f64::from(bounds.x + 2),
        y: f64::from(bounds.y + bounds.height / 2),
    };
    let mut modifiers = held_modifiers();
    modifiers.alt = true;
    let previous = HELD_MODIFIERS.with(|v| v.replace(modifiers));
    shown_text::before_button(state, PRIMARY_POINTER_BUTTON, true, None);
    HELD_MODIFIERS.with(|v| v.set(previous));
    state.pointer.x += 30.;
    assert!(shown_text::motion(state));
    assert!(shown_text::holding());
}

fn apply_trees(state: &DesktopState, trees: &mut [Option<SceneTree>; 2], track: u64, shown: bool) {
    let gpu = &state.appearance.gpu_scene;
    for (tree, payload) in trees
        .iter_mut()
        .zip([&gpu.retained_scene, &gpu.capture_retained_scene])
    {
        let payload = payload.as_ref().unwrap();
        let batch = decode_batch(&payload.delta_bytes, &SceneBudget::default()).unwrap();
        if payload.is_full_reset {
            *tree = Some(SceneTree::new(batch.scene_id));
        }
        let tree = tree.as_mut().unwrap();
        tree.apply_batch(batch).unwrap();
        // Retained chrome is a static presentation group. The mesh
        // itself belongs only to the broker's window and run records.
        let group = retained_scene::mix_tagged_id(0x19, 6, (0x300u64 << 32) | track, 0);
        assert_eq!(
            tree.nodes().iter().any(|(id, n)| id.0 == group
                && matches!(n.kind, NodeKind::Group { .. })
                && n.animations.is_empty()),
            shown
        );
        assert!(!tree.nodes().values().any(|n| matches!(&n.kind,NodeKind::MaterialPass{shader_id,..} if *shader_id==retained_scene::material_shader_id("seeddesk:window/deform"))));
    }
}

#[test]
fn concertina_withdraws_from_both_trees_on_late_dialog_and_held_revocation() {
    for mode in 0..5 {
        let _guard = guard_for(matches!(mode, 0 | 2 | 3));
        let mut state = desk();
        grip(&mut state);
        retained_scene::reset_session();
        travel(&mut state, 152);
        folded(&state);
        let track = bent_presentation(1).unwrap().track.id;
        let mut trees = [None, None];
        apply_trees(&state, &mut trees, track, true);
        if mode != 0 {
            hold_title(&mut state);
            state.windows.iter_mut().find(|w| w.id == 2).unwrap().title = "Another".into();
        }
        match mode {
            0 => {
                update_generation_state(&mut state, |g| g.power.notice = Some(PowerNotice::Failed))
            }
            1 => grant_for_test(&mut state, &[ReadPointer, ReactToWindows]),
            2 => attach_portal_monitor_share(
                &mut state,
                "/org/freedesktop/portal/desktop/session/1_2/share",
                91,
                1,
            ),
            3 => state.target_geometry.host_card_shown = true,
            _ => {}
        }
        let old = state.scene_id;
        compose_desktop(&mut state, None);
        forgot(&state);
        if mode == 4 || (mode == 2 && old == state.scene_id) {
            assert_eq!(old, state.scene_id);
            shown_text::before_button(&mut state, PRIMARY_POINTER_BUTTON, false, None);
            compose_desktop(&mut state, None);
        }
        if matches!(mode, 0 | 3) {
            assert!(shown_text::private_input_shown(&state), "mode {mode}");
        }
        apply_trees(&state, &mut trees, track, false);
    }
}

#[test]
fn concertina_bounds_an_active_press_and_its_presentation_cost() {
    use seeddesk_core::clock::{measurement_cpu, CpuClock};
    let _guard = guard();
    let mut state = desk();
    grip(&mut state);
    travel(&mut state, 135);
    folded(&state);
    let mut isolated = Bends::default();
    let moving = BTreeSet::new();
    let carried = state.windows.iter().position(|w| w.id == 1).unwrap();
    let wall = state.windows.iter().find(|w| w.id == 2).unwrap().clone();
    for i in 1..MAX_STOPS {
        let mut w = wall.clone();
        w.id = 100 + i as u64;
        w.rectangle.x += i as i32 * 10;
        state.windows.push(w);
    }
    state.windows[carried].rectangle.x = 110;
    compose(&mut isolated, &state, &moving);
    let cpu = || measurement_cpu(CpuClock::Thread).unwrap_or_default();
    let start = cpu();
    let mut count = 0;
    for step in 0..1024 {
        state.windows[carried].rectangle.x = 181 + step % 120;
        isolated.presented.clear();
        compose(&mut isolated, &state, &moving);
        count += isolated.presented.len();
    }
    let elapsed = cpu().saturating_sub(start);
    assert_eq!(count, 1024);
    let p = &isolated.presented[0].1;
    let bend = p.deform.as_ref().unwrap();
    assert_eq!(bend.points(), 18);
    eprintln!("Concertina 64 stops, {count} compositions, {elapsed:?} thread CPU, {} ns per composition, {} bytes of press and outlines, {} JSON bytes per mesh",
        elapsed.as_nanos()/count as u128,std::mem::size_of::<Press>()+isolated.concertina.as_ref().unwrap().stops.capacity()*std::mem::size_of::<Rect>(),serde_json::to_vec(bend).unwrap().len());
    state.windows.push(wall);
    isolated.presented.clear();
    compose(&mut isolated, &state, &moving);
    assert!(isolated.concertina.is_none() && isolated.presented.is_empty());
}

#[test]
fn concertina_keeps_a_real_drag_and_release_on_the_real_hit_map() {
    use crate::desktop::tests::{
        pointer_down_event, pointer_motion, pointer_up_event, validated_event,
    };
    for granted in [false, true] {
        let _guard = guard();
        let mut state = desk();
        if !granted {
            grant_for_test(&mut state, &[]);
        }
        let point = state.pointer;
        state = validated_event(state, pointer_down_event(PRIMARY_POINTER_BUTTON, point));
        state = validated_event(state, pointer_motion(366., 183.));
        let w = state.windows.iter().find(|w| w.id == 1).unwrap();
        assert_eq!(w.rectangle, rect(300, 170, 400, 320));
        if granted {
            folded(&state);
        } else {
            forgot(&state);
        }
        let point = state.pointer;
        state = validated_event(state, pointer_up_event(PRIMARY_POINTER_BUTTON, point));
        forgot(&state);
        assert!(drag_state(&state).is_none());
        assert!(state.appearance.gpu_scene.accepts_window_input(1));
        assert_eq!(
            state.windows.iter().find(|w| w.id == 1).unwrap().rectangle,
            rect(300, 170, 400, 320)
        );
    }
}

#[test]
fn concertina_chooses_the_first_wall_and_does_not_catch_a_corner() {
    let _guard = guard();
    let mut state = desk_with_neighbour(true);
    // desk_state has already composed two windows. Let the third finish opening.
    state = validated_wake(state, 700_000);
    assert!(!window_moving(&state, 3));
    grip(&mut state);
    travel(&mut state, 168);
    assert_eq!(
        folded(&state).frames[0].offsets[8][0],
        -88 * SCENE_UNITS_PER_PIXEL
    );
    travel(&mut state, 300);
    flat(&state);
    travel(&mut state, -300);
    flat(&state);
    travel(&mut state, -168);
    // At x=580 the carried window is still above the wall's top.
    // It meets the top, never the side, despite ending in overlap.
    state
        .windows
        .iter_mut()
        .find(|w| w.id == 2)
        .unwrap()
        .rectangle
        .y = 650;
    state
        .windows
        .iter_mut()
        .find(|w| w.id == 3)
        .unwrap()
        .rectangle
        .y = 650;
    refresh_scene(&mut state);
    state.pointer.y += 210.;
    travel(&mut state, 174);
    flat(&state);
    travel(&mut state, 10);
    flat(&state);
}

#[test]
fn concertina_releases_to_the_normal_snap_target() {
    use crate::desktop::tests::{
        pointer_down_event, pointer_motion, pointer_up_event, validated_event,
    };
    let _guard = guard();
    let state = desk();
    let point = state.pointer;
    let state = validated_event(state, pointer_down_event(PRIMARY_POINTER_BUTTON, point));
    let state = validated_event(state, pointer_motion(366., 183.));
    folded(&state);
    let state = validated_event(state, pointer_motion(1., 320.));
    flat(&state);
    let slot = window_snap_target(&state, drag_state(&state).unwrap()).unwrap();
    assert_eq!(slot.slot, WindowSlot::half(SlotBand::First));
    let point = state.pointer;
    let state = validated_event(state, pointer_up_event(PRIMARY_POINTER_BUTTON, point));
    assert_eq!(
        state.windows.iter().find(|w| w.id == 1).unwrap().rectangle,
        slot.rectangle
    );
    forgot(&state);
}

#[test]
fn concertina_requires_an_outside_crossing_after_reauthorisation_or_pause() {
    use crate::desktop::tests::{pipe_round, restore_state, PipeExchange};

    // Replacing a transport payload keeps the press. Restoring the same
    // geometry or rejecting the proposed press must break contact instead.
    {
        let _guard = guard();
        let mut state = desk();
        grip(&mut state);
        travel(&mut state, 140);
        let mesh = folded(&state).clone();
        state.appearance.gpu_scene.retained_scene = None;
        state.appearance.gpu_scene.capture_retained_scene = None;
        compose_desktop(&mut state, None);
        assert_eq!(folded(&state), &mesh);
        let restored = restore_state(state);
        flat(&restored);
    }
    {
        let _guard = guard();
        let mut exchange = PipeExchange::restored(desk());
        pipe_round(&mut exchange, DesktopChanges::default(), |state| {
            grant_for_test(state, &GRANTS);
            grip(state);
            travel(state, 140);
            folded(state);
        });
        assert!(bent_presentation(1).is_some());
        assert!(matches!(
            complete_request(&mut exchange.held, WireRequest::DiscardAnswer).unwrap(),
            Completed::Discarded
        ));
        assert!(BENDS.with(|b| b.borrow().concertina.is_none()));
        assert!(bent_presentation(1).is_none());
    }

    use seeddesk_core::desktop_protocol::{DisplayPower, HeldDesktopFrame};
    let extended = [
        ReadPointer,
        ReactToWindows,
        DeformWindows,
        Operation::LinkControls,
    ];
    for mode in 0..8 {
        let _guard = guard();
        let mut state = desk();
        if mode == 1 {
            grant_for_test(&mut state, &extended);
        }
        grip(&mut state);
        retained_scene::reset_session();
        travel(&mut state, 140);
        folded(&state);
        let track = bent_presentation(1).unwrap().track.id;
        let mut trees = [None, None];
        apply_trees(&state, &mut trees, track, true);
        match mode {
            0 => grant_for_test(&mut state, &extended),
            1 => grant_for_test(&mut state, &GRANTS),
            2 => state.power.lock_required = true,
            3 => state.power.preparing = true,
            4 => state.power.display_power = DisplayPower::Blank,
            5 => state.power.display_power = DisplayPower::Off,
            _ => {
                state.appearance.held_desktop_frame = Some(HeldDesktopFrame {
                    frame: 1,
                    presented: mode == 6,
                })
            }
        }
        compose_desktop(&mut state, None);
        if mode < 2 {
            flat(&state);
        } else {
            forgot(&state);
        }
        apply_trees(&state, &mut trees, track, false);
        state.appearance.held_desktop_frame = None;
        state.power.lock_required = false;
        state.power.preparing = false;
        state.power.display_power = DisplayPower::On;
        compose_desktop(&mut state, None);
        travel(&mut state, 6);
        flat(&state);
        travel(&mut state, -100);
        flat(&state);
        travel(&mut state, 94);
        folded(&state);
    }
}
