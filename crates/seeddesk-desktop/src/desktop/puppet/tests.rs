use super::*;
use crate::desktop::tests::{
    attach_portal_monitor_share, desk_state, rehome_displays, AppearanceGuard,
};
use seeddesk_scene::{decode_batch, NodeKind, SceneBudget, SceneTree};
use theme_access::Operation::{ReactToWindows, ReadPointer};

fn spec() -> Puppet {
    theme::named("lantern-theatre").unwrap().puppet.unwrap()
}

fn verify(limb: rig::Limb, chain: Chain) {
    let a = limb.joint - limb.root;
    let b = limb.tip - limb.joint;
    assert!((a.length() - f32::from(chain.links[0])).abs() < 0.001);
    assert!((b.length() - f32::from(chain.links[1])).abs() < 0.001);
    let angle = ((a.0 * b.0 + a.1 * b.1) / (a.length() * b.length()))
        .acos()
        .to_degrees();
    assert!(
        angle >= f32::from(chain.flexion[0]) - 0.002
            && angle <= f32::from(chain.flexion[1]) + 0.002,
        "{angle:?} {chain:?}"
    );
    assert_eq!(a.0 * b.1 - a.1 * b.0 > 0., chain.bend == Bend::Left);
}

#[test]
fn unequal_links_reach_and_stop_at_both_limits_on_the_chosen_side() {
    let root = V(-51., 37.);
    let chain = Chain {
        links: [48, 112],
        flexion: [41, 97],
        bend: Bend::Right,
    };
    for chain in [chain, spec().reach, spec().leg] {
        for target in [
            root,
            V(-51., 37.01),
            V(91., -10000.),
            V(9000., 521.),
            V(50., -30.),
        ] {
            let limb = rig::solve(chain, root, target);
            verify(limb, chain);
            if target == V(50., -30.) {
                assert_eq!(limb.tip, target);
            }
        }
    }
}

#[test]
fn reversing_in_flight_preserves_both_landings_and_swaps_support() {
    let mut other = spec();
    other.leg.links = [64, 64];
    other.leg.flexion = [20, 128];
    other.leg.bend = Bend::Left;
    other.reach.links = [108, 49];
    other.stride = 76;
    for spec in [spec(), other] {
        let mut rig = Rig::new();
        let step = u64::from(spec.step_ms) * 1000;
        let right = V(612., -210.);
        let left = V(-615., -225.);
        let mut walk = |t, goal| rig.advance(t, &spec, goal, 365.);
        let initial = walk(0, right);
        let mid = walk(step / 2, right);
        assert_eq!(mid.legs[0].tip, initial.legs[0].tip);
        assert_eq!(mid.legs[1].tip.1, -f32::from(spec.lift));
        assert_eq!(mid, walk(step / 2, left));
        let down = walk(step, left);
        assert!(down.legs[1].tip.0 > mid.legs[1].tip.0);
        let catch = walk(step + step / 2, left);
        assert_eq!(catch.legs[1].tip, down.legs[1].tip);
        assert_eq!(catch.toes[1], down.toes[1]);
        assert!(catch.legs[0].tip.1 < 0.);
        assert!(catch.facing < mid.facing);
        for i in 32..=220 {
            let pose = walk(step * i / 20, left);
            assert!(pose.legs.iter().any(|leg| leg.tip.1 == 0.));
            for leg in pose.legs {
                verify(leg, spec.leg);
            }
            verify(pose.arm, spec.reach);
        }
        let stood = walk(50 * step, left);
        assert_eq!(stood.toes, [-1.; 2]);
        assert!(stood.hip.0 < initial.hip.0);
        assert_eq!(stood, walk(500 * step, left));
        assert!(!rig.active());
    }
}

#[test]
fn planted_stride_uses_elapsed_time_and_idle_does_not_accumulate_travel() {
    let spec = spec();
    let sample = |rate: u64| {
        let mut rig = Rig::new();
        let target = V(580., -298.);
        for i in 0..rate * 3 {
            rig.advance(i * 1_000_000 / rate, &spec, target, 380.);
        }
        let pose = rig.advance(3_000_000, &spec, target, 380.);
        let end = rig.advance(60_000_000, &spec, target, 380.);
        assert!(!rig.active());
        assert_eq!(
            end,
            rig.advance(3_600_000_000, &spec, V(-515., -190.), 380.)
        );
        assert!(rig.active());
        pose
    };
    let base = sample(48);
    for rate in [72, 144, 165, 240] {
        let other = sample(rate);
        for i in 0..2 {
            assert_eq!(base.legs[i].tip, other.legs[i].tip);
        }
        assert!((base.arm.tip - other.arm.tip).length() < 1.5);
        assert!((base.hip - other.hip).length() < 0.3);
    }
}

