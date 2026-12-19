use super::*;
use crate::desktop::tests::{attach_portal_monitor_share, desk_state, AppearanceGuard};
use seeddesk_scene::{decode_batch, NodeKind, SceneBudget, SceneTree};

fn spec() -> Route {
    theme::named("night-freight").unwrap().route.unwrap()
}

fn area(x: i32, y: i32, width: i32, height: i32) -> Rect {
    Rect {
        x,
        y,
        width,
        height,
    }
}

#[test]
fn sparse_frames_switch_at_the_same_place_and_speed_as_regular_frames() {
    let spec = spec();
    let wall = area(680, 0, 330, 602);
    let barrier = area(680, 0, 330, 900);
    for obstacle in [wall, barrier] {
        for now in [470_000, 680_000, 1_570_000] {
            let mut sparse = Trip::new(1600., 900., 0, &spec);
            let mut regular = Trip::new(1600., 900., 0, &spec);
            sparse.advance(vec![obstacle], 0, &spec);
            regular.advance(vec![obstacle], 0, &spec);
            let changed = sparse.advance(vec![obstacle], now, &spec);
            assert_eq!(changed, obstacle == wall);
            for frame in 1..=now / 10_000 {
                regular.advance(vec![obstacle], frame * 10_000, &spec);
            }
            if now == 470_000 {
                assert!((sparse.speed - f32::from(spec.speed) * (1. - 0.47 / 1.1)).abs() < 0.001);
            }
            assert!((sparse.speed - regular.speed).abs() < 0.001);
            assert!((sparse.head - regular.head).abs() < 0.002);
            assert_eq!(sparse.active(), regular.active());
            assert!((sparse.track.length() - regular.track.length()).abs() < 0.002);
            for distance in 0..=regular.track.length() as usize {
                let s = distance as f32;
                assert!((sparse.track.at(s) - regular.track.at(s)).length() < 0.003);
            }
        }
    }
}

#[test]
fn route_replans_under_braking_without_moving_any_vehicle_and_recovers() {
    let spec = spec();
    let mut trip = Trip::new(1600., 900., 0, &spec);
    let wall = area(680, 0, 330, 602);
    let cutoff = area(870, 560, 230, 340);
    let d = f32::from(spec.spacing);
    trip.advance(vec![wall], 0, &spec);
    trip.advance(vec![wall], 400_000, &spec);
    assert!(trip.speed > 0. && trip.speed < 26.);
    // Even a delayed frame spends only the actual braking distance.
    let mut delayed = Trip::new(1600., 900., 0, &spec);
    let from = delayed.head;
    delayed.advance(vec![area(900, 0, 50, 900)], 15_000_000, &spec);
    assert!((delayed.head - from - f32::from(spec.speed) * 0.55).abs() < 0.001);
    let before = trip.track.clone();
    assert!(trip.advance(vec![wall], 480_000, &spec));
    assert!(trip.track.obstruction(0., &[wall]).is_none());
    assert!(trip.track.length() > before.length() + 30.);
    for i in 0..=spec.cars.len() {
        let s = trip.head - d * i as f32;
        assert!((before.at(s) - trip.track.at(s)).length() < 0.005);
    }
    let mut turning = false;
    for frame in 1..=1200 {
        let old = trip.head;
        trip.advance(vec![wall], 480_000 + frame * 10_000, &spec);
        assert!((trip.head - old).abs() < 0.371);
        let p = trip.track.at(trip.head);
        turning |= p.1 > 640.;
        // Arc distance measured independently by short chords between
        // the actual sampling positions at each end of every coupling.
        for j in 0..spec.cars.len() {
            let s = trip.head - j as f32 * d;
            let mut length = 0.;
            for k in 0..spec.spacing {
                let a = s - f32::from(k);
                length += (trip.track.at(a) - trip.track.at(a - 1.)).length();
            }
            assert!((length - d).abs() < 0.025, "{length}");
        }
    }
    assert!(turning);
    let start = trip.head;
    for i in 0..=120 {
        trip.advance(vec![wall, cutoff], 12_480_000 + i * 10_000, &spec);
    }
    assert!(trip.head > start && trip.head <= start + 21.);
    assert!(!trip.active());
    assert_eq!(trip.speed, 0.);
    let stopped = trip.head;
    trip.advance(vec![wall], 300_000_000, &spec);
    assert_eq!(trip.head, stopped);
    assert!(trip.active());
    trip.advance(vec![wall], 300_010_000, &spec);
    assert!(trip.head > stopped && trip.head < stopped + 0.01);
    let covered = area(600, 500, 240, 300);
    let here = trip.head;
    trip.advance(vec![wall, covered], 300_020_000, &spec);
    assert_eq!(trip.head, here);
    assert!(!trip.active());
    trip.advance(vec![], 301_000_000, &spec);
    for i in 1..=5000 {
        trip.advance(vec![], 301_000_000 + 10_000 * i, &spec);
    }
    assert!(!trip.active());
    assert_eq!(trip.head, trip.track.length());
    assert_eq!(trip.track.at(trip.head), V(1486., 504.));
}

