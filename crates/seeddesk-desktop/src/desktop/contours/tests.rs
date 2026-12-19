use super::*;
use crate::desktop::tests::{
    attach_portal_monitor_share, desk_state, rect, rehome_displays, validated_wake, AppearanceGuard,
};
use seeddesk_scene::{decode_batch, NodeKind, RectF, SceneBudget, SceneTree};
use seeddesk_ui::appearance as visual;
use theme_access::{grant_for_test, Operation::ReactToWindows};

fn guard() -> AppearanceGuard {
    guard_for(false)
}

fn guard_for(repository: bool) -> AppearanceGuard {
    shown_text::reset();
    retained_scene::reset_session();
    let base = if repository {
        AppearanceGuard::repository_theme("archipelago", |_| {})
    } else {
        AppearanceGuard::theme("archipelago", |_| {})
    };
    base.with_cleanup(|| {
        discard();
        retained_scene::reset_session();
        shown_text::reset();
        reset_portal_indicators();
    })
}

fn desk() -> DesktopState {
    let mut state = desk_state();
    state.windows.truncate(2);
    state.windows[0].decoration = WindowDecoration::Server;
    state.windows[0].title = "Sounding".into();
    state.windows[0].rectangle = rect(240, 340, 360, 242);
    state.windows[1].rectangle = rect(1300, 418, 320, 245);
    migrate_state(state)
}

fn check_both(
    state: &DesktopState,
    trees: &mut [Option<SceneTree>; 2],
    ids: &[u64],
    expected_charts: usize,
) -> Vec<Vec<(RectF, Vec<RectF>)>> {
    let gpu = &state.appearance.gpu_scene;
    let mut found = Vec::with_capacity(2);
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
        let present = expected_charts > 0;
        for &id in ids {
            assert_eq!(
                tree.nodes().values().any(|node| matches!(
                    &node.kind,
                    NodeKind::Image { resource_id, .. } if resource_id.0 == id
                )),
                present
            );
        }
        let mut charts: Vec<_> = tree
            .nodes()
            .values()
            .filter_map(|node| match &node.kind {
                NodeKind::ContourChart { bounds, walls, .. } => Some((*bounds, walls.clone())),
                _ => None,
            })
            .collect();
        charts.sort_by(|a, b| a.0.x.total_cmp(&b.0.x).then(a.0.y.total_cmp(&b.0.y)));
        assert_eq!(charts.len(), expected_charts);
        found.push(charts);
    }
    assert_eq!(found[0], found[1]);
    found
}

#[test]
fn ordinary_geometry_alone_changes_the_chart_and_never_requests_a_frame() {
    let _reset = guard();
    let mut state = desk();
    state.displays[0].scale_percent = 125;
    refresh_scene(&mut state);
    assert!(state.background_rasters.is_empty());
    assert!(active_charts().is_empty());
    let before = (state.scene.clone(), state.capture_scene.clone());
    grant_for_test(&mut state, &[ReactToWindows]);
    retained_scene::reset_session();
    state.appearance.gpu_scene.retained_scene = None;
    state.appearance.gpu_scene.capture_retained_scene = None;
    refresh_scene(&mut state);
    assert_eq!(before, (state.scene.clone(), state.capture_scene.clone()));
    assert!(!state.background_rasters.is_empty());
    assert!(state.background_rasters.iter().all(|r| !r.pointer_opaque));
    // Instruments are native premultiplied overlays; no upscaled full-output wash raster exists.
    assert!(state
        .background_rasters
        .iter()
        .all(|r| r.rectangle != SceneRect::from_logical(state.outputs[0])));
    assert!(state.background_rasters.iter().all(|r| r
        .image
        .pixels
        .as_chunks::<4>()
        .0
        .iter()
        .all(|p| p[..3].iter().all(|&c| c <= p[3]))));
    let original_rasters = state.background_rasters.clone();
    let original_charts = active_charts();
    assert_eq!(original_charts.len(), 1);
    assert_eq!(original_charts[0].walls.len(), 2);
    let mut trees = [None, None];
    let ids: Vec<_> = original_rasters
        .iter()
        .map(|r| retained_scene::fnv1a_64(r.image.id.as_bytes()).max(1))
        .collect();
    let initial_scene_charts = check_both(&state, &mut trees, &ids, 1);

    let repaint = |s: &mut DesktopState| {
        s.background_rasters.clear();
        append(s, false);
        retained_scene::emit_desktop_scenes(s, &[], &[], &[]);
    };
    state.windows.reverse();
    state.windows[0].title = "Other".into();
    state.pointer.x += 20.;
    repaint(&mut state);
    assert!(original_rasters
        .iter()
        .zip(&state.background_rasters)
        .all(|(a, b)| Arc::ptr_eq(&a.image, &b.image)));
    assert_eq!(active_charts(), original_charts);
    assert_eq!(
        check_both(&state, &mut trees, &ids, 1),
        initial_scene_charts
    );

    state.windows[0].rectangle.width += 150;
    repaint(&mut state);
    // Moving/resizing a window updates the retained ContourChart without touching instrument rasters.
    assert!(original_rasters
        .iter()
        .zip(&state.background_rasters)
        .all(|(a, b)| Arc::ptr_eq(&a.image, &b.image)));
    assert_ne!(active_charts(), original_charts);
    assert_ne!(
        check_both(&state, &mut trees, &ids, 1),
        initial_scene_charts
    );

    state.windows[0].rectangle.width -= 150;
    repaint(&mut state);
    assert_eq!(active_charts(), original_charts);
    assert_eq!(
        check_both(&state, &mut trees, &ids, 1),
        initial_scene_charts
    );

    state.windows.reverse();
    refresh_scene(&mut state);
    assert_eq!(validated_wake(state, 1_000_000).wake_after_micros, None);
}

