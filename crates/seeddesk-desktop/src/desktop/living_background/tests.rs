use super::*;

fn area(x: i32, y: i32, width: i32, height: i32) -> Rect {
    Rect {
        x,
        y,
        width,
        height,
    }
}

fn choose() -> crate::desktop::tests::AppearanceGuard {
    retained_scene::reset_session();
    crate::desktop::tests::AppearanceGuard::theme("tidepool", |_| {}).with_cleanup(|| {
        retained_scene::reset_session();
        WATER.with(|water| water.borrow_mut().take());
    })
}

fn first_output() -> Option<ActiveWaveFieldOutput> {
    active_wave_fields().into_iter().next()
}

// Apply the actual visible and capture payloads as a renderer would.
// A grant can be lost between incremental frames; visible scenes carry the
// GPU wave field while capture scenes never do.
fn apply_and_extract_waves(
    state: &DesktopState,
    trees: &mut [Option<seeddesk_scene::SceneTree>; 2],
) -> Vec<(
    seeddesk_scene::NodeId,
    seeddesk_scene::RectF,
    Vec<seeddesk_scene::RectF>,
)> {
    use seeddesk_scene::{decode_batch, NodeKind, SceneBudget, SceneTree};
    let gpu = &state.appearance.gpu_scene;
    let mut visible_waves = Vec::new();
    for (index, (tree, payload)) in trees
        .iter_mut()
        .zip([&gpu.retained_scene, &gpu.capture_retained_scene])
        .enumerate()
    {
        let payload = payload.as_ref().expect("composition published");
        let batch = decode_batch(&payload.delta_bytes, &SceneBudget::default()).unwrap();
        if payload.is_full_reset {
            *tree = Some(SceneTree::new(batch.scene_id));
        }
        let tree = tree.as_mut().unwrap();
        tree.apply_batch(batch).unwrap();
        let waves: Vec<_> = tree
            .nodes()
            .values()
            .filter_map(|node| match &node.kind {
                NodeKind::WaveField { bounds, walls, .. } => {
                    Some((node.id, *bounds, walls.clone()))
                }
                _ => None,
            })
            .collect();
        if index == 0 {
            visible_waves = waves;
        } else {
            assert!(
                waves.is_empty(),
                "capture scene must never carry a living WaveField"
            );
        }
    }
    visible_waves
}

#[test]
fn waves_need_a_grant_and_drop_private_or_inaccessible_frames() {
    let _reset = choose();
    let mut state = crate::desktop::tests::desk_state();
    // Keep the pointer off changing chrome so this measures only
    // whether the background itself requests any desktop wakeups.
    state.windows.truncate(1);
    state.pointer = Point { x: 660., y: 440. };
    state = crate::desktop::tests::validated_wake(state, 1_000_000);
    retained_scene::reset_session();
    let grant = [theme_access::Operation::ReactToWindows];
    advance_waves(&state, false);
    assert!(first_output().is_none());
    theme_access::grant_for_test(&mut state, &[theme_access::Operation::LinkControls]);
    advance_waves(&state, false);
    assert!(first_output().is_none());
    theme_access::grant_for_test(&mut state, &grant);
    advance_waves(&state, false);
    let initial = first_output().unwrap();
    state.windows[0].rectangle.x += 50;
    advance_waves(&state, false);
    let moved = first_output().unwrap();
    assert_eq!(moved.epoch, initial.epoch);
    assert_ne!(moved.walls, initial.walls);

    // A private frame drops the wave field and bumps the epoch when returning
    // so the renderer initializes a fresh calm basin without replaying old motion.
    advance_waves(&state, true);
    assert!(first_output().is_none());
    advance_waves(&state, false);
    let resumed = first_output().unwrap();
    assert_ne!(resumed.epoch, initial.epoch);
    assert_eq!(resumed.walls, moved.walls);

    compose_desktop(&mut state, None);
    assert!(
        state.background_rasters.is_empty(),
        "GPU wave field emits no CPU background raster bitmaps"
    );
    let mut trees = [None, None];
    let first_waves = apply_and_extract_waves(&state, &mut trees);
    assert_eq!(first_waves.len(), 1);
    let first_id = first_waves[0].0;

    state.windows[0].rectangle.x += 60;
    compose_desktop(&mut state, None);
    let second_waves = apply_and_extract_waves(&state, &mut trees);
    assert_eq!(second_waves.len(), 1);
    assert_eq!(
        second_waves[0].0, first_id,
        "continuous wave motion keeps a stable NodeId across wall updates"
    );
    assert_ne!(second_waves[0].2, first_waves[0].2);
    // The GPU renderer drives wave propagation without desktop CPU wakeups.
    assert!(state.background_rasters.is_empty());

    theme_access::grant_for_test(&mut state, &[]);
    compose_desktop(&mut state, None);
    assert!(apply_and_extract_waves(&state, &mut trees).is_empty());
    assert!(first_output().is_none());

    theme_access::grant_for_test(&mut state, &grant);
    let baseline = visual::current();
    for mode in 0..9 {
        state.target_geometry.host_card_shown = false;
        state.target_geometry.caret_sensitive = false;
        state.appearance.lock_screen = false;
        state.appearance.scene_plane = ScenePlane::default();
        visual::adopt(baseline.clone());
        advance_waves(&state, false);
        assert!(first_output().is_some());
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
            _ => update_generation_state(&mut state, |generation| {
                generation.lock = Some(Lock::default())
            }),
        }
        visual::adopt(snapshot);
        advance_waves(&state, false);
        assert_eq!(
            first_output().is_none(),
            !matches!(mode, 4 | 5),
            "built-in mode {mode}"
        );
    }
    // External Asset Repository themes still retire on sensitive fields and cards.
    {
        let _repo = crate::desktop::tests::AppearanceGuard::repository_theme("tidepool", |_| {});
        state.target_geometry.host_card_shown = false;
        state.target_geometry.caret_sensitive = false;
        state.appearance.lock_screen = false;
        state.appearance.scene_plane = ScenePlane::default();
        update_generation_state(&mut state, |generation| generation.lock = None);
        theme_access::grant_for_test(&mut state, &grant);
        for mode in [4, 5] {
            state.target_geometry.host_card_shown = false;
            state.target_geometry.caret_sensitive = false;
            advance_waves(&state, false);
            assert!(first_output().is_some());
            if mode == 4 {
                state.target_geometry.caret_sensitive = true;
            } else {
                state.target_geometry.host_card_shown = true;
            }
            advance_waves(&state, false);
            assert!(first_output().is_none(), "repository mode {mode}");
        }
    }
}

