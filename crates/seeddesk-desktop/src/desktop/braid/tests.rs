use super::*;
use crate::desktop::tests::{
    attach_portal_monitor_share, desk_state, rect, rehome_displays, validated_wake, AppearanceGuard,
};
use seeddesk_core::desktop_protocol::{validate_migration, DesktopDragId, DisplayPower};
use seeddesk_scene::{decode_batch, NodeKind, SceneBudget, SceneTree};
use seeddesk_ui::appearance as visual;
use theme_access::{grant_for_test, Operation::ReactToWindows};
use word::{Crossing, Sweep, Word};

fn point(x: i32, y: i32) -> Rect {
    rect(x - 15, y - 10, 30, 20)
}

#[test]
fn unequal_heights_at_contact_and_clearance_keep_the_same_sign_at_any_cadence() {
    let fixed = [point(100, 100)];
    for samples in [vec![108], vec![100, 104, 108], vec![101, 105, 107, 108]] {
        let mut pull = Sweep::new(point(90, 70), 0);
        let mut word = Word::default();
        // y=90 at the crossing and 106 at the commitment.
        for x in samples {
            pull.advance(point(x, 2 * x - 110), &fixed, &mut word)
                .unwrap();
            assert_eq!(word.steps.len(), usize::from(x >= 108));
        }
        assert!(word.steps[0].first_over);
        pull.advance(point(80, 40), &fixed, &mut word).unwrap();
        assert_eq!(word, Word::default());
    }
    let mut pull = Sweep::new(point(90, 50), 0);
    let mut word = Word::default();
    for x in [103, 105, 97, 103, 98, 93] {
        pull.advance(point(x, 50), &fixed, &mut word).unwrap();
        assert!(word.steps.is_empty());
    }
    pull.advance(point(95, 140), &fixed, &mut word).unwrap();
    pull.advance(point(111, 140), &fixed, &mut word).unwrap();
    assert!(!word.steps[0].first_over);
    assert!(pull.advance(point(89, 60), &fixed, &mut word).is_none());

    // Four pixels of clearance is ambiguous. Half a pixel more is enough.
    for (height, accepted) in [(20, false), (21, true)] {
        let mut from = point(92, 104);
        from.height = height;
        let mut to = from;
        to.x += 16;
        let mut word = Word::default();
        let result = Sweep::new(from, 0).advance(to, &fixed, &mut word);
        assert_eq!(result.is_some(), accepted);
        assert_eq!(word.steps.len(), usize::from(accepted));
    }
}

#[test]
fn sweeping_several_neighbours_orders_noncommuting_generators() {
    let fixed = [point(100, 120), point(200, 155), point(300, 180)];
    let path = |stride: usize| {
        let mut word = Word::default();
        let mut pull = Sweep::new(point(0, 0), 0);
        for x in (0..=400).step_by(stride) {
            pull.advance(point(x, x), &fixed, &mut word).unwrap();
        }
        assert_eq!(word.end, [1, 2, 3, 0]);
        assert_eq!(
            word.steps,
            [
                Crossing {
                    lane: 0,
                    first_over: true
                },
                Crossing {
                    lane: 1,
                    first_over: false
                },
                Crossing {
                    lane: 2,
                    first_over: false
                }
            ]
        );
        let forward = word.clone();
        pull.advance(point(0, 0), &fixed, &mut word).unwrap();
        assert_eq!(word, Word::default());
        forward
    };
    assert_eq!(path(400), path(1));
    let mut other = Word::default();
    Sweep::new(point(0, 20), 0)
        .advance(point(220, 20), &fixed, &mut other)
        .unwrap();
    let mut reversed = Word::default();
    Sweep::new(point(150, 20), 1)
        .advance(point(240, 20), &fixed, &mut reversed)
        .unwrap();
    Sweep::new(point(0, 20), 0)
        .advance(point(140, 20), &fixed, &mut reversed)
        .unwrap();
    assert_ne!(other.end, reversed.end);
}

