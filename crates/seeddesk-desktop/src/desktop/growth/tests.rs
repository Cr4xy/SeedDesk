use super::*;
use crate::desktop::tests::{attach_portal_monitor_share, desk_state, AppearanceGuard};
use seeddesk_core::desktop_protocol::validate_migration;
use seeddesk_scene::{decode_batch, NodeKind, SceneBudget, SceneTree};
use theme_access::Operation::ReactToWindows;

fn spec() -> Growth {
    theme::named("orangery").unwrap().growth.unwrap()
}

fn gap(left: f32, right: f32) -> Sky {
    let mut sky = Sky::clear();
    sky.cover(V(0., 20.), V(left, 390.));
    sky.cover(V(right, 20.), V(1280., 390.));
    sky
}

#[test]
fn a_shaded_bud_wakes_without_backdating_the_new_daylight() {
    let spec = spec();
    let mut tree = Tree::new(&spec, 0);
    let initial = tree.nodes.clone();
    let closed = gap(640., 640.);
    let left = gap(390., 560.);
    let right = gap(730., 900.);
    assert!(!tree.advance(0, &closed, &spec));
    assert!(!tree.advance(80_000_000, &closed, &spec));
    assert!(tree.advance(800_000_000, &left, &spec));
    assert_eq!(tree.nodes, initial);
    assert!(tree.advance(800_000_001, &left, &spec));
    assert!(tree.nodes[initial.len()..].iter().all(|n| n.age == 1));
    assert!(!tree.advance(900_000_000, &left, &spec));
    assert!(tree.nodes.iter().any(|n| n.depth >= 5));
    assert!(tree.nodes[initial.len()..].iter().all(|n| n.end.0 < 640.));
    let established = tree.nodes.clone();
    assert!(tree.advance(1_900_000_000, &right, &spec));
    assert_eq!(tree.nodes, established);
    assert!(!tree.advance(2_000_000_000, &right, &spec));
    assert_eq!(tree.nodes[..established.len()], established);
    let fresh = &tree.nodes[established.len()..];
    eprintln!(
        "mature nodes by phase, {} trained, {} left, {} right",
        initial.len(),
        established.len() - initial.len(),
        fresh.len()
    );
    assert!(fresh.iter().any(|n| n.depth >= 5 && n.end.0 > 730.));
    assert!(fresh
        .iter()
        .any(|n| n.depth == 1 && initial[n.parent.unwrap()].end.0 > 640.));
    for (i, node) in tree.nodes.iter().enumerate().skip(1) {
        assert!(node.parent.unwrap() < i);
        assert_eq!(node.age, model::period(&spec) + model::RIPEN);
    }
}

