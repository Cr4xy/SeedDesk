use super::*;
use crate::desktop::tests::{
    attach_portal_monitor_share, desk_state, rehome_displays, AppearanceGuard,
};
use flight::{Cast, Point2};
use seeddesk_core::desktop_protocol::validate_migration;
use seeddesk_scene::{decode_batch, NodeKind, SceneBudget, SceneTree};
use theme_access::Operation::ReactToWindows;

fn area(x: i32, y: i32, width: i32, height: i32) -> Rect {
    Rect {
        x,
        y,
        width,
        height,
    }
}
fn spec() -> Flock {
    theme::named("murmuration").unwrap().flock.unwrap()
}
fn positions(c: &Cast) -> Vec<Point2> {
    c.birds.iter().map(|b| b.p).collect()
}
fn ordered(mut points: Vec<Point2>) -> Vec<Point2> {
    points.sort_by(|p, q| p.x.total_cmp(&q.x).then(p.y.total_cmp(&q.y)));
    points
}

#[test]
fn the_same_cast_splits_rebalances_and_reunites_in_two_drawings() {
    let whole = area(0, 0, 1600, 900);
    let mut spiral = spec();
    spiral.formation = (0..96)
        .map(|i| {
            let r = 40. + 4. * i as f32;
            let a = i as f32 * 2.4;
            [(500. + r * a.cos()) as u16, (500. + r * a.sin()) as u16]
        })
        .collect();
    spiral.duration_ms = 1240;
    spiral.sky = 815;
    for s in [spec(), spiral] {
        let n = s.formation.len();
        let original = layout::targets(whole, &s, &[], 20.);
        let mut cast = Cast::new(original.clone());
        let mut now = 0;
        let mut saving = 0.;
        for walls in [
            vec![area(660, 90, 280, 660)],
            vec![area(405, 95, 280, 660)],
            vec![],
        ] {
            let expected = layout::targets(whole, &s, &walls, 20.);
            let left = expected
                .iter()
                .filter(|p| p.x < walls.first().map_or(0, |r| r.x) as f32)
                .count();
            if let Some(r) = walls.first() {
                assert!(if r.x > 600 {
                    left == n / 2
                } else {
                    left < n * 2 / 5 && left > 0
                });
                assert!(expected
                    .iter()
                    .all(|p| p.x < r.x as f32 || p.x > r.right() as f32));
            }
            let before = positions(&cast);
            cast.turn(now, &s, whole, &walls, 20.);
            assert_eq!(positions(&cast), before);
            assert!(cast.active());
            now += u64::from(s.duration_ms) * 1000;
            cast.advance(now, whole, 20.);
            let after = positions(&cast);
            let distance = |points: &[Point2]| {
                before
                    .iter()
                    .zip(points)
                    .map(|(a, b)| (a.x - b.x).powi(2) + (a.y - b.y).powi(2))
                    .sum::<f32>()
            };
            let baseline = distance(&expected);
            let travel = distance(&after);
            assert!(travel <= baseline, "{travel} vs {baseline}");
            saving += baseline - travel;
            let points = ordered(after);
            assert_eq!(points, ordered(expected));
            assert_eq!(points.len(), n);
            assert!(points.windows(2).all(|pair| pair[0] != pair[1]));
            assert!(!cast.active());
        }
        assert!(saving > 0.);
        assert_eq!(ordered(positions(&cast)), ordered(original));
    }
}