#[test]
fn winding_the_ninth_stitch_keeps_the_dyes_and_the_last_inverse() {
    let fixed = [point(200, 150)];
    let mut word = Word::default();
    let mut pull = Sweep::new(point(100, 100), 0);
    for i in 0..9 {
        let (x, y) = if i % 2 == 0 { (300, 100) } else { (100, 200) };
        pull.advance(
            point(200 + if i % 2 == 0 { -100 } else { 100 }, y),
            &fixed,
            &mut word,
        )
        .unwrap();
        pull.advance(point(x, y), &fixed, &mut word).unwrap();
        assert_eq!(word.steps.len(), (i + 1).min(8));
        assert!(word.steps.iter().all(|s| s.first_over));
    }
    assert_eq!(word.start, [1, 0, 2, 3]);
    assert_eq!(word.end, [1, 0, 2, 3]);
    pull.advance(point(100, 100), &fixed, &mut word).unwrap();
    assert_eq!(word.steps.len(), 7);
    assert_eq!(word.end, [0, 1, 2, 3]);
}

fn guard() -> AppearanceGuard {
    guard_for(false)
}

fn guard_for(repository: bool) -> AppearanceGuard {
    discard();
    shown_text::reset();
    retained_scene::reset_session();
    let base = if repository {
        AppearanceGuard::repository_theme("bobbin", |_| {})
    } else {
        AppearanceGuard::theme("bobbin", |_| {})
    };
    base.with_cleanup(|| {
        discard();
        shown_text::reset();
        retained_scene::reset_session();
        reset_portal_indicators();
        invalidate_scene_refresh_cache();
    })
}

fn desk() -> DesktopState {
    let mut state = desk_state();
    state.windows.truncate(2);
    for (i, w) in state.windows.iter_mut().enumerate() {
        w.decoration = WindowDecoration::Server;
        w.rectangle = rect(200 + 550 * i as i32, 120 + 150 * i as i32, 360, 210);
    }
    state.windows[0].title = "Satin".into();
    migrate_state(state)
}

fn start(state: &mut DesktopState, number: u64) {
    let id = state.windows[0].id;
    update_generation_state(state, |g| {
        g.drag = Some(WindowDrag {
            window: id,
            drag_id: Some(DesktopDragId(number)),
            button: PRIMARY_POINTER_BUTTON,
            offset_x: 0.,
            offset_y: 0.,
        })
    });
}

fn weave() -> Word {
    DESK.with(|held| held.borrow().as_ref().unwrap().looms[0].weave.clone())
}

#[test]
fn same_layout_can_carry_a_twist_and_a_stationary_desk_sleeps() {
    let _guard = guard();
    let mut state = desk();
    refresh_scene(&mut state);
    assert!(state.background_rasters.is_empty());
    grant_for_test(&mut state, &[ReactToWindows]);
    start(&mut state, 1);
    refresh_scene(&mut state);
    let straight = state.background_id;
    let original = state.windows.clone();
    for (x, y, n) in [
        (1200, 120, 1),
        (200, 120, 0),
        (1200, 120, 1),
        (1200, 440, 1),
        (200, 440, 2),
        (200, 120, 2),
    ] {
        state.windows[0].rectangle.x = x;
        state.windows[0].rectangle.y = y;
        let before = state.clone();
        refresh_scene(&mut state);
        validate_migration(&before, &state).unwrap();
        assert_eq!(state.windows, before.windows);
        assert_eq!(weave().steps.len(), n);
        assert_eq!(straight == state.background_id, n == 0);
    }
    assert_eq!(state.windows, original);
    assert_eq!(weave().end, Word::default().end);
    update_generation_state(&mut state, |g| g.drag = None);
    refresh_scene(&mut state);
    let twist = state.background_id;
    assert_ne!(straight, twist);
    let idle = validated_wake(state.clone(), 1_000_000);
    assert_eq!(idle.background_id, twist);
    assert_eq!(idle.wake_after_micros, None);
    // The transport requests a full image periodically on long pulls.
    // Either or both payloads may go missing within the same session.
    for (visible, capture) in [(true, false), (false, true), (true, true)] {
        if visible {
            state.appearance.gpu_scene.retained_scene = None;
        }
        if capture {
            state.appearance.gpu_scene.capture_retained_scene = None;
        }
        refresh_scene(&mut state);
        assert_eq!(state.background_id, twist);
        assert_eq!(weave().steps.len(), 2);
    }
    // An altered permission set still allows geometry but cannot inherit
    // the existing word.
    grant_for_test(
        &mut state,
        &[ReactToWindows, theme_access::Operation::LinkControls],
    );
    refresh_scene(&mut state);
    assert_eq!(weave(), Word::default());
    assert!(!state.background_rasters.is_empty());
}