#[test]
fn excluded_windows_and_personal_backgrounds_never_drive_the_chart() {
    let _reset = guard();
    let mut state = desk();
    grant_for_test(&mut state, &[ReactToWindows]);
    let mut target = state.windows.pop().unwrap();
    let draw = |s: &mut DesktopState| {
        s.background_rasters.clear();
        append(s, false);
        active_charts()
    };
    let one = draw(&mut state);
    assert_eq!(one.len(), 1);
    assert_eq!(one[0].walls.len(), 1);
    let ordinary = target.clone();
    for i in 0..6 {
        target.clone_from(&ordinary);
        match i {
            0 => target.presentation.pointer_input = WindowPointerInput::Desktop,
            1 => target.presentation.minimized = true,
            2 => target.presentation.shown = false,
            3 => target.parent = Some(1),
            4 => target.client_modal = true,
            _ => target.mapped = false,
        }
        state.windows.push(target.clone());
        assert_eq!(one, draw(&mut state));
        state.windows.pop();
    }
    state.windows = vec![ordinary; MAX_WINDOWS + 1];
    assert!(draw(&mut state).is_empty());
    assert!(state.background_rasters.is_empty());
    state.windows.clear();
    let none = draw(&mut state);
    assert_eq!(none.len(), 1);
    assert!(none[0].walls.is_empty());
    assert_ne!(none, one);
    let _solid = AppearanceGuard::theme("archipelago", |s| {
        s.preferences.background = visual::Background::Solid { rgb: [2, 3, 5] }
    });
    assert!(draw(&mut state).is_empty());
    assert!(state.background_rasters.is_empty());
}