#[test]
fn a_reversal_carries_every_position_and_sparse_frames_owe_no_steps() {
    let whole = area(-200, 50, 1500, 900);
    let s = spec();
    let compare = |hz: u64| {
        let mut cast = Cast::new(layout::targets(whole, &s, &[], 20.));
        cast.turn(0, &s, whole, &[area(345, 50, 300, 725)], 20.);
        for n in 1..=hz {
            cast.advance(n * 1_000_000 / hz, whole, 20.);
        }
        let before = positions(&cast);
        assert!(cast.birds.iter().any(|b| b.beat.abs() > 0.9));
        cast.turn(1_000_000, &s, whole, &[], 20.);
        cast.advance(1_000_000, whole, 20.);
        assert_eq!(before, positions(&cast));
        cast.advance(1_000_100, whole, 20.);
        for (a, b) in before.iter().zip(positions(&cast)) {
            assert!((a.x - b.x).abs() < 1. && (a.y - b.y).abs() < 1.);
        }
        cast.advance(u64::MAX, whole, 20.);
        assert!(!cast.active());
        (before, positions(&cast))
    };
    assert_eq!(compare(1), compare(165));
    assert_eq!(compare(48), compare(240));
}

#[test]
fn a_crossing_uses_the_pass_or_travels_under_cover_when_shut() {
    let whole = area(0, 0, 1600, 900);
    for (wall, closed) in [
        (area(700, 60, 220, 620), false),
        (area(700, 0, 220, 900), true),
    ] {
        let s = spec();
        let targets = layout::targets(whole, &s, &[wall], 22.);
        let mut cast = Cast::new(
            targets
                .iter()
                .map(|p| Point2 {
                    x: p.x * 0.35,
                    y: p.y,
                })
                .collect(),
        );
        cast.turn(0, &s, whole, &[wall], 22.);
        let mut covered = false;
        for i in 1..=120 {
            cast.advance(i * 25_000, whole, 22.);
            covered |= cast.birds.iter().any(|b| {
                b.p.x > 700.
                    && b.p.x < 920.
                    && b.p.y > wall.y as f32
                    && b.p.y < wall.bottom() as f32
            });
        }
        assert_eq!(covered, closed);
        assert_eq!(ordered(positions(&cast)), ordered(targets));
    }
}

fn guard() -> AppearanceGuard {
    guard_for(false)
}

fn guard_for(repository: bool) -> AppearanceGuard {
    shown_text::reset();
    retained_scene::reset_session();
    let base = if repository {
        AppearanceGuard::repository_theme("murmuration", |_| {})
    } else {
        AppearanceGuard::theme("murmuration", |_| {})
    };
    base.with_cleanup(|| {
        discard();
        shown_text::reset();
        reset_portal_indicators();
        retained_scene::reset_session();
        invalidate_scene_refresh_cache();
    })
}

fn grant(state: &mut DesktopState) {
    theme_access::grant_for_test(state, &[ReactToWindows]);
}
fn inventory(state: &DesktopState) -> Vec<u64> {
    state
        .background_rasters
        .iter()
        .map(|r| retained_scene::fnv1a_64(r.image.id.as_bytes()).max(1))
        .collect()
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

fn desktop() -> DesktopState {
    let mut state = desk_state();
    state.windows.retain(|w| w.id == 1);
    state.windows[0].decoration = WindowDecoration::Server;
    state.windows[0].title = "Estuary".into();
    state.windows[0].rectangle = area(770, 150, 380, 710);
    state.focused_window = Some(1);
    migrate_state(state)
}

#[test]
fn refusal_and_late_protection_remove_every_layer_on_both_planes() {
    for mode in 0..13 {
        let _guard = guard_for(matches!(mode, 1..=3));
        let mut state = desktop();
        let mut trees = [None, None];
        assert!(state.background_rasters.is_empty() && !live());
        assert_eq!(state.appearance.background_rgba, desktop_background_rgba());
        grant(&mut state);
        refresh_scene(&mut state);
        let ids = inventory(&state);
        assert_eq!(ids.len(), spec().formation.len() + 2);
        theme_access::grant_for_test(&mut state, &[]);
        retained_scene::reset_session();
        refresh_scene(&mut state);
        inspect(&state, &mut trees, &ids, false);
        assert!(!live() && state.background_rasters.is_empty());
        grant(&mut state);
        refresh_scene(&mut state);
        inspect(&state, &mut trees, &ids, true);
        state.windows[0].rectangle.x += 380;
        refresh_scene(&mut state);
        inspect(&state, &mut trees, &ids, true);
        assert!(motion_wake().is_some());
        let previous = state.background_id;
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
            9 => Arc::make_mut(state.theme_access.as_mut().unwrap()).identity[0] ^= 1,
            10 => {
                Arc::make_mut(state.theme_access.as_mut().unwrap()).preview_owner =
                    Some("a".repeat(32))
            }
            11 => state.power.preparing = true,
            _ => update_generation_state(&mut state, |generation| {
                generation.lock = Some(Lock::default())
            }),
        }
        visual::adopt(settings);
        let _ = advance_motion(&mut state, 55_000);
        let old = state.clone();
        if mode == 4 {
            compose_desktop(&mut state, None);
        } else {
            refresh_scene(&mut state);
            validate_migration(&old, &state).unwrap();
        }
        assert!(state.background_rasters.is_empty() && !live(), "{mode}");
        assert_ne!(state.background_id, previous);
        inspect(&state, &mut trees, &ids, false);
    }
}