#[test]
fn multiple_bends_clear_thin_walls_and_a_second_arrangement_draws_different_cars() {
    let mut spec = spec();
    let grid = OutputGrid {
        output: area(-1600, 0, 1600, 900),
        scale_percent: 125,
    };
    let now = 1_000_000;
    let walls = vec![area(610, 0, 140, 540), area(1020, 460, 4, 440)];
    let mut trip = Trip::new(1600., 900., 0, &spec);
    trip.advance(walls.clone(), 0, &spec);
    assert!(trip.advance(walls.clone(), now, &spec));
    assert!(trip.track.obstruction(0., &walls).is_none());
    let hazard = area(1391, 480, 1, 40);
    assert!(trip.track.obstruction(0., &[hazard]).is_some());
    let rails = paint::rails(grid, &trip.track, &spec);
    assert!(rails
        .iter()
        .all(|r| r.rectangle.fits(grid.output) && !r.pointer_opaque));
    let freight = paint::vehicles(grid, &trip, &spec);
    assert_eq!(freight.len(), 5);
    let mut ids = std::collections::BTreeSet::new();
    for r in &freight {
        assert!(ids.insert(&r.image.id));
        assert!(
            r.image
                .pixels
                .as_chunks::<4>()
                .0
                .iter()
                .filter(|px| px[3] == 255)
                .count()
                > 750
        );
        assert!(r
            .image
            .pixels
            .as_chunks::<4>()
            .0
            .iter()
            .all(|px| px[..3].iter().all(|v| *v <= px[3])));
    }
    spec.cars = vec![Car::Coach, Car::Coach];
    spec.level = 70;
    spec.spacing = 68;
    spec.colours.swap(4, 5);
    let other = Trip::new(1600., 900., 0, &spec);
    let shuttle = paint::vehicles(grid, &other, &spec);
    assert_eq!(shuttle.len(), 3);
    assert_ne!(shuttle[1].image.id, freight[1].image.id);
    assert_ne!(shuttle[0].rectangle.y, freight[0].rectangle.y);
}

fn guard() -> AppearanceGuard {
    guard_for(false)
}

fn guard_for(repository: bool) -> AppearanceGuard {
    shown_text::reset();
    retained_scene::reset_session();
    let base = if repository {
        AppearanceGuard::repository_theme("night-freight", |_| {})
    } else {
        AppearanceGuard::theme("night-freight", |_| {})
    };
    base.with_cleanup(|| {
        ROUTES.with(|held| held.borrow_mut().take());
        retained_scene::reset_session();
        shown_text::reset();
        reset_portal_indicators();
    })
}

fn absent() -> bool {
    ROUTES.with(|held| held.borrow().is_none())
}

fn check_scene(
    state: &DesktopState,
    trees: &mut [Option<SceneTree>; 2],
    route_ids: &[u64],
    present: bool,
) {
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
        for &id in route_ids {
            assert_eq!(
                tree.nodes().values().any(
                    |node| matches!(&node.kind,NodeKind::Image{resource_id,..} if resource_id.0==id)
                ),
                present
            );
        }
    }
}