#[test]
fn sparse_and_steady_growth_agree_for_distinct_branching_habits() {
    let broad = spec();
    let slender = Growth {
        fork_every: 5,
        spread: 15,
        depth: 5,
        leaders: 1,
        internode: 44,
        step_ms: 760,
        ..broad
    };
    let mut forks = Vec::new();
    for spec in [
        broad,
        slender,
        Growth {
            leaders: 3,
            depth: 10,
            spread: 65,
            internode: 72,
            ..broad
        },
    ] {
        let mut regular = Tree::new(&spec, 0);
        let mut sparse = Tree::new(&spec, 0);
        let sky = Sky::clear();
        assert!(regular.advance(0, &sky, &spec));
        assert!(sparse.advance(0, &sky, &spec));
        let mut now = 0;
        for target in [
            900_000,
            2_311_000,
            5_357_000,
            11_100_001,
            30_000_000,
            100_000_000,
        ] {
            while now < target {
                now = (now + 13_333).min(target);
                if !regular.advance(now, &sky, &spec) {
                    break;
                }
                assert!(regular.nodes.len() <= model::MAX_NODES);
                assert!(regular.tips() <= model::MAX_TIPS);
                assert!(
                    regular
                        .nodes
                        .iter()
                        .filter(|n| n.age < model::period(&spec))
                        .count()
                        <= usize::from(spec.leaders)
                );
            }
            now = target;
            assert_eq!(
                regular.advance(now, &sky, &spec),
                sparse.advance(now, &sky, &spec)
            );
            assert_eq!(regular, sparse);
        }
        assert!(!regular.advance(u64::MAX, &sky, &spec));
        // A changing roof can leave a joint half grown. Compare both
        // schedules after each interruption and on the final open ground.
        let mut steady = Tree::new(&spec, 0);
        let mut jumped = Tree::new(&spec, 0);
        let mut now = 0;
        for (sky, duration) in [
            (gap(390., 560.), 10_912_000),
            (gap(640., 640.), 30_000_000),
            (gap(730., 900.), 4_970_000),
            (gap(490., 660.), 3_120_000),
            (gap(390., 560.), 6_240_000),
            (Sky::clear(), 80_000_000),
        ] {
            steady.advance(now, &sky, &spec);
            jumped.advance(now, &sky, &spec);
            let target = now + duration;
            while now < target {
                now = (now + 16_667).min(target);
                if !steady.advance(now, &sky, &spec) {
                    break;
                }
            }
            now = target;
            assert_eq!(
                steady.advance(now, &sky, &spec),
                jumped.advance(now, &sky, &spec)
            );
            assert_eq!(steady, jumped, "after {target} µs");
        }
        forks.push(
            regular
                .nodes
                .iter()
                .enumerate()
                .filter(|(i, n)| {
                    n.depth > 0
                        && regular
                            .nodes
                            .iter()
                            .filter(|c| c.parent == Some(*i))
                            .count()
                            > 1
                })
                .count(),
        );
    }
    assert!(forks[0] > forks[1], "{forks:?}");
}

fn guard() -> AppearanceGuard {
    guard_for(false)
}

fn guard_for(repository: bool) -> AppearanceGuard {
    shown_text::reset();
    retained_scene::reset_session();
    let base = if repository {
        AppearanceGuard::repository_theme("orangery", |_| {})
    } else {
        AppearanceGuard::theme("orangery", |_| {})
    };
    base.with_cleanup(|| {
        discard();
        shown_text::reset();
        reset_portal_indicators();
        retained_scene::reset_session();
        invalidate_scene_refresh_cache();
    })
}

fn desktop() -> DesktopState {
    let mut state = desk_state();
    state.windows.retain(|w| w.id == 1);
    state.windows[0].decoration = WindowDecoration::Server;
    state.windows[0].title = "Citrus".into();
    state.focused_window = Some(1);
    state.windows[0].rectangle = Rect {
        x: 50,
        y: 120,
        width: 390,
        height: 310,
    };
    let mut state = migrate_state(state);
    assert!(state.background_rasters.is_empty());
    theme_access::grant_for_test(&mut state, &[ReactToWindows]);
    retained_scene::reset_session();
    refresh_scene(&mut state);
    assert!(!state.background_rasters.is_empty());
    state
}

fn ids(state: &DesktopState) -> Vec<u64> {
    state
        .background_rasters
        .iter()
        .map(|r| retained_scene::fnv1a_64(r.image.id.as_bytes()).max(1))
        .collect()
}

fn check_both(
    state: &DesktopState,
    trees: &mut [Option<SceneTree>; 2],
    ids: &[u64],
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
    }
    images_in_both(trees, ids, present);
}

fn images_in_both(trees: &[Option<SceneTree>; 2], ids: &[u64], present: bool) {
    for tree in trees {
        let nodes = tree.as_ref().unwrap().nodes();
        for id in ids {
            let found = nodes.values().any(|node| {
                matches!(&node.kind, NodeKind::Image { resource_id, .. } if resource_id.0 == *id)
            });
            assert_eq!(found, present);
        }
    }
}