fn hold(state: &mut DesktopState) {
    let title = shown_text::shown()
        .lines()
        .iter()
        .find(|line| &*line.text == "Estuary")
        .unwrap()
        .bounds();
    state.pointer = Point {
        x: f64::from(title.x + 2),
        y: f64::from(title.y + title.height / 2),
    };
    let mut modifiers = held_modifiers();
    modifiers.alt = true;
    let previous = HELD_MODIFIERS.with(|v| v.replace(modifiers));
    shown_text::before_button(state, PRIMARY_POINTER_BUTTON, true, None);
    HELD_MODIFIERS.with(|v| v.set(previous));
    state.pointer.x += 23.;
    assert!(shown_text::motion(state));
    assert!(shown_text::holding());
}

#[test]
fn a_changed_line_under_selection_retires_both_themes_before_release() {
    let _guard = guard();
    let mut state = desktop();
    grant(&mut state);
    retained_scene::reset_session();
    refresh_scene(&mut state);
    let mut trees = [None, None];
    let ids = inventory(&state);
    assert!(ids.len() > 2);
    inspect(&state, &mut trees, &ids, true);
    hold(&mut state);
    assert!(retiring());
    state.windows[0].title = "New title".into();
    let _spectrum = AppearanceGuard::theme("spectrum", |_| {});
    grant(&mut state);
    refresh_scene(&mut state);
    assert!(!live() && shown_text::holding());
    inspect(&state, &mut trees, &ids, false);
    let prism = inventory(&state);
    assert!(!prism.is_empty());
    theme_access::grant_for_test(&mut state, &[]);
    refresh_scene(&mut state);
    assert!(state.background_rasters.is_empty() && shown_text::holding());
    inspect(&state, &mut trees, &prism, false);
}

#[test]
fn real_minimise_and_unminimise_replan_without_replacing_the_traveller() {
    let _guard = guard();
    let mut state = desktop();
    grant(&mut state);
    refresh_scene(&mut state);
    let tick = |state: &mut DesktopState, us| {
        let before = state.clone();
        let _ = advance_motion(state, us);
        refresh_scene(state);
        validate_migration(&before, state).unwrap();
    };
    tick(&mut state, 500_000);
    let first = state.background_rasters[0].image.clone();
    minimize_window(&mut state, 1);
    refresh_scene(&mut state);
    tick(&mut state, 300_000);
    assert!(!state.windows[0].presentation.shown);
    tick(&mut state, 500_000);
    let here = state.background_rasters[0].rectangle;
    restore_window(&mut state, 1);
    refresh_scene(&mut state);
    assert!(state
        .appearance
        .gpu_scene
        .windows
        .iter()
        .any(|w| w.window == 1 && w.scale[0] < 1000));
    assert_eq!(here, state.background_rasters[0].rectangle);
    tick(&mut state, 90_000);
    tick(&mut state, 270_000);
    assert!(motion_wake().is_some());
    // Let the shell finish any face transition triggered at the end
    // of the restore before checking the idle desktop as a whole.
    for _ in 0..16 {
        tick(&mut state, 250_000);
    }
    SKY.with(|s| {
        assert!(!s.borrow().as_ref().unwrap().skies[0]
            .cast
            .as_ref()
            .unwrap()
            .active())
    });
    assert_eq!(motion_wake(), None);
    assert!(Arc::ptr_eq(&first, &state.background_rasters[0].image));
    let stable = state.background_id;
    tick(&mut state, 10_000_000);
    assert_eq!(state.background_id, stable);
    assert_eq!(motion_wake(), None);
}