#[test]
fn full_payloads_preserve_a_pull_but_restore_and_rollback_forget_it() {
    let _guard = guard();
    for restore in [true, false] {
        discard();
        let mut state = desk();
        grant_for_test(&mut state, &[ReactToWindows]);
        start(&mut state, 1);
        refresh_scene(&mut state);
        let mut held = Some(HeldDesktop::of(state.clone()));
        let Completed::Request(proposal) = complete_request(
            &mut held,
            WireRequest::event(
                DesktopEvent::StateChanged,
                Default::default(),
                DesktopChanges::default(),
            ),
        )
        .unwrap() else {
            panic!("event")
        };
        for x in (201..=755).step_by(2) {
            state.windows[0].rectangle.x = x;
            state.background_rasters.clear();
            append(&mut state, false);
        }
        assert!(weave().steps.is_empty());
        // The height changes while contact is tentative. Both channels
        // request full frames, then the window clears the dead zone.
        state.windows[0].rectangle.y = 440;
        state.appearance.gpu_scene.retained_scene = None;
        refresh_scene(&mut state);
        state.appearance.gpu_scene.capture_retained_scene = None;
        state.windows[0].rectangle.x = 1200;
        refresh_scene(&mut state);
        assert_eq!(
            weave().steps,
            [Crossing {
                lane: 0,
                first_over: true
            }]
        );
        state.windows[0].rectangle.x = 745;
        state.appearance.gpu_scene.retained_scene = None;
        state.appearance.gpu_scene.capture_retained_scene = None;
        refresh_scene(&mut state);
        assert_eq!(weave().steps.len(), 1);
        if restore {
            let _restored = crate::desktop::tests::restore_state(state.clone());
        } else {
            wire_response(
                &mut held,
                DesktopResponse::Updated {
                    state: state.clone(),
                    action: DesktopAction::None,
                    samples: Vec::new(),
                },
                proposal.answering,
                Vec::new(),
            )
            .unwrap();
            assert!(matches!(
                complete_request(&mut held, WireRequest::DiscardAnswer).unwrap(),
                Completed::Discarded
            ));
        }
        assert!(DESK.with(|held| held.borrow().is_none()));
        state.windows[0].rectangle.x = 200;
        refresh_scene(&mut state);
        assert_eq!(weave(), Word::default());
    }
}

fn check_both_planes(
    state: &DesktopState,
    trees: &mut [Option<SceneTree>; 2],
    ids: &[u64],
    visible: bool,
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
        for id in ids {
            assert_eq!(tree.nodes().values().any(|node|
                matches!(&node.kind,NodeKind::Image{resource_id,..} if resource_id.0==*id)
            ),visible);
        }
    }
}

fn hold_title(state: &mut DesktopState) {
    let title = shown_text::shown()
        .lines()
        .iter()
        .find(|line| &*line.text == "Satin")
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
}

#[test]
fn replacing_a_held_loom_keeps_the_new_effect_revocable_before_release() {
    let _guard = guard();
    let mut state = desk();
    grant_for_test(&mut state, &[ReactToWindows]);
    retained_scene::reset_session();
    refresh_scene(&mut state);
    let images = |state: &DesktopState| {
        state
            .background_rasters
            .iter()
            .map(|r| retained_scene::fnv1a_64(r.image.id.as_bytes()).max(1))
            .collect::<Vec<_>>()
    };
    let mut trees = [None, None];
    let braid = images(&state);
    assert!(!braid.is_empty());
    check_both_planes(&state, &mut trees, &braid, true);
    hold_title(&mut state);
    state.windows[0].title = "Changed".into();
    let _next = AppearanceGuard::theme("spectrum", |_| {});
    grant_for_test(&mut state, &[ReactToWindows]);
    refresh_scene(&mut state);
    assert!(shown_text::holding());
    assert!(DESK.with(|held| held.borrow().is_none()));
    let mut optics = images(&state);
    assert!(!optics.is_empty());
    check_both_planes(&state, &mut trees, &optics, true);
    grant_for_test(&mut state, &[]);
    refresh_scene(&mut state);
    assert!(shown_text::holding());
    assert!(state.background_rasters.is_empty());
    optics.extend(braid);
    check_both_planes(&state, &mut trees, &optics, false);
}