#[test]
fn final_privacy_decisions_remove_charts_from_both_retained_trees_even_during_selection() {
    for condition in 0..10 {
        let _reset = guard_for(matches!(condition, 1 | 2 | 4));
        let mut state = desk();
        grant_for_test(&mut state, &[ReactToWindows]);
        retained_scene::reset_session();
        refresh_scene(&mut state);
        let ids: Vec<_> = state
            .background_rasters
            .iter()
            .map(|r| retained_scene::fnv1a_64(r.image.id.as_bytes()).max(1))
            .collect();
        assert!(ids.len() > 1);
        let mut trees = [None, None];
        check_both(&state, &mut trees, &ids, 1);
        let bounds = shown_text::shown()
            .lines()
            .iter()
            .find(|line| &*line.text == "Sounding")
            .unwrap()
            .bounds();
        state.pointer = Point {
            x: f64::from(bounds.x + 2),
            y: f64::from(bounds.y + bounds.height / 2),
        };
        let mut modifiers = held_modifiers();
        modifiers.alt = true;
        let previous = HELD_MODIFIERS.with(|held| held.replace(modifiers));
        shown_text::before_button(&mut state, PRIMARY_POINTER_BUTTON, true, None);
        HELD_MODIFIERS.with(|held| held.set(previous));
        state.pointer.x += 28.;
        assert!(shown_text::motion(&state));
        assert!(shown_text::holding());
        state.windows[0].title = "Changed".into();
        match condition {
            0 => grant_for_test(&mut state, &[]),
            1 => state.target_geometry.caret_sensitive = true,
            2 => state.target_geometry.host_card_shown = true,
            3 => update_generation_state(&mut state, |g| g.lock = Some(Lock::default())),
            4 => {
                attach_portal_monitor_share(
                    &mut state,
                    "/org/freedesktop/portal/desktop/session/1_2/share",
                    91,
                    1,
                );
                assert!(theme_access::allows(&state, ReactToWindows));
            }
            5 => {
                Arc::make_mut(state.theme_access.as_mut().unwrap()).preview_owner =
                    Some("b".repeat(32))
            }
            _ => {
                let mut snapshot = visual::current();
                match condition {
                    6 => snapshot.preferences.high_contrast = true,
                    7 => snapshot.preferences.reduced_motion = true,
                    8 => snapshot.preferences.screen_effects = false,
                    _ => snapshot = visual::Snapshot::default(),
                }
                visual::adopt(snapshot);
            }
        }
        refresh_scene(&mut state);
        assert!(state.background_rasters.is_empty(), "condition {condition}");
        assert!(active_charts().is_empty(), "condition {condition}");
        assert!(ATLAS.with(|held| held.borrow().is_none()));
        check_both(&state, &mut trees, &ids, 0);
    }
    // Built-in Archipelago stays visible across sensitive fields, host cards
    // and passive sharing indicators.
    for condition in [1, 2, 4] {
        let _reset = guard();
        let mut state = desk();
        grant_for_test(&mut state, &[ReactToWindows]);
        retained_scene::reset_session();
        refresh_scene(&mut state);
        assert!(!state.background_rasters.is_empty());
        assert_eq!(active_charts().len(), 1);
        let ids: Vec<_> = state
            .background_rasters
            .iter()
            .map(|r| retained_scene::fnv1a_64(r.image.id.as_bytes()).max(1))
            .collect();
        let mut trees = [None, None];
        check_both(&state, &mut trees, &ids, 1);
        match condition {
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
            !state.background_rasters.is_empty(),
            "built-in archipelago stays visible for condition {condition}"
        );
        assert_eq!(active_charts().len(), 1);
        check_both(&state, &mut trees, &ids, 1);
    }
}