#[test]
fn transport_keeps_the_cast_but_session_restore_and_rollback_empty_it() {
    use crate::desktop::tests::{pipe_round, restore_state, PipeExchange};
    let _guard = guard();
    let mut exchange = PipeExchange::restored(desk_state());
    let fly = |state: &mut DesktopState| {
        grant(state);
        refresh_scene(state);
        state.windows[0].rectangle = area(704, 120, 320, 690);
        refresh_scene(state);
        let _ = advance_motion(state, 550_000);
        refresh_scene(state);
        let here = state.background_rasters[0].rectangle;
        let sky = state.background_rasters.last().unwrap().image.clone();
        assert!(motion_wake().is_some());
        state.appearance.gpu_scene.retained_scene = None;
        state.appearance.gpu_scene.capture_retained_scene = None;
        refresh_scene(state);
        assert_eq!(state.background_rasters[0].rectangle, here);
        assert!(Arc::ptr_eq(
            &sky,
            &state.background_rasters.last().unwrap().image
        ));
        assert!(motion_wake().is_some());
    };
    pipe_round(&mut exchange, DesktopChanges::default(), fly);
    assert!(live());
    assert!(matches!(
        complete_request(&mut exchange.held, WireRequest::DiscardAnswer).unwrap(),
        Completed::Discarded
    ));
    assert!(!live());
    let mut state = desktop();
    fly(&mut state);
    let old = state.background_rasters.last().unwrap().image.clone();
    let restored = restore_state(state);
    // Restore may already compose a fresh authorised desktop. No old
    // resources or flight should cross the session boundary.
    assert_ne!(restored.background_rasters.is_empty(), live());
    if let Some(sky) = restored.background_rasters.last() {
        assert!(!Arc::ptr_eq(&old, &sky.image));
        SKY.with(|s| {
            assert!(!s.borrow().as_ref().unwrap().skies[0]
                .cast
                .as_ref()
                .unwrap()
                .active())
        });
    }
}

#[test]
fn only_ordinary_windows_and_builtin_outputs_participate() {
    let _guard = guard();
    let mut state = desk_state();
    state.windows[0].rectangle = area(620, 90, 380, 650);
    state.windows[1].client_modal = true;
    grant(&mut state);
    assert_eq!(
        walls(&state, state.outputs[0]).unwrap(),
        [window_extent(&state.windows[0])]
    );
    let before = state.windows.clone();
    let pointer = state.pointer;
    advance(&state, false);
    assert!(live());
    assert_eq!(before, state.windows);
    assert_eq!(pointer, state.pointer);
    advance(&state, true);
    assert!(!live());
    state.windows = vec![state.windows[0].clone(); MAX_WINDOWS + 1];
    advance(&state, false);
    assert!(!live());
    state.windows.clear();
    state.focused_window = None;
    state.outputs.push(area(-1280, -47, 1280, 720));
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
    grant(&mut state);
    let old = state.clone();
    refresh_scene(&mut state);
    validate_migration(&old, &state).unwrap();
    let count = spec().formation.len() + 2;
    assert_eq!(state.background_rasters.len(), count * 2);
    for (output, layers) in state
        .outputs
        .iter()
        .zip(state.background_rasters.chunks(count))
    {
        let bounds = SceneRect::from_logical(*output);
        for r in layers {
            assert!(!r.pointer_opaque && r.rectangle.x >= bounds.x && r.rectangle.y >= bounds.y);
            assert!(
                r.rectangle.right() <= bounds.right() && r.rectangle.bottom() <= bounds.bottom()
            );
        }
    }
    let sprite = state.background_rasters[0].clone();
    state
        .background_rasters
        .resize(MAX_RASTER_SCENE_ELEMENTS - 1, sprite);
    append(&mut state);
    assert_eq!(
        state.background_rasters.len(),
        MAX_RASTER_SCENE_ELEMENTS - 1
    );
    let mut settings = visual::current();
    settings.preferences.background = visual::Background::Solid { rgb: [33, 14, 60] };
    visual::adopt(settings);
    advance(&state, false);
    assert!(!live());
}