#[test]
fn a_selection_veto_freezes_the_route_but_revocation_and_late_sharing_strip_both_scenes() {
    for share in [false, true] {
        let _reset = guard_for(share);
        let mut state = desk_state();
        state.windows.retain(|w| w.id == 1);
        state.windows[0].decoration = WindowDecoration::Server;
        state.windows[0].title = "Timetable".into();
        state.focused_window = Some(1);
        let mut state = migrate_state(state);
        theme_access::grant_for_test(&mut state, &[theme_access::Operation::ReactToWindows]);
        retained_scene::reset_session();
        refresh_scene(&mut state);
        let ids = ROUTES.with(|held| {
            held.borrow().as_ref().unwrap().outputs[0]
                .layers()
                .map(|r| retained_scene::fnv1a_64(r.image.id.as_bytes()).max(1))
                .collect::<Vec<_>>()
        });
        let mut trees = [None, None];
        check_scene(&state, &mut trees, &ids, true);
        let title = shown_text::shown()
            .lines()
            .iter()
            .find(|line| &*line.text == "Timetable")
            .unwrap()
            .bounds();
        state.pointer = Point {
            x: f64::from(title.x + 2),
            y: f64::from(title.y + title.height / 2),
        };
        let mut modifiers = held_modifiers();
        modifiers.alt = true;
        let previous = HELD_MODIFIERS.with(|held| held.replace(modifiers));
        shown_text::before_button(&mut state, PRIMARY_POINTER_BUTTON, true, None);
        HELD_MODIFIERS.with(|held| held.set(previous));
        state.pointer.x += 32.;
        assert!(shown_text::motion(&state));
        let before = state.background_id;
        let scene = state.scene_id;
        state.windows[0].title = "Changed".into();
        let _ = advance_motion(&mut state, 20_000);
        refresh_scene(&mut state);
        assert_eq!(before, state.background_id);
        assert_eq!(scene, state.scene_id);
        if share {
            attach_portal_monitor_share(
                &mut state,
                "/org/freedesktop/portal/desktop/session/1_2/share",
                91,
                1,
            );
        } else {
            theme_access::grant_for_test(&mut state, &[]);
        }
        refresh_scene(&mut state);
        assert!(absent());
        assert_ne!(before, state.background_id);
        assert_ne!(scene, state.scene_id);
        assert!(shown_text::holding());
        check_scene(&state, &mut trees, &ids, false);
        assert!(state
            .background_rasters
            .iter()
            .all(|r| !ids.contains(&retained_scene::fnv1a_64(r.image.id.as_bytes()).max(1))));
    }
}

#[test]
fn only_approved_ordinary_geometry_on_the_builtin_background_drives_a_route() {
    let _reset = guard();
    let mut state = desk_state();
    for operations in [&[][..], &[theme_access::Operation::LinkControls]] {
        theme_access::grant_for_test(&mut state, operations);
        advance(&state, false);
        assert!(absent());
    }
    theme_access::grant_for_test(&mut state, &[theme_access::Operation::ReactToWindows]);
    state.windows[0].client_modal = true;
    state.windows[1].presentation.pointer_input = WindowPointerInput::Desktop;
    assert_eq!(ordinary_walls(&state, state.outputs[0]), Some(vec![]));
    state.windows[0].client_modal = false;
    state.windows[0].rectangle = area(-100, 0, 270, 310);
    assert_eq!(
        ordinary_walls(&state, state.outputs[0]),
        Some(vec![area(0, 0, 170, 310)])
    );
    state.windows = vec![state.windows[0].clone(); path::LIMIT + 1];
    assert!(ordinary_walls(&state, state.outputs[0]).is_none());
    state.windows.truncate(1);
    let baseline = visual::current();
    for mode in 0..11 {
        state.target_geometry.host_card_shown = false;
        state.target_geometry.caret_sensitive = false;
        state.appearance.lock_screen = false;
        state.appearance.scene_plane = ScenePlane::default();
        visual::adopt(baseline.clone());
        advance(&state, false);
        assert!(!absent());
        let mut snapshot = baseline.clone();
        match mode {
            0 => snapshot.preferences.screen_effects = false,
            1 => snapshot.preferences.reduced_motion = true,
            2 => snapshot.preferences.high_contrast = true,
            3 => snapshot.preferences.theme = theme::ThemeName::new("original").unwrap(),
            4 => state.target_geometry.caret_sensitive = true,
            5 => state.target_geometry.host_card_shown = true,
            6 => state.appearance.lock_screen = true,
            7 => state.appearance.scene_plane = ScenePlane::Exclusive,
            8 => snapshot.preferences.background = visual::Background::Solid { rgb: [1, 2, 3] },
            9 => {}
            _ => update_generation_state(&mut state, |generation| {
                generation.lock = Some(Lock::default())
            }),
        }
        visual::adopt(snapshot);
        advance(&state, mode == 9);
        assert_eq!(absent(), !matches!(mode, 4 | 5), "built-in mode {mode}");
    }
    // External Asset Repository themes still pause on sensitive fields and cards.
    {
        let _repo = guard_for(true);
        state.target_geometry.host_card_shown = false;
        state.target_geometry.caret_sensitive = false;
        state.appearance.lock_screen = false;
        state.appearance.scene_plane = ScenePlane::default();
        update_generation_state(&mut state, |generation| generation.lock = None);
        theme_access::grant_for_test(&mut state, &[theme_access::Operation::ReactToWindows]);
        for mode in [4, 5] {
            state.target_geometry.host_card_shown = false;
            state.target_geometry.caret_sensitive = false;
            advance(&state, false);
            assert!(!absent());
            if mode == 4 {
                state.target_geometry.caret_sensitive = true;
            } else {
                state.target_geometry.host_card_shown = true;
            }
            advance(&state, false);
            assert!(absent(), "repository mode {mode}");
        }
    }
}