#[test]
fn scaled_displays_fit_migration_and_reuse_idle_ink() {
    use seeddesk_core::clock::{measurement_cpu, CpuClock};
    use seeddesk_core::desktop_protocol::validate_migration;
    let _reset = guard();
    assert!(!eligible(OutputGrid {
        output: rect(0, 0, 4500, 2800),
        scale_percent: 200
    }));
    assert!(!eligible(OutputGrid {
        output: rect(0, 0, 8300, 640),
        scale_percent: 100
    }));
    let mut state = desk();
    state.outputs = vec![
        rect(0, 0, 1920, 1080),
        rect(1920, 0, 1536, 864),
        rect(0, 1080, 800, 600),
    ];
    rehome_displays(&mut state);
    let second = &mut state.displays[1];
    second.scale_percent = 125;
    second.mode.width = 1920;
    second.mode.height = 1080;
    second.modes = vec![second.mode];
    state.windows[1].rectangle = rect(2050, 330, 430, 310);
    grant_for_test(&mut state, &[ReactToWindows]);
    let before = state.clone();
    let mut state = migrate_state(state);
    validate_migration(&before, &state).unwrap();
    let charts = active_charts();
    assert_eq!(charts.len(), MAX_OUTPUTS);
    assert_eq!(charts[0].output, state.outputs[0]);
    assert_eq!(charts[1].output, state.outputs[1]);
    // No upscaled full-output wash raster is emitted for any display.
    for &output in &state.outputs {
        assert!(!state
            .background_rasters
            .iter()
            .any(|r| r.rectangle == SceneRect::from_logical(output)));
    }
    let cpu = || measurement_cpu(CpuClock::Thread).unwrap_or_default();
    let mut peak = 0;
    for movement in [0, 1, 2] {
        let start = cpu();
        let mut revisions = std::collections::BTreeSet::new();
        for _ in 0..32 {
            for window in &mut state.windows[..movement] {
                window.rectangle.x += 2;
            }
            state.background_rasters.clear();
            append(&mut state, false);
            state.background_id =
                composition_identity(&state.background, &state.background_rasters);
            retained_scene::emit_desktop_scenes(&mut state, &[], &[], &[]);
            revisions.insert(
                state
                    .appearance
                    .gpu_scene
                    .retained_scene
                    .as_ref()
                    .unwrap()
                    .revision,
            );
            let bytes = state
                .background_rasters
                .iter()
                .map(|r| r.image.pixels.len())
                .sum::<usize>();
            assert!((1..=MAX_BYTES).contains(&bytes));
            peak = peak.max(bytes);
        }
        let elapsed = cpu().saturating_sub(start);
        assert_eq!(revisions.len(), if movement == 0 { 1 } else { 32 });
        eprintln!("Archipelago 2 outputs at 100% and 125%, {movement} moving, mean thread CPU including retained scene delta {:?}, peak {peak} bytes", elapsed / 32);
    }
    let image = state.background_rasters[0].clone();
    state.background_rasters = vec![image; MAX_RASTER_SCENE_ELEMENTS];
    append(&mut state, false);
    assert_eq!(state.background_rasters.len(), MAX_RASTER_SCENE_ELEMENTS);
    assert!(active_charts().is_empty());
}

#[test]
fn only_current_plates_and_live_geometry_reach_the_chart() {
    use seeddesk_core::clock::{measurement_cpu, CpuClock};
    let _reset = guard();
    let mut state = desk();
    state.outputs = vec![rect(0, 0, 2560, 1440), rect(2560, 0, 2560, 1440)];
    rehome_displays(&mut state);
    state = migrate_state(state);
    grant_for_test(&mut state, &[ReactToWindows]);
    let cpu = || measurement_cpu(CpuClock::Thread).unwrap_or_default();
    let (send, receive) = ArtDelivery::test_channel();
    let mut handoff = None;
    let start = cpu();
    append_with(&mut state, false, |grids, spec, delivery| {
        handoff = Some(delivery);
        send.launch("chart-plates", grids, spec, paint_charts)
    });
    let launched = cpu().saturating_sub(start);
    assert!(backgrounds_preparing(false) && !backgrounds_preparing(true));
    assert!(state.background_rasters.is_empty());
    assert!(active_charts().is_empty());
    let plates = receive.recv().unwrap();
    assert_eq!(plates.len(), 2);
    assert!(plates.iter().all(|c| c.walls.is_empty() && !c.active));
    let shared_rose = Arc::clone(&plates[0].instruments[0].image);
    assert!(Arc::ptr_eq(&shared_rose, &plates[1].instruments[0].image));
    state.windows[0].rectangle.x += 247;
    assert!(handoff.unwrap().supply(plates));
    let start = cpu();
    append_with(&mut state, false, |_, _, _| {
        panic!("moving a window replaced the plate")
    });
    let id = composition_identity(&state.background, &state.background_rasters);
    let adopted = cpu().saturating_sub(start);
    let first = std::mem::take(&mut state.background_rasters);
    let first_charts = active_charts();
    assert!(!preparing());
    assert_eq!(first_charts.len(), 2);
    assert!(Arc::ptr_eq(&first[0].image, &shared_rose));
    let start = cpu();
    append(&mut state, false);
    assert_eq!(
        id,
        composition_identity(&state.background, &state.background_rasters)
    );
    let reuse = cpu().saturating_sub(start);
    assert!(first
        .iter()
        .zip(&state.background_rasters)
        .all(|(a, b)| Arc::ptr_eq(&a.image, &b.image)));
    assert_eq!(active_charts(), first_charts);
    eprintln!("Archipelago 2x1440p thread CPU, launch {launched:?}, adoption {adopted:?}, reuse {reuse:?}");
    discard();
    state.background_rasters.clear();
    append(&mut state, false);
    assert_eq!(first, state.background_rasters);
    assert_eq!(active_charts(), first_charts);

    for mode in 0..5 {
        discard();
        state.background_rasters.clear();
        let mut work = None;
        append_with(&mut state, false, |grids, spec, delivery| {
            work = Some((grids, spec, delivery));
            true
        });
        let (grids, spec, delivery) = work.unwrap();
        let saved = state.clone();
        match mode {
            0 => grant_for_test(&mut state, &[]),
            1 => state.appearance.lock_screen = true,
            2 => state.displays[0].name.push_str(" replacement"),
            3 => backgrounds::discard_history(),
            _ => (),
        }
        let unexpected = |_, _, _| panic!("overlapping chart preparation");
        append_with(&mut state, mode == 4, unexpected);
        assert!(state.background_rasters.is_empty());
        assert!(active_charts().is_empty());
        assert_eq!(preparing(), matches!(mode, 2 | 3));
        state = saved;
        append_with(&mut state, false, unexpected);
        assert!(preparing());
        assert!(!delivery.supply(paint_charts(grids, &spec)));
        append(&mut state, false);
        assert!(!preparing());
        assert_eq!(state.background_rasters, first);
        assert_eq!(active_charts(), first_charts);
    }
}