#[test]
fn each_loss_of_authority_retires_every_layer_on_both_planes() {
    let image_id = |r: &RasterSceneElement| retained_scene::fnv1a_64(r.image.id.as_bytes()).max(1);
    for mode in 0..18 {
        let _guard = guard_for(matches!(mode, 3 | 4 | 6));
        let mut state = desk();
        grant_for_test(&mut state, &[ReactToWindows]);
        start(&mut state, 1);
        refresh_scene(&mut state);
        let plain = state
            .background_rasters
            .iter()
            .map(image_id)
            .collect::<Vec<_>>();
        state.windows[0].rectangle.x = 1200;
        retained_scene::reset_session();
        refresh_scene(&mut state);
        assert_eq!(weave().steps.len(), 1);
        let ids = state
            .background_rasters
            .iter()
            .map(image_id)
            .collect::<Vec<_>>();
        assert!(ids.len() > 10);
        let mut trees = [None, None];
        check_both_planes(&state, &mut trees, &ids, true);
        if mode == 0 || mode == 1 {
            update_generation_state(&mut state, |g| g.drag = None);
            hold_title(&mut state);
            assert!(shown_text::holding());
            state.windows[0].title = "Changed".into();
        }
        match mode {
            0 => (),
            1 | 2 => grant_for_test(&mut state, &[]),
            3 => state.target_geometry.caret_sensitive = true,
            4 => state.target_geometry.host_card_shown = true,
            5 => update_generation_state(&mut state, |g| g.lock = Some(Lock::default())),
            6 => {
                attach_portal_monitor_share(
                    &mut state,
                    "/org/freedesktop/portal/desktop/session/1_2/share",
                    91,
                    1,
                );
                assert!(theme_access::allows(&state, ReactToWindows))
            }
            7 => Arc::make_mut(state.theme_access.as_mut().unwrap()).identity[0] ^= 1,
            8 => {
                Arc::make_mut(state.theme_access.as_mut().unwrap()).preview_owner =
                    Some("a".repeat(32))
            }
            14 => state.power.lock_required = true,
            15 => state.power.preparing = true,
            16 => state.power.display_power = DisplayPower::Blank,
            17 => state.power.display_power = DisplayPower::Off,
            _ => {
                let mut snapshot = visual::current();
                match mode {
                    9 => snapshot.preferences.high_contrast = true,
                    10 => snapshot.preferences.reduced_motion = true,
                    11 => snapshot.preferences.screen_effects = false,
                    12 => {
                        snapshot.preferences.background =
                            visual::Background::Solid { rgb: [1, 2, 3] }
                    }
                    _ => snapshot = visual::Snapshot::default(),
                }
                visual::adopt(snapshot);
            }
        }
        refresh_scene(&mut state);
        assert!(DESK.with(|held| held.borrow().is_none()), "mode {mode}");
        assert!(state.background_rasters.is_empty(), "mode {mode}");
        check_both_planes(&state, &mut trees, &ids, false);
        if mode >= 14 {
            // Returning mid-drag must not revive the previous crossing.
            state.power.lock_required = false;
            state.power.preparing = false;
            state.power.display_power = DisplayPower::On;
            refresh_scene(&mut state);
            assert_eq!(weave(), Word::default(), "mode {mode}");
            // The spools have moved, but the eight ribbon tiles must be
            // straight again. The crossed tile must be gone on both planes.
            let resumed = state
                .background_rasters
                .iter()
                .map(image_id)
                .collect::<Vec<_>>();
            assert_eq!(resumed[..word::LENGTH], plain[..word::LENGTH]);
            let crossed = ids[..word::LENGTH]
                .iter()
                .copied()
                .find(|id| !plain.contains(id))
                .unwrap();
            check_both_planes(&state, &mut trees, &[crossed], false);
        }
    }
}