fn guard() -> AppearanceGuard {
    guard_for(false)
}

fn guard_for(repository: bool) -> AppearanceGuard {
    shown_text::reset();
    retained_scene::reset_session();
    let base = if repository {
        AppearanceGuard::repository_theme("lantern-theatre", |_| {})
    } else {
        AppearanceGuard::theme("lantern-theatre", |_| {})
    };
    base.with_cleanup(|| {
        discard();
        retained_scene::reset_session();
        shown_text::reset();
        reset_portal_indicators();
        invalidate_scene_refresh_cache();
    })
}

fn inspect(state: &DesktopState, trees: &mut [Option<SceneTree>; 2], ids: &[u64], expected: bool) {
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
        for id in ids {
            assert_eq!(tree.nodes().values().any(|node|
                matches!(&node.kind,NodeKind::Image{resource_id,..} if resource_id.0==*id)
            ),expected);
        }
    }
}

#[test]
fn held_text_cannot_retain_the_figure_or_its_stage_on_either_plane() {
    for mode in 0..10 {
        let _guard = guard_for(matches!(mode, 1..=3));
        let mut state = desk_state();
        state.windows.retain(|w| w.id == 1);
        state.windows[0].decoration = WindowDecoration::Server;
        state.windows[0].title = "Marsh".into();
        state.focused_window = Some(1);
        let mut state = migrate_state(state);
        theme_access::grant_for_test(&mut state, &[ReadPointer]);
        retained_scene::reset_session();
        refresh_scene(&mut state);
        let mut trees = [None, None];
        let ids = state
            .background_rasters
            .iter()
            .map(|r| retained_scene::fnv1a_64(r.image.id.as_bytes()).max(1))
            .collect::<Vec<_>>();
        assert_eq!(ids.len(), 7);
        inspect(&state, &mut trees, &ids, true);
        let title = shown_text::shown()
            .lines()
            .iter()
            .find(|line| &*line.text == "Marsh")
            .unwrap()
            .bounds();
        state.pointer = Point {
            x: f64::from(title.x + 2),
            y: f64::from(title.y + title.height / 2),
        };
        let mut modifiers = held_modifiers();
        modifiers.alt = true;
        let previous = HELD_MODIFIERS.with(|v| v.replace(modifiers));
        shown_text::before_button(&mut state, PRIMARY_POINTER_BUTTON, true, None);
        HELD_MODIFIERS.with(|v| v.set(previous));
        state.pointer.x += 23.;
        assert!(shown_text::motion(&state));
        let before = state.background_id;
        state.windows[0].title = "New title".into();
        let _ = advance_motion(&mut state, 20_000);
        refresh_scene(&mut state);
        assert_eq!(before, state.background_id);
        let mut settings = visual::current();
        match mode {
            0 => theme_access::grant_for_test(&mut state, &[]),
            1 => state.target_geometry.caret_sensitive = true,
            2 => state.target_geometry.host_card_shown = true,
            3 => attach_portal_monitor_share(
                &mut state,
                "/org/freedesktop/portal/desktop/session/1_2/share",
                91,
                1,
            ),
            4 => state.appearance.scene_plane = ScenePlane::Exclusive,
            5 => settings.preferences.high_contrast = true,
            6 => settings.preferences.reduced_motion = true,
            7 => settings.preferences.screen_effects = false,
            8 => settings.preferences.theme = theme::ThemeName::new("original").unwrap(),
            _ => update_generation_state(&mut state, |generation| {
                generation.lock = Some(Lock::default())
            }),
        }
        visual::adopt(settings);
        if mode == 4 {
            // The plane is an output of refresh, an input of composition.
            compose_desktop(&mut state, None);
        } else {
            refresh_scene(&mut state);
        }
        assert!(shown_text::holding());
        assert!(THEATRE.with(|t| t.borrow().is_none()), "{mode}");
        assert!(state.background_rasters.is_empty(), "{mode}");
        assert_ne!(before, state.background_id);
        inspect(&state, &mut trees, &ids, false);
    }
    // Built-in Lantern Theatre stays visible across sensitive fields, host
    // cards and passive sharing indicators.
    for mode in [1, 2, 3] {
        let _guard = guard();
        let mut state = desk_state();
        state.windows.retain(|w| w.id == 1);
        state.windows[0].decoration = WindowDecoration::Server;
        state.windows[0].title = "Marsh".into();
        state.focused_window = Some(1);
        let mut state = migrate_state(state);
        theme_access::grant_for_test(&mut state, &[ReadPointer]);
        retained_scene::reset_session();
        refresh_scene(&mut state);
        assert_eq!(state.background_rasters.len(), 7);
        match mode {
            1 => state.target_geometry.caret_sensitive = true,
            2 => state.target_geometry.host_card_shown = true,
            _ => attach_portal_monitor_share(
                &mut state,
                "/org/freedesktop/portal/desktop/session/1_2/share",
                91,
                1,
            ),
        }
        refresh_scene(&mut state);
        assert!(
            THEATRE.with(|t| t.borrow().is_some()) && !state.background_rasters.is_empty(),
            "built-in lantern-theatre stays visible for mode {mode}"
        );
    }
}

