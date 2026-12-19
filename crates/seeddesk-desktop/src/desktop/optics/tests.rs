use super::*;
use crate::desktop::tests::{
    attach_portal_monitor_share, desk_state, rehome_displays, AppearanceGuard,
};
use seeddesk_core::desktop_protocol::validate_migration;
use seeddesk_scene::{decode_batch, NodeKind, RectF, SceneBudget, SceneTree};
use seeddesk_ui::appearance as visual;

fn spec() -> Optics {
    theme::named("spectrum").unwrap().optics.unwrap()
}
fn area(x: i32, y: i32, width: i32, height: i32) -> Rect {
    Rect {
        x,
        y,
        width,
        height,
    }
}

fn guard() -> AppearanceGuard {
    guard_for(false)
}

fn guard_for(repository: bool) -> AppearanceGuard {
    shown_text::reset();
    retained_scene::reset_session();
    let base = if repository {
        AppearanceGuard::repository_theme("spectrum", |_| {})
    } else {
        AppearanceGuard::theme("spectrum", |_| {})
    };
    base.with_cleanup(|| {
        PROJECTIONS.with(|p| p.borrow_mut().clear());
        ACTIVE.with(|a| a.borrow_mut().clear());
        LOADING.with(|slot| slot.borrow_mut().take());
        retained_scene::reset_session();
        shown_text::reset();
        reset_portal_indicators();
    })
}

fn grant(state: &mut DesktopState) {
    theme_access::grant_for_test(state, &[theme_access::Operation::ReactToWindows]);
}

fn absent() -> bool {
    PROJECTIONS.with(|p| p.borrow().is_empty()) && ACTIVE.with(|a| a.borrow().is_empty())
}

#[test]
fn optics_reads_only_granted_extents_and_drops_all_cached_geometry_on_withdrawal() {
    let _reset = guard();
    let mut state = desk_state();
    for operations in [&[][..], &[theme_access::Operation::ReadPointer]] {
        theme_access::grant_for_test(&mut state, operations);
        append(&mut state, false);
        assert!(absent());
    }
    grant(&mut state);
    Arc::make_mut(state.theme_access.as_mut().unwrap()).preview_owner = Some("a".repeat(32));
    append(&mut state, false);
    assert!(absent());
    grant(&mut state);
    state.windows[0].rectangle = area(-30, 100, 70, 130);
    state.windows[0].decoration = WindowDecoration::Server;
    state.windows[1].client_modal = true;
    let visible = mirrors(&state, state.outputs[0]).unwrap();
    assert_eq!(visible.len(), 1);
    assert_eq!(visible[0].width, 40);
    assert_eq!(visible[0], area(0, 100, 40, 130));
    state.windows[0].presentation.minimized = true;
    assert_eq!(mirrors(&state, state.outputs[0]), Some(vec![]));
    state.windows[0].presentation.minimized = false;
    state.windows = vec![state.windows[0].clone(); path::LIMIT + 1];
    append(&mut state, false);
    assert!(absent());
    state.windows.truncate(1);
    let original = state.outputs[0];
    state.outputs[0] = area(0, 0, 220, 200);
    append(&mut state, false);
    assert!(absent());
    state.outputs[0] = original;
    let baseline = visual::current();
    for reason in 0..11 {
        visual::adopt(baseline.clone());
        state.target_geometry.host_card_shown = false;
        state.target_geometry.caret_sensitive = false;
        state.appearance.lock_screen = false;
        state.appearance.scene_plane = ScenePlane::default();
        state.background_rasters.clear();
        append(&mut state, false);
        assert!(!absent());
        let mut snapshot = baseline.clone();
        match reason {
            0 => snapshot.preferences.screen_effects = false,
            1 => snapshot.preferences.reduced_motion = true,
            2 => snapshot.preferences.high_contrast = true,
            3 => snapshot.preferences.theme = theme::ThemeName::new("original").unwrap(),
            4 => state.target_geometry.caret_sensitive = true,
            5 => state.target_geometry.host_card_shown = true,
            6 => state.appearance.lock_screen = true,
            7 => state.appearance.scene_plane = ScenePlane::Exclusive,
            8 => snapshot.preferences.background = visual::Background::Solid { rgb: [5, 4, 3] },
            9 => {}
            _ => update_generation_state(&mut state, |g| g.lock = Some(Lock::default())),
        }
        visual::adopt(snapshot);
        state.background_rasters.clear();
        append(&mut state, reason == 9);
        let stays_visible = matches!(reason, 4 | 5);
        assert_eq!(
            absent() && state.background_rasters.is_empty(),
            !stays_visible,
            "built-in reason {reason}"
        );
    }
    // External Asset Repository themes still pause on sensitive fields and cards.
    {
        let _repo = guard_for(true);
        state.target_geometry.host_card_shown = false;
        state.target_geometry.caret_sensitive = false;
        state.appearance.lock_screen = false;
        state.appearance.scene_plane = ScenePlane::default();
        update_generation_state(&mut state, |g| g.lock = None);
        grant(&mut state);
        for reason in [4, 5] {
            state.target_geometry.host_card_shown = false;
            state.target_geometry.caret_sensitive = false;
            state.background_rasters.clear();
            append(&mut state, false);
            assert!(!absent());
            if reason == 4 {
                state.target_geometry.caret_sensitive = true;
            } else {
                state.target_geometry.host_card_shown = true;
            }
            state.background_rasters.clear();
            append(&mut state, false);
            assert!(
                absent() && state.background_rasters.is_empty(),
                "repository {reason}"
            );
        }
    }
}