#[test]
fn only_current_grid_and_authority_can_adopt_the_worker_result() {
    for mode in 0..8 {
        let _guard = guard_for(mode == 6);
        let mut state = desktop();
        grant(&mut state);
        let mut work = None;
        advance_with(&state, false, |grids, spec, send| {
            work = Some((grids, spec, send));
            true
        });
        let (grids, spec, send) = work.unwrap();
        assert!(!live());
        assert!(backgrounds_preparing(false));
        assert!(!backgrounds_preparing(true));
        let mut prior = state.clone();
        let settings = visual::current();
        // No geometry at launch should influence the first picture.
        prior.windows[0].rectangle.x += 540;
        state.appearance.gpu_scene.retained_scene = None;
        state.appearance.gpu_scene.capture_retained_scene = None;
        match mode {
            0 | 1 => (),
            2 => theme_access::grant_for_test(&mut state, &[]),
            3 => state.displays[0].name.push_str(" replacement"),
            4 => {
                hold(&mut state);
                assert!(!retiring());
            }
            5 => {
                let mut changed = settings.clone();
                changed.preferences.theme = theme::ThemeName::new("original").unwrap();
                visual::adopt(changed);
            }
            6 => state.target_geometry.caret_sensitive = true,
            _ => backgrounds::discard_history(),
        }
        let unexpected = |_, _, _| panic!("overlapping worker");
        advance_with(&state, mode == 1, unexpected);
        assert!(!live());
        assert_eq!(preparing(), matches!(mode, 0 | 3 | 7));
        if mode == 4 {
            shown_text::reset();
        }
        visual::adopt(settings);
        state = prior;
        // An identical grant is insufficient to revive cancelled work.
        advance_with(&state, false, unexpected);
        assert!(preparing() && !live());
        assert_eq!(send.supply(paint(grids, &spec)), mode == 0);
        let mut replacement = false;
        advance_with(&state, false, |grids, spec, send| {
            replacement = true;
            send.supply(paint(grids, &spec))
        });
        assert_eq!(replacement, mode != 0);
        assert!(live() && !preparing());
        append(&mut state);
        let first = std::mem::take(&mut state.background_rasters);
        assert_eq!(first.len(), spec.formation.len() + 2);
        discard();
        advance(&state, false);
        append(&mut state);
        assert_eq!(state.background_rasters, first);
    }
}