#[test]
fn a_held_composition_wakes_on_ordinary_travel_and_clears_on_revocation() {
    let _guard = guard();
    let mut state = desk_state();
    state.windows.clear();
    state.focused_window = None;
    state.set_pointer(Point { x: 1080., y: 345. });
    let mut state = migrate_state(state);
    theme_access::grant_for_test(&mut state, &[ReadPointer]);
    refresh_scene(&mut state);
    state.set_wake_after_micros(None);
    let _ = advance_motion(&mut state, 90_000_000);
    refresh_scene(&mut state);
    let held = HeldComposition::of(&state);
    assert!(THEATRE.with(|t| !t.borrow().as_ref().unwrap().stages[0].rig.active()));
    assert_eq!(motion_wake(), None);
    reset_scene_refresh_counters();
    refresh_scene_for_request(&mut state, held);
    assert_eq!(
        scene_refresh_skips(),
        1,
        "{}",
        last_scene_refresh_miss_reason()
    );
    state.set_pointer(Point { x: 1165., y: 345. });
    refresh_scene_for_request(&mut state, held);
    assert_eq!(last_scene_refresh_miss_reason(), "key:pointer");
    assert_eq!(
        motion_wake(),
        Some(visual::motion::frame_micros().max(MIN_DESKTOP_WAKE_MICROS))
    );
    state.set_wake_after_micros(None);
    let _ = advance_motion(&mut state, 90_000_000);
    refresh_scene_for_request(&mut state, held);
    assert_ne!(held.background, state.background_id);
    assert_eq!(motion_wake(), None);
    let held = HeldComposition::of(&state);
    theme_access::grant_for_test(&mut state, &[]);
    refresh_scene_for_request(&mut state, held);
    assert!(state.background_rasters.is_empty());
    assert!(!watching(&state));
}

#[test]
fn the_stage_is_clipped_passive_and_bound_to_the_exact_builtin_display() {
    let _guard = guard();
    let mut state = desk_state();
    for permissions in [&[][..], &[ReactToWindows]] {
        theme_access::grant_for_test(&mut state, permissions);
        advance(&state, false);
        assert!(!watching(&state));
        let _ground = backgrounds::GridGround::enter(&state, Some(0));
        assert!(print_ground().is_none());
    }
    theme_access::grant_for_test(&mut state, &[ReadPointer]);
    Arc::make_mut(state.theme_access.as_mut().unwrap()).preview_owner = Some("b".repeat(32));
    advance(&state, false);
    assert!(!watching(&state));
    theme_access::grant_for_test(&mut state, &[ReadPointer]);
    let pointer = state.pointer;
    let windows = state.windows.clone();
    advance(&state, false);
    assert!(watching(&state));
    let image = || THEATRE.with(|t| t.borrow().as_ref().unwrap().stages[0].cloth.image.clone());
    let first = image();
    state.displays[0].scale_percent = 150;
    advance(&state, false);
    assert!(!Arc::ptr_eq(&first, &image()));
    append(&mut state);
    assert_eq!(state.pointer, pointer);
    assert_eq!(state.windows, windows);
    assert!(state
        .background_rasters
        .iter()
        .all(|r| !r.pointer_opaque && r.rectangle.fits(state.outputs[0])));
    let mut settings = visual::current();
    settings.preferences.background = visual::Background::Solid { rgb: [3, 12, 67] };
    visual::adopt(settings);
    advance(&state, false);
    assert!(!watching(&state));
}