fn hold_title(state: &mut DesktopState) {
    let title = shown_text::shown()
        .lines()
        .iter()
        .find(|line| &*line.text == "Citrus")
        .unwrap()
        .bounds();
    state.pointer = Point {
        x: f64::from(title.x + 2),
        y: f64::from(title.y + title.height / 2),
    };
    let mut modifiers = held_modifiers();
    modifiers.alt = true;
    let previous = HELD_MODIFIERS.with(|held| held.replace(modifiers));
    shown_text::before_button(state, PRIMARY_POINTER_BUTTON, true, None);
    HELD_MODIFIERS.with(|held| held.set(previous));
    state.pointer.x += 22.;
    assert!(shown_text::motion(state));
    state.windows[0].title = "Changed".into();
}

#[test]
fn private_or_revoked_frames_remove_the_tree_from_display_and_capture_immediately() {
    for mode in 0..14 {
        let _guard = guard_for(matches!(mode, 1..=3));
        let mut state = desktop();
        let _ = advance_motion(&mut state, 700_000);
        retained_scene::reset_session();
        refresh_scene(&mut state);
        let art = ids(&state);
        assert!(art.len() > 9);
        let mut trees = [None, None];
        check_both(&state, &mut trees, &art, true);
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
            9 => update_generation_state(&mut state, |g| g.lock = Some(Lock::default())),
            10 => {
                Arc::make_mut(state.theme_access.as_mut().unwrap()).preview_owner =
                    Some("b".repeat(32))
            }
            11 => settings.preferences.background = visual::Background::Solid { rgb: [1, 2, 3] },
            12 => hold_title(&mut state),
            _ => state.power.preparing = true,
        }
        visual::adopt(settings);
        if mode == 4 {
            compose_desktop(&mut state, None);
        } else {
            refresh_scene(&mut state);
        }
        assert!(ORCHARD.with(|held| held.borrow().is_none()), "{mode}");
        assert!(state.background_rasters.is_empty(), "{mode}");
        check_both(&state, &mut trees, &art, false);
    }
}

#[test]
fn a_replacement_theme_keeps_its_own_authority_under_held_text() {
    let _guard = guard();
    let mut state = desktop();
    let mut trees = [None, None];
    let tree = ids(&state);
    check_both(&state, &mut trees, &tree, true);
    hold_title(&mut state);
    let mut settings = visual::current();
    settings.preferences.theme = theme::ThemeName::new("spectrum").unwrap();
    visual::adopt(settings);
    theme_access::grant_for_test(&mut state, &[ReactToWindows]);
    refresh_scene(&mut state);
    assert!(shown_text::holding());
    assert!(ORCHARD.with(|held| held.borrow().is_none()));
    check_both(&state, &mut trees, &tree, false);
    let replacement = ids(&state);
    assert!(!replacement.is_empty());
    images_in_both(&trees, &replacement, true);
    theme_access::grant_for_test(&mut state, &[]);
    refresh_scene(&mut state);
    assert!(shown_text::holding());
    assert!(state.background_rasters.is_empty());
    check_both(&state, &mut trees, &replacement, false);
}