#[test]
fn discontinuity_and_invalid_geometry_cannot_weave() {
    let _guard = guard();
    for mode in 0..6 {
        discard();
        let mut state = desk();
        grant_for_test(&mut state, &[ReactToWindows]);
        start(&mut state, 1);
        refresh_scene(&mut state);
        state.windows[0].rectangle.x = 1200;
        match mode {
            0 => start(&mut state, 2),
            1 => state.windows[1].rectangle.x += 2,
            2 => state.windows.truncate(1),
            3 => state.windows[1].rectangle.height = 0,
            4 => state.windows[0].rectangle.width += 1,
            _ => {
                let mut third = state.windows[1].clone();
                third.id = 8;
                state.windows.push(third)
            }
        }
        state.background_rasters.clear();
        append(&mut state, false);
        assert!(state.background_rasters.is_empty(), "mode {mode}");
        assert!(DESK.with(|held| held.borrow().is_none()));
    }
}
#[test]
fn two_fractional_outputs_clip_edge_tags_reuse_silk_and_fit_both_planes() {
    use seeddesk_core::clock::{measurement_cpu, CpuClock};
    let cpu = || measurement_cpu(CpuClock::Thread).unwrap_or_default();
    let _guard = guard();
    let mut state = desk();
    state.outputs = vec![rect(0, 0, 1920, 1080), rect(-1280, 0, 1280, 720)];
    rehome_displays(&mut state);
    let template = state.windows[0].clone();
    state.windows.clear();
    for (index, scale) in [125, 175].into_iter().enumerate() {
        state.displays[index].scale_percent = scale;
        let grid = OutputGrid::of(&state, index);
        let display = &mut state.displays[index];
        display.mode.width = grid.device_offset(grid.output.width);
        display.mode.height = grid.device_offset(grid.output.height);
        display.modes = vec![display.mode];
        for (k, x) in [3, 400, 800, (grid.output.width - 3).min(1500)]
            .into_iter()
            .enumerate()
        {
            let mut window = template.clone();
            window.id = 1 + (index * 4 + k) as u64;
            window.rectangle = rect(grid.output.x + x - 112, 60 + 60 * k as i32, 224, 160);
            state.windows.push(window);
        }
    }
    let mut state = migrate_state(state);
    grant_for_test(&mut state, &[ReactToWindows]);
    start(&mut state, 1);
    let mut max_bytes = 0;
    let mut previous = None;
    let mut costs = [std::time::Duration::ZERO; 9];
    for i in 0..45 {
        let drag = &mut state.windows[0].rectangle;
        match i {
            1 => drag.x += 120,
            2..=33 => drag.x += 5,
            34 | 40 => drag.x = 900,
            35 | 38 => drag.x = -109,
            36 => drag.x = 1600,
            37 => drag.y = 420,
            39 => drag.y = 60,
            // Pass the last neighbour below this time. The ninth tile
            // must be newly shaded even though the reel was already full.
            41 => {
                drag.x = 1600;
                drag.y = 420;
            }
            _ => {}
        }
        let before = state.clone();
        state.background_rasters.clear();
        let start = cpu();
        append(&mut state, false);
        state.background_id = composition_identity(&state.background, &state.background_rasters);
        costs[match i {
            0 => 0,
            1..=33 => 1,
            34 => 2,
            35 => 3,
            36 => 4,
            37 | 39 => 1,
            38 => 5,
            40 => 6,
            41 => 7,
            _ => 8,
        }] += cpu().saturating_sub(start);
        validate_migration(&before, &state).unwrap();
        if i == 34 {
            assert_eq!(weave().steps.len(), 2)
        }
        if i == 35 {
            assert_eq!(weave(), Word::default())
        }
        if i == 36 {
            assert_eq!(weave().steps.len(), 3)
        }
        if i == 38 {
            assert_eq!(weave().steps.len(), 6)
        }
        if i == 40 {
            assert_eq!(weave().steps.len(), 8)
        }
        if i == 41 {
            let word = weave();
            assert_eq!(word.steps.len(), 8);
            assert_eq!(word.start, [1, 0, 2, 3]);
            assert_eq!(word.end, [1, 2, 3, 0]);
            assert!(!word.steps[7].first_over);
            assert!(!word.steps[..7].contains(&word.steps[7]));
        }
        let layers = &state.background_rasters;
        assert!((28..=36).contains(&layers.len()));
        for layer in layers {
            assert!(!layer.pointer_opaque);
            assert!(state.outputs.iter().any(|&o| layer.rectangle.fits(o)));
            let image = &layer.image;
            assert_eq!(
                image.pixels.len(),
                (4 * image.width * image.height) as usize
            );
            assert!(image
                .pixels
                .as_chunks::<4>()
                .0
                .iter()
                .all(|px| px[..3].iter().all(|c| *c <= px[3])));
        }
        if let Some(old) = previous.filter(|_| !matches!(i, 40 | 41)) {
            assert!(Arc::ptr_eq(&old, &layers[0].image));
        }
        previous = Some(Arc::clone(&layers[0].image));
        max_bytes = max_bytes.max(
            layers
                .iter()
                .map(|layer| layer.image.pixels.len())
                .sum::<usize>(),
        );
    }
    eprintln!("Bobbin 2 x 4 strands: cold {:?}, drag mean {:?}, double crossing {:?}, unwind {:?}, triple crossing {:?}, triple return {:?}, fill eight {:?}, ninth {:?}, stationary mean {:?}, {} bytes peak, {} layers",costs[0],costs[1]/35,costs[2],costs[3],costs[4],costs[5],costs[6],costs[7],costs[8]/3,max_bytes,state.background_rasters.len());
    assert!(max_bytes <= MAX_BYTES);
    let item = state.background_rasters[0].clone();
    state.background_rasters = vec![item; MAX_RASTER_SCENE_ELEMENTS];
    append(&mut state, false);
    assert_eq!(state.background_rasters.len(), MAX_RASTER_SCENE_ELEMENTS);
    assert!(DESK.with(|held| held.borrow().is_none()));
}