#[test]
fn moving_paper_reuses_the_backcloth_and_stays_inside_the_pixel_budget() {
    use seeddesk_core::clock::{measurement_cpu, CpuClock};
    let spec = spec();
    let cpu = || measurement_cpu(CpuClock::Thread).unwrap_or_default();
    let grid = OutputGrid {
        output: Rect {
            x: -1920,
            y: -120,
            width: 1920,
            height: 1080,
        },
        scale_percent: 125,
    };
    let start = cpu();
    let mut stage = Stage::new("West", grid, &spec);
    let cloth = stage.cloth.image.clone();
    assert!(cloth.pixels.len() <= 256 * 256 * 4);
    assert!(cloth
        .pixels
        .as_chunks::<4>()
        .0
        .iter()
        .all(|pixel| pixel[3] == 255));
    let stationary = stage
        .wings
        .iter()
        .map(|r| r.image.pixels.len())
        .sum::<usize>()
        + cloth.pixels.len();
    assert!(stationary <= 4 * 1024 * 1024);
    let prepare = cpu().saturating_sub(start);
    let start = cpu();
    let mut largest = 0;
    for i in 0..64 {
        stage.advance(i * 1_000_000 / 165, &spec, Point { x: -310., y: 240. });
        let (_, r) = stage.actor.as_ref().unwrap();
        assert!(Arc::ptr_eq(&stage.cloth.image, &cloth));
        assert!(!r.pointer_opaque && r.rectangle.fits(grid.output));
        largest = largest.max(r.image.pixels.len());
    }
    let active = cpu().saturating_sub(start) / 64;
    assert!(largest <= 752 * 800 * 4);
    let target = Point { x: -310., y: 240. };
    stage.advance(60_000_000, &spec, target);
    let before = stage.actor.as_ref().unwrap().1.image.clone();
    assert!(!stage.rig.active());
    stage.advance(70_000_000, &spec, target);
    assert!(Arc::ptr_eq(&before, &stage.actor.as_ref().unwrap().1.image));
    assert!(before
        .pixels
        .as_chunks::<4>()
        .0
        .iter()
        .all(|px| px[..3].iter().all(|c| *c <= px[3])));
    eprintln!("puppet at 1920x1080 125%, prepare {prepare:?}, active mean {active:?}, largest moving layer {largest} bytes, static {stationary} bytes");
}

#[test]
fn migrations_validate_native_layers_across_two_outputs_and_omit_overflow() {
    use seeddesk_core::desktop_protocol::validate_migration;
    let _guard = guard();
    let mut state = desk_state();
    state.windows.clear();
    state.focused_window = None;
    state.outputs.push(Rect {
        x: -1280,
        y: -43,
        width: 1280,
        height: 720,
    });
    rehome_displays(&mut state);
    for (index, scale) in [125, 200].into_iter().enumerate() {
        state.displays[index].scale_percent = scale;
        let grid = OutputGrid::of(&state, index);
        let display = &mut state.displays[index];
        display.mode.width = grid.device_offset(grid.output.width);
        display.mode.height = grid.device_offset(grid.output.height);
        display.modes = vec![display.mode];
    }
    let mut state = migrate_state(state);
    theme_access::grant_for_test(&mut state, &[ReadPointer]);
    for x in [-905., 1731., 1731.] {
        state.set_pointer(Point { x, y: 278. });
        let before = state.clone();
        refresh_scene(&mut state);
        validate_migration(&before, &state).unwrap();
        assert_eq!(state.background_rasters.len(), 14);
        for elapsed in [173_000, 90_000_000] {
            let before = state.clone();
            let _ = advance_motion(&mut state, elapsed);
            refresh_scene(&mut state);
            validate_migration(&before, &state).unwrap();
        }
        assert_eq!(motion_wake(), None);
    }
    let mut full = state.clone();
    full.background_rasters =
        vec![full.background_rasters[0].clone(); MAX_RASTER_SCENE_ELEMENTS - 1];
    append(&mut full);
    assert_eq!(full.background_rasters.len(), MAX_RASTER_SCENE_ELEMENTS - 1);
    theme_access::grant_for_test(&mut state, &[]);
    let before = state.clone();
    refresh_scene(&mut state);
    validate_migration(&before, &state).unwrap();
    assert!(state.background_rasters.is_empty());
    theme_access::grant_for_test(&mut state, &[ReadPointer]);
    for output in &mut state.outputs {
        output.width = 8192;
    }
    advance(&state, false);
    assert!(!watching(&state));
}