#[test]
fn native_plates_migrate_reuse_sleep_and_reset_with_the_session() {
    let _guard = guard();
    let mut state = desktop();
    state.displays[0].scale_percent = 125;
    let grid = OutputGrid::of(&state, 0);
    let display = &mut state.displays[0];
    display.mode.width = grid.device_offset(grid.output.width);
    display.mode.height = grid.device_offset(grid.output.height);
    display.modes = vec![display.mode];
    let mut state = migrate_state(state);
    let mut initial = None;
    for elapsed in [0, 200_000, 1_500_000, 100_000_000] {
        let _ = advance_motion(&mut state, elapsed);
        let before = state.clone();
        refresh_scene(&mut state);
        validate_migration(&before, &state).unwrap();
        let layers = &state.background_rasters;
        assert!((9..=model::MAX_NODES + 2).contains(&layers.len()));
        for layer in layers {
            assert!(!layer.pointer_opaque);
            assert!(layer.rectangle.fits(state.outputs[0]));
            let pixels = layer.image.pixels.as_chunks::<4>().0;
            assert!(pixels.iter().any(|p| p[3] != 0));
            assert!(pixels.iter().all(|p| p[..3].iter().all(|v| *v <= p[3])));
        }
        let root = &layers[layers.len() - 3].image;
        assert!(Arc::ptr_eq(
            initial.get_or_insert_with(|| root.clone()),
            root
        ));
    }

    for _ in 0..4 {
        if !ORCHARD.with(|held| held.borrow().as_ref().unwrap().active) {
            break;
        }
        let wake = state.wake_after_micros.unwrap();
        let _ = advance_motion(&mut state, wake);
        let before = state.clone();
        refresh_scene(&mut state);
        validate_migration(&before, &state).unwrap();
    }
    assert!(!ORCHARD.with(|held| held.borrow().as_ref().unwrap().active));
    assert!(state.background_rasters.len() > 9);
    let mut idle = state.clone();
    idle.background_rasters.clear();
    idle.set_wake_after_micros(None);
    append(&mut idle);
    assert_eq!(idle.wake_after_micros, None);
    let mature = ids(&state);
    // A full payload after ordinary deltas must retain the same wood.
    retained_scene::reset_session();
    state.appearance.gpu_scene.retained_scene = None;
    state.appearance.gpu_scene.capture_retained_scene = None;
    compose_desktop(&mut state, None);
    assert_eq!(ids(&state), mature);

    assert!(!ORCHARD.with(|held| held.borrow().as_ref().unwrap().active));
    // A restore builds the young tree immediately under the existing grant.
    state = crate::desktop::tests::restore_state(state);
    assert_ne!(ids(&state), mature);
    assert_eq!(state.background_rasters.len(), 9);
    assert!(state.wake_after_micros.is_some());
    let mut overlay = state.windows[0].clone();
    overlay.client_modal = true;
    let layout = Layout::new(grid);
    let lit = layout.sky(&state).unwrap().signature();
    state.windows.extend(vec![overlay; 25]);
    assert_eq!(layout.sky(&state).unwrap().signature(), lit);
    state.windows = vec![state.windows[0].clone(); 25];
    advance(&state, false);
    assert!(ORCHARD.with(|held| held.borrow().is_none()));
}