#[test]
fn many_hills_across_two_displays_publish_native_charts_in_both_trees() {
    use seeddesk_core::clock::{measurement_cpu, CpuClock};
    use seeddesk_core::desktop_protocol::validate_migration;
    let _reset = guard();
    let mut state = desk();
    state.outputs = vec![rect(0, 0, 2560, 1440), rect(2560, 0, 2560, 1440)];
    rehome_displays(&mut state);
    state = migrate_state(state);
    grant_for_test(&mut state, &[ReactToWindows]);
    let cpu = || measurement_cpu(CpuClock::Thread).unwrap_or_default();
    let start = cpu();
    append(&mut state, false);
    state.background_id = composition_identity(&state.background, &state.background_rasters);
    let cold = cpu().saturating_sub(start);
    eprintln!(
        "Archipelago synchronous reference without a worker, two 2560x1440 instrument plates and hashes {cold:?}"
    );
    ATLAS.with(|held| {
        let held = held.borrow();
        let charts = &held.as_ref().unwrap().charts;
        assert!(Arc::ptr_eq(
            &charts[0].instruments[0].image,
            &charts[1].instruments[0].image
        ));
        assert_ne!(charts[0].walls, charts[1].walls);
    });
    let sample = state.windows[0].clone();
    let mut trees = [None, None];
    retained_scene::reset_session();
    state.appearance.gpu_scene.retained_scene = None;
    state.appearance.gpu_scene.capture_retained_scene = None;
    for n in (2..=6).chain([1]) {
        state.windows.clear();
        for output in 0..2 {
            for i in 0..n {
                let mut window = sample.clone();
                window.id = (1 + output * n + i) as u64;
                window.rectangle = rect(
                    output * 2560 + 310 + 840 * (i % 3),
                    260 + 705 * (i / 3),
                    240,
                    162,
                );
                state.windows.push(window);
            }
        }
        let before = state.clone();
        state.background_rasters.clear();
        append(&mut state, false);
        state.background_id = composition_identity(&state.background, &state.background_rasters);
        validate_migration(&before, &state).unwrap();
        let bytes = state
            .background_rasters
            .iter()
            .map(|r| r.image.pixels.len())
            .sum::<usize>();
        assert!((1..=MAX_BYTES).contains(&bytes));
        assert!(state.background_rasters.len() <= retained_scene::MAX_BACKGROUND_RASTERS);
        let ids = state
            .background_rasters
            .iter()
            .map(|r| retained_scene::fnv1a_64(r.image.id.as_bytes()).max(1))
            .collect::<Vec<_>>();
        retained_scene::emit_desktop_scenes(&mut state, &[], &[], &[]);
        let found = check_both(&state, &mut trees, &ids, 2);
        assert_eq!(found[0][0].1.len(), n as usize);
        assert_eq!(found[0][1].1.len(), n as usize);
        eprintln!(
            "{n} hills per display, {} instrument rasters, {bytes} bytes",
            state.background_rasters.len()
        );
    }
}