fn apply(
    state: &DesktopState,
    trees: &mut [Option<SceneTree>; 2],
    ids: &[u64],
    present: bool,
) -> Vec<(RectF, Vec<RectF>)> {
    let gpu = &state.appearance.gpu_scene;
    let mut visible_optics = Vec::new();
    for (index, (tree, payload)) in trees
        .iter_mut()
        .zip([&gpu.retained_scene, &gpu.capture_retained_scene])
        .enumerate()
    {
        let payload = payload.as_ref().unwrap();
        let batch = decode_batch(&payload.delta_bytes, &SceneBudget::default()).unwrap();
        if payload.is_full_reset {
            *tree = Some(SceneTree::new(batch.scene_id))
        }
        let tree = tree.as_mut().unwrap();
        tree.apply_batch(batch).unwrap();
        for id in ids {
            assert_eq!(
                tree.nodes().values().any(
                    |node| matches!(&node.kind, NodeKind::Image { resource_id, .. } if resource_id.0 == *id)
                ),
                present
            );
        }
        let optics_nodes: Vec<_> = tree
            .nodes()
            .values()
            .filter_map(|node| match &node.kind {
                NodeKind::Optics { bounds, walls, .. } => Some((*bounds, walls.clone())),
                _ => None,
            })
            .collect();
        if index == 0 {
            assert_eq!(!optics_nodes.is_empty(), present);
            visible_optics = optics_nodes;
        } else {
            assert!(
                optics_nodes.is_empty(),
                "capture scene must never carry reactive NodeKind::Optics"
            );
        }
    }
    visible_optics
}