#[test]
fn late_art_loses_its_authority_and_starts_from_current_light() {
    use crate::desktop::tests::{pipe_round, PipeExchange};

    // A rejected answer can leave a worker in flight. Even if the same
    // display and grant return, it cannot supply a later frame.
    let appearance = guard();
    let mut exchange = PipeExchange::restored(desk_state());
    let mut late = None;
    pipe_round(&mut exchange, DesktopChanges::default(), |state| {
        theme_access::grant_for_test(state, &[ReactToWindows]);
        advance_with(state, false, |grid, spec, send| {
            late = Some((grid, spec, send));
            true
        });
    });
    let (grid, recipe, delivery) = late.unwrap();
    assert!(preparing());
    assert!(matches!(
        complete_request(&mut exchange.held, WireRequest::DiscardAnswer).unwrap(),
        Completed::Discarded
    ));
    assert!(!preparing());
    assert!(!delivery.deliver(paint_art(grid, &recipe)));
    drop(appearance);

    for mode in 0..7 {
        let _guard = guard();
        let mut state = desktop();
        state.background_rasters.clear();
        discard();
        let mut job = None;
        advance_with(&state, false, |grid, spec, send| {
            job = Some((grid, spec, send));
            true
        });
        let (grid, spec, delivery) = job.unwrap();
        assert!(backgrounds_preparing(false));
        assert!(!backgrounds_preparing(true));
        assert!(ORCHARD.with(|held| held.borrow().is_none()));
        let prior = state.clone();
        let _ = advance_motion(&mut state, 100_000_000);
        state.windows[0].rectangle.x += 900;
        match mode {
            0 | 1 => (),
            2 => theme_access::grant_for_test(&mut state, &[]),
            3 => state.displays[0].name.push_str(" replaced"),
            4 => state.displays[0].scale_percent = 125,
            5 => {
                hold_title(&mut state);
                assert!(shown_text::holding());
            }
            _ => theme_access::grant_for_test(
                &mut state,
                &[ReactToWindows, theme_access::Operation::LinkControls],
            ),
        }
        advance_with(&state, mode == 1, |_, _, _| panic!("second worker"));
        append(&mut state);
        assert!(state.background_rasters.is_empty());
        assert_eq!(preparing(), matches!(mode, 0 | 3 | 4 | 6));
        assert_eq!(delivery.deliver(paint_art(grid, &spec)), mode == 0);
        if mode != 0 {
            state = prior;
            shown_text::reset();
        }
        let mut restarted = false;
        advance_with(&state, false, |_, _, _| {
            restarted = true;
            false
        });
        append(&mut state);
        assert_eq!(restarted, mode != 0);
        assert!(!preparing());
        assert_eq!(state.background_rasters.is_empty(), mode != 0);
        if mode == 0 {
            // No backlog or old light from the start of preparation.
            assert_eq!(state.background_rasters.len(), 9);
            let layout = Layout::new(grid);
            let sky = layout.sky(&state).unwrap();
            let fresh = paint::glass(layout, &spec, &paint::panes(layout, &spec), &sky);
            assert_eq!(
                state.background_rasters.last().unwrap().image.id,
                fresh.image.id
            );
        }
    }
}

#[test]
fn active_growth_repaints_only_young_joints_and_measures_uploads() {
    let _guard = guard();
    for scale in [100, 200] {
        measure(scale);
        discard();
        shown_text::reset();
    }
}