fn three_display_desktop() -> DesktopState {
    let mut state = desk_state();
    state.windows.clear();
    state.focused_window = None;
    state.outputs = vec![
        Rect {
            x: -1966,
            y: 127,
            width: 1966,
            height: 823,
        },
        Rect {
            x: 0,
            y: 0,
            width: 1920,
            height: 1080,
        },
        Rect {
            x: 1920,
            y: 0,
            width: 1920,
            height: 1080,
        },
    ];
    rehome_displays(&mut state);
    for (index, scale) in [175, 200, 100].into_iter().enumerate() {
        state.displays[index].scale_percent = scale;
        let grid = OutputGrid::of(&state, index);
        let display = &mut state.displays[index];
        display.mode.width = grid.device_offset(grid.output.width);
        display.mode.height = grid.device_offset(grid.output.height);
        display.modes = vec![display.mode];
    }
    migrate_state(state)
}

#[test]
fn three_non_mirrored_outputs_each_host_a_stage_and_idle_outputs_keep_cached_layers() {
    use seeddesk_core::desktop_protocol::validate_migration;
    let _guard = guard();
    let mut state = three_display_desktop();
    theme_access::grant_for_test(&mut state, &[ReadPointer]);
    state.set_pointer(Point { x: 2880., y: 360. });
    let before = state.clone();
    refresh_scene(&mut state);
    validate_migration(&before, &state).unwrap();
    assert_eq!(state.background_rasters.len(), 21);
    for output in &state.outputs {
        let on_output = state
            .background_rasters
            .iter()
            .filter(|r| r.rectangle.fits(*output))
            .count();
        assert_eq!(on_output, LAYERS_PER_STAGE, "{output:?}");
    }
    assert!(state.background_rasters.iter().all(|r| !r.pointer_opaque));
    let total_bytes: usize = state
        .background_rasters
        .iter()
        .map(|r| r.image.pixels.len())
        .sum();
    assert!(total_bytes < 24 * 1024 * 1024, "{total_bytes}");

    // Settle all three stages, then move the pointer only on the third output.
    let _ = advance_motion(&mut state, 90_000_000);
    refresh_scene(&mut state);
    assert_eq!(motion_wake(), None);
    let (actor0, cloth0, actor1, cloth1, actor2_before) = THEATRE.with(|held| {
        let held = held.borrow();
        let stages = &held.as_ref().unwrap().stages;
        (
            stages[0].actor.as_ref().unwrap().1.image.clone(),
            stages[0].cloth.image.clone(),
            stages[1].actor.as_ref().unwrap().1.image.clone(),
            stages[1].cloth.image.clone(),
            stages[2].actor.as_ref().unwrap().1.image.clone(),
        )
    });
    state.set_pointer(Point { x: 3420., y: 240. });
    refresh_scene(&mut state);
    assert!(motion_wake().is_some());
    let _ = advance_motion(&mut state, 200_000);
    let before = state.clone();
    refresh_scene(&mut state);
    validate_migration(&before, &state).unwrap();
    THEATRE.with(|held| {
        let held = held.borrow();
        let stages = &held.as_ref().unwrap().stages;
        assert!(Arc::ptr_eq(
            &actor0,
            &stages[0].actor.as_ref().unwrap().1.image
        ));
        assert!(Arc::ptr_eq(&cloth0, &stages[0].cloth.image));
        assert!(Arc::ptr_eq(
            &actor1,
            &stages[1].actor.as_ref().unwrap().1.image
        ));
        assert!(Arc::ptr_eq(&cloth1, &stages[1].cloth.image));
        assert!(!Arc::ptr_eq(
            &actor2_before,
            &stages[2].actor.as_ref().unwrap().1.image
        ));
    });

    // A mirrored fourth display adds no duplicate stage.
    let mut mirrored = state.displays[2].clone();
    let mirrored_output = state.outputs[2];
    mirrored.name = "Display-Mirror".into();
    mirrored.mirror_of = Some(state.displays[2].name.clone());
    state.displays.push(mirrored);
    state.outputs.push(mirrored_output);
    refresh_scene(&mut state);
    assert_eq!(state.background_rasters.len(), 21);

    // Replacing the middle display's background keeps stages on the first and third.
    let mut settings = visual::current();
    settings.preferences.outputs.insert(
        state.displays[1].name.clone(),
        visual::Background::Solid { rgb: [12, 24, 36] },
    );
    visual::adopt(settings);
    refresh_scene(&mut state);
    assert_eq!(state.background_rasters.len(), 14);
    assert_eq!(
        state
            .background_rasters
            .iter()
            .filter(|r| r.rectangle.fits(state.outputs[0]))
            .count(),
        LAYERS_PER_STAGE
    );
    assert_eq!(
        state
            .background_rasters
            .iter()
            .filter(|r| r.rectangle.fits(state.outputs[1]))
            .count(),
        0
    );
    assert_eq!(
        state
            .background_rasters
            .iter()
            .filter(|r| r.rectangle.fits(state.outputs[2]))
            .count(),
        LAYERS_PER_STAGE
    );
}