#[test]
fn exposed_dye_and_seams_follow_the_word_in_silk_and_linen() {
    let mut spec = theme::named("bobbin").unwrap().braid.unwrap();
    let grid = OutputGrid {
        output: rect(0, 0, 1280, 720),
        scale_percent: 100,
    };
    for linen in [false, true] {
        if linen {
            spec.material = theme::braid::Material::Linen;
            spec.width = 14;
            spec.pitch = 72;
            spec.dyes.reverse();
        }
        let mut tiles = paint::Tiles::new(grid, spec);
        let mut word = Word::default();
        let mut pull = Sweep::new(point(200, 100), 0);
        pull.advance(point(700, 100), &[point(500, 200)], &mut word)
            .unwrap();
        pull.advance(point(700, 300), &[point(500, 200)], &mut word)
            .unwrap();
        pull.advance(point(200, 300), &[point(500, 200)], &mut word)
            .unwrap();
        let mut layers = Vec::new();
        tiles.draw(&word, &[point(200, 300), point(500, 200)], &mut layers);
        for (n, layer) in layers[3..5].iter().enumerate() {
            let image = &layer.image;
            assert_eq!(image.width, spec.pitch as u32);
            let row = (image.height / 2 * image.width) as usize;
            let pixels = image.pixels.as_chunks::<4>().0;
            let middle = pixels[row + image.width as usize / 2];
            let distance = |k: usize| {
                spec.dyes[k]
                    .to_rgba()
                    .iter()
                    .zip(middle)
                    .map(|(a, b)| u32::from(a.abs_diff(b)))
                    .sum::<u32>()
            };
            assert!(distance(n) < distance(1 - n), "{middle:?}");
        }
        for pair in layers[..8].windows(2) {
            let a = pair[0].rectangle;
            assert_eq!(a.x + a.width, pair[1].rectangle.x);
            for dye in [0, 1] {
                let row = 19 + (spec.width as usize + 10) * (1 + 2 * dye) / 2;
                let seam = row * spec.pitch as usize;
                let a = pair[0].image.pixels.as_chunks::<4>().0[seam + spec.pitch as usize - 1];
                let b = pair[1].image.pixels.as_chunks::<4>().0[seam];
                assert!(a.iter().zip(b).all(|(x, y)| x.abs_diff(y) < 60));
            }
        }
    }
}