fn measure(scale: u32) {
    use seeddesk_core::clock::{measurement_cpu, CpuClock};
    let mut state = desktop();
    discard();
    state.displays[0].scale_percent = scale;
    state.background_rasters.clear();
    let grid = OutputGrid::of(&state, 0);
    let layout = Layout::new(grid);
    let spec = spec();
    let cpu = || measurement_cpu(CpuClock::Thread).unwrap_or_default();
    let start = cpu();
    let panes = paint::panes(layout, &spec);
    let glaze = cpu().saturating_sub(start);
    let start = cpu();
    let pot = paint::planter(layout, &spec);
    let planter = cpu().saturating_sub(start);
    let start = cpu();
    let wood = trained(layout, &spec);
    let training = cpu().saturating_sub(start);

    // Exercise the real worker, controlling only delivery so the measured
    // adoption is independent of thread scheduling.
    let (sender, receiver) = mpsc::sync_channel(1);
    let mut handoff = None;
    let start = cpu();
    advance_with(&state, false, |grid, spec, delivery| {
        handoff = Some(delivery);
        launch(
            grid,
            spec,
            Delivery {
                sender,
                _slot: Arc::new(()),
            },
        )
    });
    let launched = cpu().saturating_sub(start);
    let art = receiver.recv().unwrap();
    assert!(art.panes == panes);
    assert_eq!(art.planter.image.id, pot.image.id);
    assert_eq!(art.shoots.len(), wood.len());
    for ((_, actual), (_, expected)) in art.shoots.iter().zip(&wood) {
        assert_eq!(actual.image.id, expected.image.id);
        assert_eq!(actual.rectangle, expected.rectangle);
    }
    let root = art.shoots[0].1.image.clone();
    assert!(handoff.unwrap().deliver(art));
    assert!(preparing());
    let start = cpu();
    advance(&state, false);
    append(&mut state);
    let adopted = cpu().saturating_sub(start);
    assert!(!preparing());
    assert_eq!(state.background_rasters.len(), 9);
    assert!(state
        .background_rasters
        .iter()
        .any(|r| Arc::ptr_eq(&root, &r.image)));
    ORCHARD.with(|held| {
        let mut slot = held.borrow_mut();
        let orchard = slot.as_mut().unwrap();
        let sky = orchard.layout.sky(&state).unwrap();
        let now = motion_clock();
        let start = cpu();
        let mut peak = 0;
        for i in 1..=330 {
            let previous: Vec<_> = orchard.layers().map(|r| r.image.clone()).collect();
            assert!(orchard.grow(now + i * 1_000_000 / 165, &sky, &spec));
            let bytes = orchard
                .layers()
                .filter(|r| !previous.iter().any(|old| Arc::ptr_eq(old, &r.image)))
                .map(|r| r.image.pixels.len())
                .sum::<usize>();
            peak = peak.max(bytes);
        }
        let mean = cpu().saturating_sub(start) / 330;
        let mut worst=std::time::Duration::ZERO;
        let mut sparse=std::time::Duration::ZERO;
        let mut frames=0;
        loop {
            let previous: Vec<_> = orchard.shoots.iter().map(|(_,r)|r.image.clone()).collect();
            let start = cpu();
            let painting=orchard.grow(now+100_000_000,&sky,&spec);
            let elapsed=cpu().saturating_sub(start);
            frames+=1;
            sparse+=elapsed;
            worst=worst.max(elapsed);
            assert!(frames<=5);
            let changed=orchard.shoots.iter().enumerate().filter(|(i,(_,r))|
                previous.get(*i).is_none_or(|p| !Arc::ptr_eq(p,&r.image))
            ).count();
            assert!(changed<=8);
            for (index,_) in orchard.shoots.iter().enumerate().skip(1) {
                let parent=orchard.tree.nodes[index].parent.unwrap();
                assert!(parent<index && orchard.shoots[parent].0>=model::period(&spec));
            }
            if !painting {break;}
        }
        assert!(frames>1);
        assert_eq!(orchard.tree.nodes.len(),orchard.shoots.len());
        for (i,&node) in orchard.tree.nodes.iter().enumerate(){
            let direct=paint::shoot(layout,&spec,i,orchard.tree.start(node),node);
            let current=&orchard.shoots[i].1;
            assert_eq!(direct.image.id,current.image.id);
            assert_eq!(direct.rectangle,current.rectangle);
        }
        let cached = orchard
            .layers()
            .map(|r| r.image.pixels.len())
            .sum::<usize>();
        let start = cpu();
        for i in 1..=64 {
            assert!(!orchard.grow(now + 100_000_000 + i, &sky, &spec));
        }
        let idle = cpu().saturating_sub(start) / 64;
        assert!(peak > 0 && peak < cached);
        let start = cpu();
        for i in 1..=48 {
            let sky = gap(200. + 10. * i as f32, 810.);
            assert!(!orchard.grow(now + 110_000_000 + i, &sky, &spec));
        }
        let moving = cpu().saturating_sub(start) / 48;
        let panes = orchard.panes.len() * 4;
        let output = orchard.layout.grid.output;
        let plates = orchard.layers().count();
        eprintln!(
            "growth {output:?} {scale}%, panes {glaze:?}, pot {planter:?}, training {training:?}, \
             worker launch {launched:?}, adopt and append {adopted:?}, 330 frames at 165 Hz mean {mean:?}, \
             sparse {frames} frames worst {worst:?} total {sparse:?}, idle {idle:?}, peak changed bytes {peak}, \
             cached bytes {cached}, plates {plates}, panes {panes}, moving light {moving:?}"
        );
    });
    state.background_rasters = vec![state.background_rasters[0].clone(); MAX_RASTER_SCENE_ELEMENTS];
    state.set_wake_after_micros(None);
    append(&mut state);
    assert_eq!(state.wake_after_micros, None);
    assert!(ORCHARD.with(|held| held.borrow().is_none()));
}