#[test]
fn moving_frames_reuse_scenery_follow_refresh_and_arrival_releases_the_clock() {
    use seeddesk_core::clock::{measurement_cpu, CpuClock};
    let _reset = guard();
    let mut state = desk_state();
    theme_access::grant_for_test(&mut state, &[theme_access::Operation::ReactToWindows]);
    let cpu = || measurement_cpu(CpuClock::Thread).unwrap_or_default();
    let start = cpu();
    begin_motion_frame(&mut state);
    advance(&state, false);
    end_motion_frame(&mut state);
    let prepare = cpu().saturating_sub(start);
    assert_eq!(
        motion_wake(),
        Some(visual::motion::frame_micros().max(MIN_DESKTOP_WAKE_MICROS))
    );
    let images = || {
        ROUTES.with(|r| {
            let held = r.borrow();
            let journey = &held.as_ref().unwrap().outputs[0];
            (
                journey.rails[0].image.clone(),
                journey.vehicles[0].image.clone(),
            )
        })
    };
    let (track, mut cab) = images();
    ROUTES.with(|r| {
        let mut routes = r.borrow_mut();
        let journey = &mut routes.as_mut().unwrap().outputs[0];
        let spec = spec();
        let now = motion_clock();
        let start = cpu();
        for i in 1..=64 {
            let wall = area(1000 + i as i32, 100, 250, 200);
            journey.advance(now + i * 1_000_000 / 165, &spec, vec![wall]);
            assert!(Arc::ptr_eq(&track, &journey.rails[0].image));
            assert_ne!(cab.id, journey.vehicles[0].image.id);
            cab = journey.vehicles[0].image.clone();
        }
        let active = cpu().saturating_sub(start) / 64;
        let total = journey.layers().map(|r| r.image.pixels.len()).sum::<usize>();
        let rolling = journey.vehicles.iter().map(|r| r.image.pixels.len()).sum::<usize>();
        let start = cpu();
        journey.advance(now + 500_000, &spec, vec![area(780, 0, 350, 720)]);
        journey.advance(now + 980_000, &spec, vec![area(780, 0, 350, 720)]);
        assert!(!Arc::ptr_eq(&track, &journey.rails[0].image));
        let switch = cpu().saturating_sub(start);
        eprintln!("route 1920x1080, 165 Hz, 64 drag frames, prepare {prepare:?}, active mean {active:?}, brake + replan {switch:?}, cached bytes {total}, rolling bytes {rolling}");
    });
    let _ = advance_motion(&mut state, 120_000_000);
    begin_motion_frame(&mut state);
    advance(&state, false);
    end_motion_frame(&mut state);
    assert_eq!(motion_wake(), None);
    let (_, cab) = images();
    advance(&state, false);
    assert!(Arc::ptr_eq(&cab, &images().1));
}