#[test]
fn two_skies_bound_cold_motion_reassignment_and_sleep() {
    use seeddesk_core::clock::{measurement_cpu, CpuClock};
    let _guard = guard();
    let cpu = || measurement_cpu(CpuClock::Thread).unwrap_or_default();
    let mut state = desktop();
    state.outputs = vec![area(-1920, 0, 1920, 1080), area(0, 0, 1920, 1080)];
    rehome_displays(&mut state);
    for (index, scale) in [125, 200].into_iter().enumerate() {
        state.displays[index].scale_percent = scale;
    }
    let mut left = state.windows[0].clone();
    left.id = 2;
    left.rectangle.x -= 1920;
    state.windows.push(left);
    // Start the new window's ordinary opening here, so the final
    // composition can measure an idle shell as well as a landed flock.
    begin_motion_frame(&mut state);
    end_motion_frame(&mut state);
    grant(&mut state);
    let mut handoff = None;
    let (send, receive) = ArtDelivery::test_channel();
    let start = cpu();
    advance_with(&state, false, |grids, spec, delivery| {
        assert_eq!(grids.len(), 2);
        handoff = Some(delivery);
        launch(grids, spec, send)
    });
    let launched = cpu().saturating_sub(start);
    assert!(preparing() && !live());
    let art = receive.recv().unwrap();
    let first = art[0].layers[1].image.clone();
    assert!(handoff.unwrap().supply(art));
    let draw = |state: &mut DesktopState| {
        state.background_rasters.clear();
        let start = cpu();
        advance_with(state, false, |_, _, _| {
            panic!("geometry restarted preparation")
        });
        append(state);
        cpu().saturating_sub(start)
    };
    let adoption = draw(&mut state);
    assert!(live() && !preparing());
    assert_eq!(state.background_rasters.len(), 452);
    assert!(Arc::ptr_eq(&first, &state.background_rasters[225].image));
    let mut peak = std::time::Duration::ZERO;
    let mut total = peak;
    let mut replan = peak;
    let mut bytes = 0;
    let mut unique = std::collections::HashMap::new();
    let mut previous = 0;
    for frame in 0..=180 {
        let now = frame * 1_000_000 / 165;
        let _ = advance_motion(&mut state, now - previous);
        previous = now;
        for (i, window) in state.windows.iter_mut().enumerate() {
            window.rectangle.x = if frame < 90 { 525 } else { 1080 } - i as i32 * 1920;
        }
        begin_motion_frame(&mut state);
        let cost = draw(&mut state);
        end_motion_frame(&mut state);
        // Other shell transitions can finish sooner than the next refresh.
        let frame_interval = visual::motion::frame_micros().max(MIN_DESKTOP_WAKE_MICROS);
        assert!(motion_wake().is_some_and(|wake| wake <= frame_interval));
        assert!(
            SKY.with(|s| s.borrow().as_ref().unwrap().skies.iter().all(|sky| sky
                .cast
                .as_ref()
                .unwrap()
                .active()))
        );
        let mut size = 0;
        for layer in &state.background_rasters {
            size += layer.image.pixels.len();
            unique.insert(layer.image.id.clone(), layer.image.pixels.len());
        }
        if frame == 0 || frame == 90 {
            replan = replan.max(cost);
        } else {
            total += cost;
        }
        peak = peak.max(cost);
        bytes = bytes.max(size);
    }
    let distinct = unique.values().sum::<usize>();
    assert!(bytes < 8 * 1024 * 1024 && distinct < 2 * 1024 * 1024);
    let _ = advance_motion(&mut state, 90_000_000);
    draw(&mut state);
    let here = state.background_rasters.clone();
    state.windows[0].rectangle.x += 1;
    begin_motion_frame(&mut state);
    let idle = draw(&mut state);
    end_motion_frame(&mut state);
    assert_eq!(here, state.background_rasters);
    assert_eq!(motion_wake(), None);
    let a = area(440, 100, 110, 500);
    let b = area(441, 33, 230, 100);
    let before = signature(&[a, b]);
    let after = signature(&[b, Rect { x: 442, ..a }]);
    assert!(before.into_iter().zip(after).any(|(x, y)| x == y));
    state.windows = vec![state.windows[0].clone(); MAX_WINDOWS + 1];
    draw(&mut state);
    assert_eq!(state.background_rasters.len(), 226);
    state.windows.truncate(1);
    draw(&mut state);
    assert_eq!(state.background_rasters.len(), 452);
    assert!(Arc::ptr_eq(&first, &state.background_rasters[225].image));
    eprintln!("Flock two 1920x1080 skies 125% + 200%, thread CPU launch {launched:?}, adoption + append {adoption:?}, 165 Hz advance + append mean {:?}, sudden replan max {replan:?}, peak {peak:?}, idle {idle:?}. Placements {bytes} bytes, distinct images {distinct} bytes",total/179);
}