#[test]
fn grows_on_the_primary_display_and_falls_back_when_ineligible() {
    use crate::desktop::tests::{rect, rehome_displays};

    let _guard = guard();
    let mut state = desk_state();
    state.windows.retain(|w| w.id == 1);
    state.windows[0].decoration = WindowDecoration::Server;
    state.focused_window = Some(1);
    state.outputs = vec![
        rect(-1280, 0, 1280, 720),
        rect(0, 0, 1280, 720),
        rect(1280, 0, 1280, 720),
    ];
    rehome_displays(&mut state);
    for (index, display) in state.displays.iter_mut().enumerate() {
        display.primary = index == 1;
    }
    // Keep the window on a non-primary display so the primary sky stays clear.
    state.windows[0].rectangle = rect(-1000, 120, 400, 300);
    let mut state = migrate_state(state);
    theme_access::grant_for_test(&mut state, &[ReactToWindows]);
    retained_scene::reset_session();
    let before = state.clone();
    refresh_scene(&mut state);
    validate_migration(&before, &state).unwrap();

    assert_eq!(state.background_rasters.len(), 9);
    for layer in &state.background_rasters {
        assert!(layer.rectangle.fits(state.outputs[1]));
    }
    let clear_sky = ORCHARD.with(|held| {
        let orchard = held.borrow();
        let orchard = orchard.as_ref().unwrap();
        assert_eq!(orchard.request.display, state.displays[1].name);
        assert_eq!(orchard.layout.grid, OutputGrid::of(&state, 1));
        assert_eq!(
            orchard.layout.sky(&state).unwrap().signature(),
            Sky::clear().signature()
        );
        orchard.glass.as_ref().unwrap().0
    });

    // Moving the window onto the primary display shades that orchard.
    state.windows[0].rectangle = rect(200, 120, 400, 300);
    refresh_scene(&mut state);
    ORCHARD.with(|held| {
        let orchard = held.borrow();
        let orchard = orchard.as_ref().unwrap();
        assert_ne!(orchard.glass.as_ref().unwrap().0, clear_sky);
    });

    // Making a non-zero-origin display primary moves the orchard there.
    for (index, display) in state.displays.iter_mut().enumerate() {
        display.primary = index == 2;
    }
    let before = state.clone();
    refresh_scene(&mut state);
    validate_migration(&before, &state).unwrap();
    assert_eq!(state.background_rasters.len(), 9);
    for layer in &state.background_rasters {
        assert!(layer.rectangle.fits(state.outputs[2]));
    }
    ORCHARD.with(|held| {
        let orchard = held.borrow();
        let orchard = orchard.as_ref().unwrap();
        assert_eq!(orchard.request.display, state.displays[2].name);
        assert_eq!(orchard.layout.grid, OutputGrid::of(&state, 2));
    });

    // When the primary display shows a personal background, fall back to the
    // first eligible non-mirrored display showing the built-in background.
    let mut settings = visual::current();
    settings.preferences.outputs.insert(
        state.displays[2].name.clone(),
        visual::Background::Solid { rgb: [1, 2, 3] },
    );
    visual::adopt(settings);
    let before = state.clone();
    refresh_scene(&mut state);
    validate_migration(&before, &state).unwrap();
    assert_eq!(state.background_rasters.len(), 9);
    for layer in &state.background_rasters {
        assert!(layer.rectangle.fits(state.outputs[0]));
    }
    ORCHARD.with(|held| {
        let orchard = held.borrow();
        let orchard = orchard.as_ref().unwrap();
        assert_eq!(orchard.request.display, state.displays[0].name);
        assert_eq!(orchard.layout.grid, OutputGrid::of(&state, 0));
    });
}