#[test]
fn off_thread_scenery_worker_adopts_only_matching_authority_and_layout() {
    for mode in 0..6 {
        let _guard = guard();
        let mut state = three_display_desktop();
        theme_access::grant_for_test(&mut state, &[ReadPointer]);
        let mut work = None;
        advance_with(&state, false, |grids, spec, send| {
            assert_eq!(grids.len(), 3);
            work = Some((grids, spec, send));
            true
        });
        let (grids, spec, send) = work.unwrap();
        assert!(!watching(&state));
        assert!(preparing() && backgrounds_preparing(false) && !backgrounds_preparing(true));
        let prior = state.clone();
        let settings = visual::current();
        match mode {
            0 | 1 => (),
            2 => theme_access::grant_for_test(&mut state, &[]),
            3 => state.displays[2].name.push_str(" replacement"),
            4 => {
                let mut changed = settings.clone();
                changed.preferences.theme = theme::ThemeName::new("original").unwrap();
                visual::adopt(changed);
            }
            _ => backgrounds::discard_history(),
        }
        let unexpected = |_, _, _| panic!("overlapping worker");
        advance_with(&state, mode == 1, unexpected);
        assert!(!watching(&state));
        assert_eq!(preparing(), matches!(mode, 0 | 3 | 5), "{mode}");
        visual::adopt(settings);
        state = prior;
        // An identical grant cannot revive work cancelled by revocation or layout change.
        advance_with(&state, false, unexpected);
        assert!(preparing() && !watching(&state));
        assert_eq!(
            send.supply(paint_scenery(grids, &spec)),
            mode == 0,
            "{mode}"
        );
        let mut replacement = false;
        advance_with(&state, false, |grids, spec, send| {
            replacement = true;
            send.supply(paint_scenery(grids, &spec))
        });
        assert_eq!(replacement, mode != 0, "{mode}");
        assert!(watching(&state) && !preparing());
        state.background_rasters.clear();
        append(&mut state);
        assert_eq!(state.background_rasters.len(), 21);
    }

    // Real background thread handoff across three displays.
    let _guard = guard();
    let mut state = three_display_desktop();
    theme_access::grant_for_test(&mut state, &[ReadPointer]);
    let mut handoff = None;
    let (send, receive) = ArtDelivery::test_channel();
    advance_with(&state, false, |grids, spec, delivery| {
        assert_eq!(grids.len(), 3);
        handoff = Some(delivery);
        launch(grids, spec, send)
    });
    assert!(preparing() && backgrounds_preparing(false) && !watching(&state));
    let scenery = receive.recv().unwrap();
    assert_eq!(scenery.len(), 3);
    assert!(handoff.unwrap().supply(scenery));
    advance_with(&state, false, |_, _, _| {
        panic!("worker restarted after delivery")
    });
    assert!(watching(&state) && !preparing() && !backgrounds_preparing(false));
    state.background_rasters.clear();
    append(&mut state);
    assert_eq!(state.background_rasters.len(), 21);
}