#[test]
fn held_text_cannot_preserve_reflections_after_revocation_or_a_late_share() {
    for share in [false, true] {
        let _reset = guard_for(share);
        let mut state = desk_state();
        state.windows.retain(|w| w.id == 1);
        state.windows[0].decoration = WindowDecoration::Server;
        state.windows[0].title = "Diffraction".into();
        state.windows[0].rectangle = area(1450, 190, 400, 400);
        state.focused_window = Some(1);
        let mut state = migrate_state(state);
        grant(&mut state);
        retained_scene::reset_session();
        let before = state.clone();
        refresh_scene(&mut state);
        validate_migration(&before, &state).unwrap();
        let ids = state
            .background_rasters
            .iter()
            .map(|r| retained_scene::fnv1a_64(r.image.id.as_bytes()).max(1))
            .collect::<Vec<_>>();
        assert!(!ids.is_empty());
        let mut trees = [None, None];
        let initial_optics = apply(&state, &mut trees, &ids, true);
        assert_eq!(initial_optics.len(), 1);
        assert_eq!(initial_optics[0].1.len(), 1);
        let title = shown_text::shown()
            .lines()
            .iter()
            .find(|line| &*line.text == "Diffraction")
            .unwrap()
            .bounds();
        state.pointer = Point {
            x: f64::from(title.x + 2),
            y: f64::from(title.y + title.height / 2),
        };
        let mut mods = held_modifiers();
        mods.alt = true;
        let prior = HELD_MODIFIERS.with(|m| m.replace(mods));
        shown_text::before_button(&mut state, PRIMARY_POINTER_BUTTON, true, None);
        HELD_MODIFIERS.with(|m| m.set(prior));
        state.pointer.x += 32.;
        assert!(shown_text::motion(&state));
        let original = (state.background_id, state.scene_id);
        state.windows[0].rectangle.x -= 150;
        state.windows[0].title = "Changed".into();
        refresh_scene(&mut state);
        assert_eq!((state.background_id, state.scene_id), original);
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
        let before = state.clone();
        refresh_scene(&mut state);
        validate_migration(&before, &state).unwrap();
        assert!(shown_text::holding() && absent());
        assert_ne!(original.0, state.background_id);
        assert!(state.background_rasters.is_empty());
        apply(&state, &mut trees, &ids, false);
    }
}