#[test]
fn waves_follow_only_visible_windows_on_builtin_outputs() {
    let _reset = choose();
    let mut state = crate::desktop::tests::click_focus_state();
    theme_access::grant_for_test(&mut state, &[theme_access::Operation::ReactToWindows]);
    advance_waves(&state, false);
    let still = first_output().unwrap();
    // Moving a hidden window does not alter the sampled walls.
    state.windows[2].rectangle.x += 65;
    advance_waves(&state, false);
    assert_eq!(first_output().unwrap().walls, still.walls);

    state.windows[0].presentation.shown = false;
    state.windows[1].client_modal = true;
    assert_eq!(ordinary_walls(&state, state.outputs[0]), Some(Vec::new()));
    state.windows[1].client_modal = false;
    state.windows[1].presentation.pointer_input = WindowPointerInput::Desktop;
    assert_eq!(ordinary_walls(&state, state.outputs[0]), Some(Vec::new()));
    state.windows[1].presentation.pointer_input = WindowPointerInput::Application;
    state.windows[1].rectangle.x = -150;
    assert_eq!(
        ordinary_walls(&state, state.outputs[0]),
        Some(vec![area(0, 100, 150, 300)])
    );

    // An isolated motion frame confirms desktop wave sampling schedules zero
    // CPU animation wakes because the renderer owns wave simulation timing.
    begin_motion_frame(&mut state);
    advance_waves(&state, false);
    end_motion_frame(&mut state);
    assert_eq!(
        motion_wake(),
        None,
        "{:?}",
        retained_motion_snapshot(&state)
    );
    let outputs = active_wave_fields();
    assert_eq!(outputs.len(), 1);
    assert_eq!(outputs[0].output, state.outputs[0]);

    let mut snapshot = visual::current();
    snapshot.preferences.background = Background::Solid { rgb: [9, 9, 9] };
    snapshot.preferences.outputs.clear();
    let mut second = state.displays[0].clone();
    second.name = "Second".into();
    second.scale_percent = 175;
    second.primary = false;
    let other = area(-720, 0, 720, 900);
    state.displays.push(second);
    state.outputs.push(other);
    snapshot
        .preferences
        .outputs
        .insert("Second".into(), Background::BuiltIn);
    visual::adopt(snapshot.clone());
    advance_waves(&state, false);
    let outputs = active_wave_fields();
    assert_eq!(outputs.len(), 1);
    assert_eq!(outputs[0].output, other);

    snapshot.preferences.outputs.clear();
    visual::adopt(snapshot);
    advance_waves(&state, false);
    assert!(first_output().is_none());
}