#[test]
fn native_tiles_migrate_at_fractional_scale_and_the_still_instrument_requests_no_clock() {
    use seeddesk_core::clock::{measurement_cpu, CpuClock};
    let _reset = guard();
    let mut state = desk_state();
    state.windows[0].rectangle = area(1450, 100, 350, 490);
    state.windows[1].rectangle = area(860, 620, 480, 300);
    state.outputs = vec![area(0, 0, 1536, 864)];
    rehome_displays(&mut state);
    state.displays[0].scale_percent = 125;
    state.displays[0].mode.width = 1920;
    state.displays[0].mode.height = 1080;
    state.displays[0].modes = vec![state.displays[0].mode];
    grant(&mut state);
    let mut state = migrate_state(state);
    let before = state.clone();
    refresh_scene(&mut state);
    validate_migration(&before, &state).unwrap();
    let images = &state.background_rasters;
    let (bottom, native) = images.split_last().unwrap();
    assert!(bottom.image.width <= 256 && bottom.image.height <= 256);
    assert!(bottom
        .image
        .pixels
        .as_chunks::<4>()
        .0
        .iter()
        .all(|p| p[3] == 255));
    assert!(!native.is_empty() && native.len() <= 192);
    assert!(images
        .iter()
        .all(|r| !r.pointer_opaque && r.rectangle.fits(state.outputs[0])));
    assert!(native
        .iter()
        .all(|r| r.image.width <= 128 && r.image.height <= 128));
    let bytes = images.iter().map(|r| r.image.pixels.len()).sum::<usize>();
    let cpu = || measurement_cpu(CpuClock::Thread).unwrap_or_default();
    state.background_rasters.clear();
    PROJECTIONS.with(|held| held.borrow_mut().clear());
    ACTIVE.with(|slot| slot.borrow_mut().clear());
    let start = cpu();
    append(&mut state, false);
    let cold = cpu().saturating_sub(start);
    // Drive the real worker through its completion channel. The test
    // session has no broker doorbell, so it normally prepares inline.
    let start = cpu();
    let loading = begin(OutputGrid::of(&state, 0), spec()).unwrap();
    let launch = cpu().saturating_sub(start);
    let answer = loading.result.recv().unwrap();
    let saved = state.background_rasters[0].image.clone();
    let saved_wash = state.background_rasters.last().unwrap().image.clone();
    state.background_rasters.clear();
    PROJECTIONS.with(|held| held.borrow_mut().clear());
    ACTIVE.with(|slot| slot.borrow_mut().clear());
    let withhold = || {
        let (send, result) = mpsc::sync_channel(1);
        LOADING.with(|held| {
            *held.borrow_mut() = Some(Preparation {
                valid: true,
                needed: true,
                result,
            })
        });
        send
    };
    // A disconnected worker must leave the fallback ready, not start
    // another attempt on the same frame.
    drop(withhold());
    append(&mut state, false);
    assert!(!backgrounds_preparing(false));
    assert!(state.background_rasters.is_empty());
    assert!(active().is_empty());

    let send = withhold();
    append(&mut state, false);
    assert!(backgrounds_preparing(false));
    assert!(!backgrounds_preparing(true));
    assert!(state.background_rasters.is_empty());
    assert!(active().is_empty());
    append(&mut state, true);
    assert!(!backgrounds_preparing(false));
    // Reinstatement needs a fresh plate even while the obsolete one
    // still occupies the worker. Delivery alone is not adoption.
    append(&mut state, false);
    assert!(backgrounds_preparing(false));
    assert!(send.send(answer).is_ok());
    assert!(backgrounds_preparing(false));
    assert!(completed(true).unwrap().is_none());
    assert!(LOADING.with(|held| held.borrow().is_none()));
    append(&mut state, false);
    assert!(!backgrounds_preparing(false));
    assert_eq!(saved, state.background_rasters[0].image);
    assert_eq!(saved_wash, state.background_rasters.last().unwrap().image);
    let saved = state.background_rasters[0].image.clone();
    let saved_wash = state.background_rasters.last().unwrap().image.clone();
    let _ = advance_motion(&mut state, 2_000_000);
    state.background_rasters.clear();
    begin_motion_frame(&mut state);
    let start = cpu();
    append(&mut state, false);
    let idle = cpu().saturating_sub(start);
    end_motion_frame(&mut state);
    assert_eq!(motion_wake(), None);
    assert!(Arc::ptr_eq(&saved, &state.background_rasters[0].image));

    // Moving windows updates NodeKind::Optics walls via compact binary deltas
    // while keeping the static instrument + wash rasters 100% unchanged.
    state.windows[0].rectangle = area(1160, 70, 300, 402);
    state.windows[1].rectangle = area(584, 520, 376, 240);
    retained_scene::reset_session();
    refresh_scene(&mut state);
    let static_background_id = state.background_id;
    let static_rasters: Vec<_> = state
        .background_rasters
        .iter()
        .map(|r| Arc::clone(&r.image))
        .collect();
    let ids = state
        .background_rasters
        .iter()
        .map(|r| retained_scene::fnv1a_64(r.image.id.as_bytes()).max(1))
        .collect::<Vec<_>>();
    let mut trees = [None, None];
    let _ = apply(&state, &mut trees, &ids, true);

    let mut peak_delta_bytes = 0usize;
    let mut elapsed = std::time::Duration::ZERO;
    let mut peak = elapsed;
    for i in 1..=8 {
        state.windows[0].rectangle.x = 1160 - i * 8;
        let start = cpu();
        refresh_scene(&mut state);
        let took = cpu().saturating_sub(start);
        peak = peak.max(took);
        elapsed += took;

        assert_eq!(
            state.background_id, static_background_id,
            "moving windows must not dirty static background_id"
        );
        assert_eq!(state.background_rasters.len(), static_rasters.len());
        for (a, b) in static_rasters.iter().zip(&state.background_rasters) {
            assert!(Arc::ptr_eq(a, &b.image));
        }
        assert!(Arc::ptr_eq(
            &saved_wash,
            &state.background_rasters.last().unwrap().image
        ));
        let payload = state.appearance.gpu_scene.retained_scene.as_ref().unwrap();
        assert!(!payload.is_full_reset);
        peak_delta_bytes = peak_delta_bytes.max(payload.delta_bytes.len());
        let optics_nodes = apply(&state, &mut trees, &ids, true);
        assert_eq!(optics_nodes.len(), 1);
        assert!(optics_nodes[0]
            .1
            .iter()
            .any(|wall| (wall.x - (1160 - i * 8) as f32).abs() < 0.5));
    }
    let moving = elapsed / 8;
    eprintln!(
        "Spectrum 1920x1080 at 125%, static plate bytes {bytes}, cold inline {cold:?}, worker launch {launch:?}, still {idle:?}, peak refresh {peak:?}, mean of eight moves {moving:?}, peak scene delta bytes {peak_delta_bytes}"
    );
}
