use super::*;
use crate::desktop::tests::{
    attach_portal_monitor_share, desk_state, rect, rehome_displays, validated_wake, AppearanceGuard,
};
use field::{Field, V};
use seeddesk_core::desktop_protocol::{validate_migration, DisplayPower};
use seeddesk_scene::{decode_batch, NodeKind, SceneBudget, SceneTree};
use seeddesk_ui::appearance::{self as visual, theme::magnetism::Axis};

use theme_access::{grant_for_test, Operation::ReactToWindows};

fn recipe() -> Magnetism {
    theme::named("lodestone").unwrap().magnetism.unwrap()
}

#[test]
fn signed_superposition_joins_opposing_poles_and_parts_at_a_null() {
    let spec = recipe();
    let a = rect(60, 240, 300, 200);
    let b = rect(840, 240, 300, 200);
    let c = rect(840, 140, 300, 400);
    let pair = Field::new(&spec, &[a, b]);
    let apart = Field::new(&spec, &[a, c]);
    let middle = V(600., 340.);
    assert!(pair.at(middle).0 > 0.5);
    assert_eq!(apart.at(middle), V::default());
    assert_eq!(apart.at(middle).direction(), None);
    for dx in -1..=1 {
        for dy in -1..=1 {
            if (dx, dy) != (0, 0) {
                assert!(apart.at(middle + V(dx as f32, dy as f32)).length() > 0.);
            }
        }
    }
    for x in [40., 80., 100.] {
        let left = apart.at(middle - V(x, 0.));
        let right = apart.at(middle + V(x, 0.));
        assert!(left.0 > 0.);
        assert_eq!(left, right * (-1.));
    }
    for p in [
        middle,
        middle + V(2., 0.),
        middle - V(4., 8.),
        V(376., 340.),
    ] {
        let sum = Field::new(&spec, &[a]).at(p) + Field::new(&spec, &[c]).at(p);
        assert!((sum - apart.at(p)).length() < 0.00001);
    }
    let mut paths = Vec::new();
    for field in [&pair, &apart] {
        let mut trace = Vec::new();
        field.trace(field.poles[0], 0., 9., 100, |a, b, _| {
            assert!((b - a).dot(field.at(a)) > 0.);
            trace.push(b);
            true
        });
        paths.push(trace);
    }
    assert!(paths[0].last().unwrap().0 > 790.);
    assert!(paths[1].last().unwrap().0 < 600.);
    let mut fan = Vec::new();
    for slope in [-0.55, 0.55] {
        let mut end = middle;
        apart.trace(apart.poles[0], slope, 9., 100, |_, p, _| {
            end = p;
            true
        });
        fan.push(end);
    }
    assert!(fan[0].1 < 200. && fan[1].1 > 480.);
    assert!((fan[0].0 - fan[1].0).abs() < 0.01);
    assert!((fan[0].1 + fan[1].1 - 680.).abs() < 0.01);
    // Opposing bars in the same place disappear entirely at every point.
    let cancelled = Field::new(&spec, &[b, c]);
    assert_eq!(cancelled.at(V(356., 183.)), V::default());
}

#[test]
fn a_vertical_instrument_has_different_poles_needles_and_field_lines() {
    let grid = OutputGrid {
        output: rect(0, 0, 1200, 940),
        scale_percent: 125,
    };
    let bars = [rect(450, 100, 300, 200), rect(450, 640, 300, 200)];
    let mut spec = recipe();
    let (horizontal, horizontal_dipoles) = paint::Instruments::new(grid, &spec).draw(&spec, &bars);
    spec.axis = Axis::South;
    spec.pitch = 24;
    spec.core = 43;
    spec.strength = 44;
    spec.probes = vec![[50, 50]];
    spec.needle = 17;
    std::mem::swap(&mut spec.iron, &mut spec.filament);
    let field = Field::new(&spec, &bars);
    assert_eq!(field.poles[0].centre, V(600., 316.));
    assert_eq!(field.at(V(600., 470.)).direction().unwrap().0, 0.);
    assert!(field.at(V(600., 470.)).1 > 0.);
    let mut end = 0.;
    field.trace(field.poles[0], 0., 8., 45, |_, p, _| {
        end = p.1;
        true
    });
    assert!(end > 600.);
    let (vertical, vertical_dipoles) = paint::Instruments::new(grid, &spec).draw(&spec, &bars);
    assert_ne!(horizontal[0].rectangle, vertical[0].rectangle);
    assert_ne!(horizontal[4].image.width, vertical[4].image.width);
    assert_ne!(horizontal_dipoles, vertical_dipoles);
    spec.axis = Axis::East;
    assert_eq!(
        Field::new(&spec, &[rect(80, 20, 60, 120)]).poles[0].centre,
        V(156., 80.)
    );
}

fn guard() -> AppearanceGuard {
    guard_for(false)
}

fn guard_for(repository: bool) -> AppearanceGuard {
    discard();
    shown_text::reset();
    retained_scene::reset_session();
    let base = if repository {
        AppearanceGuard::repository_theme("lodestone", |_| {})
    } else {
        AppearanceGuard::theme("lodestone", |_| {})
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
        w.rectangle = rect(80 + 800 * i as i32, 310, 360, 216);
    }
    state.windows[0].title = "Coil".into();
    migrate_state(state)
}

fn draw(state: &mut DesktopState) {
    state.background_rasters.clear();
    append(state, false);
    state.background_id = composition_identity(&state.background, &state.background_rasters);
}

#[test]
fn only_current_ordinary_extents_move_the_needles_at_any_cadence() {
    let _guard = guard();
    let mut pending_state = desk();
    grant_for_test(&mut pending_state, &[ReactToWindows]);
    for mode in 0..4 {
        let mut pending = None;
        let mut changed = pending_state.clone();
        append_with(&mut changed, false, |grids, spec, delivery| {
            pending = Some((grids, spec, delivery));
            true
        });
        let (grids, spec, delivery) = pending.unwrap();
        assert!(preparing());
        match mode {
            0 => grant_for_test(&mut changed, &[]),
            1 => changed.displays[0].name.push_str(" replacement"),
            2 => backgrounds::discard_history(),
            _ => (),
        }
        let unexpected = |_, _, _| panic!("overlapping instrument preparation");
        append_with(&mut changed, mode == 3, unexpected);
        assert!(changed.background_rasters.is_empty());
        assert_eq!(preparing(), matches!(mode, 1 | 2));
        append_with(&mut pending_state, false, unexpected);
        assert!(preparing());
        assert!(!delivery.supply(instruments(grids, &spec)));
        discard();
    }
    prepare_dials(&mut pending_state);
    pending_state.windows[0].rectangle.x += 134;
    draw(&mut pending_state);
    assert!(!preparing());
    let first = pending_state.background_rasters.clone();
    assert!(!first.is_empty());
    discard();
    draw(&mut pending_state);
    assert_eq!(pending_state.background_rasters, first);
    discard();

    let mut state = desk();
    refresh_scene(&mut state);
    assert!(state.background_rasters.is_empty());
    grant_for_test(&mut state, &[ReactToWindows]);
    refresh_scene(&mut state);
    let original = state.background_rasters.clone();
    assert!(original.len() > 20 && original.iter().all(|r| !r.pointer_opaque));
    let idle = validated_wake(state.clone(), 1_000_000);
    assert_eq!(idle.wake_after_micros, None);
    assert_eq!(idle.background_id, state.background_id);
    state.windows.reverse();
    state.windows[0].title = "Different".into();
    state.pointer.x += 27.;
    draw(&mut state);
    assert!(original
        .iter()
        .zip(&state.background_rasters)
        .all(|(a, b)| Arc::ptr_eq(&a.image, &b.image)));
    let start = state.windows[0].rectangle;
    let mut sparse = None;
    for stride in [120, 5] {
        for shift in (0..=120).step_by(stride) {
            state.windows[0].rectangle =
                rect(start.x - shift, start.y - shift, 360, 216 + 2 * shift);
            draw(&mut state);
        }
        let changed = state.background_rasters.clone();
        assert_ne!(changed, original);
        assert_eq!(sparse.get_or_insert(changed.clone()), &changed);
        state.windows[0].rectangle = start;
        draw(&mut state);
        assert_eq!(state.background_rasters, original);
    }
    let ordinary = state.windows.pop().unwrap();
    draw(&mut state);
    let single = state.background_id;
    for case in 0..6 {
        let mut target = ordinary.clone();
        match case {
            0 => target.presentation.pointer_input = WindowPointerInput::Desktop,
            1 => target.presentation.minimized = true,
            2 => target.presentation.shown = false,
            3 => target.parent = Some(1),
            4 => target.client_modal = true,
            _ => target.mapped = false,
        }
        state.windows.push(target);
        draw(&mut state);
        assert_eq!(single, state.background_id);
        state.windows.pop();
    }
    state.windows = vec![ordinary; MAX_WINDOWS + 1];
    draw(&mut state);
    assert!(state.background_rasters.is_empty());
    assert!(active_fields().is_empty());
}

fn expect_layers(
    state: &DesktopState,
    trees: &mut [Option<SceneTree>; 2],
    ids: &[u64],
    expected_fields: usize,
) -> Vec<Vec<(seeddesk_scene::RectF, Vec<seeddesk_scene::MagneticDipole>)>> {
    let gpu = &state.appearance.gpu_scene;
    let present = expected_fields > 0;
    let mut found = Vec::with_capacity(2);
    for (slot, payload) in trees
        .iter_mut()
        .zip([&gpu.retained_scene, &gpu.capture_retained_scene])
    {
        let payload = payload.as_ref().unwrap();
        let batch = decode_batch(&payload.delta_bytes, &SceneBudget::default()).unwrap();
        if payload.is_full_reset {
            *slot = Some(SceneTree::new(batch.scene_id))
        }
        let tree = slot.as_mut().unwrap();
        tree.apply_batch(batch).unwrap();
        let images = tree
            .nodes()
            .values()
            .filter_map(|node| match &node.kind {
                NodeKind::Image { resource_id, .. } => Some(resource_id.0),
                _ => None,
            })
            .collect::<std::collections::BTreeSet<_>>();
        for id in ids {
            assert_eq!(images.contains(id), present)
        }
        let mut fields: Vec<_> = tree
            .nodes()
            .values()
            .filter_map(|node| match &node.kind {
                NodeKind::MagneticField {
                    bounds, dipoles, ..
                } => Some((*bounds, dipoles.clone())),
                _ => None,
            })
            .collect();
        fields.sort_by(|a, b| a.0.x.total_cmp(&b.0.x).then(a.0.y.total_cmp(&b.0.y)));
        assert_eq!(fields.len(), expected_fields);
        found.push(fields);
    }
    assert_eq!(found[0], found[1]);
    found
}

fn select_title(state: &mut DesktopState) {
    let label = shown_text::shown()
        .lines()
        .iter()
        .find(|line| &*line.text == "Coil")
        .unwrap()
        .bounds();
    state.pointer = Point {
        x: f64::from(label.x + 2),
        y: f64::from(label.y + label.height / 2),
    };
    let mut modifiers = held_modifiers();
    modifiers.alt = true;
    let old = HELD_MODIFIERS.with(|m| m.replace(modifiers));
    shown_text::before_button(state, PRIMARY_POINTER_BUTTON, true, None);
    HELD_MODIFIERS.with(|m| m.set(old));
    state.pointer.x += 15.;
    assert!(shown_text::motion(state));
    assert!(shown_text::holding());
    state.windows[0].title = "Changed".into();
}

#[test]
fn withdrawal_removes_the_field_from_both_retained_trees_even_during_selection() {
    for case in 0..19 {
        let _guard = guard_for(matches!(case, 3 | 4 | 6));
        let mut state = desk();
        grant_for_test(&mut state, &[ReactToWindows]);
        retained_scene::reset_session();
        refresh_scene(&mut state);
        let mut trees = [None, None];
        let ids = state
            .background_rasters
            .iter()
            .map(|r| retained_scene::fnv1a_64(r.image.id.as_bytes()).max(1))
            .collect::<Vec<_>>();
        assert!(!ids.is_empty());
        let initial_fields = expect_layers(&state, &mut trees, &ids, 1);
        match case {
            0 => select_title(&mut state),
            1 => {
                select_title(&mut state);
                grant_for_test(&mut state, &[])
            }
            2 => grant_for_test(&mut state, &[]),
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
            9 => state.power.lock_required = true,
            10 => state.power.preparing = true,
            11 => state.power.display_power = DisplayPower::Blank,
            12 => state.power.display_power = DisplayPower::Off,
            _ => {
                let mut snapshot = visual::current();
                match case {
                    13 => snapshot.preferences.high_contrast = true,
                    14 => snapshot.preferences.reduced_motion = true,
                    15 => snapshot.preferences.screen_effects = false,
                    16 => {
                        snapshot.preferences.background =
                            visual::Background::Solid { rgb: [1, 2, 3] }
                    }
                    17 => {
                        let mut changed = theme::Published::of(&snapshot.preferences);
                        changed.theme.magnetism.as_mut().unwrap().core = 13;
                        snapshot.theme = Some(Arc::new(changed));
                    }
                    _ => snapshot = visual::Snapshot::default(),
                }
                visual::adopt(snapshot);
            }
        }
        refresh_scene(&mut state);
        assert!(BENCH.with(|held| held.borrow().is_none()), "case {case}");
        assert!(state.background_rasters.is_empty(), "case {case}");
        assert!(active_fields().is_empty(), "case {case}");
        expect_layers(&state, &mut trees, &ids, 0);
        if case == 2 {
            state.windows[0].rectangle.x += 91;
            grant_for_test(&mut state, &[ReactToWindows]);
            refresh_scene(&mut state);
            assert!(!state.background_rasters.is_empty());
            let shifted = expect_layers(&state, &mut trees, &[], 1);
            assert_ne!(shifted, initial_fields);
        }
    }
}

#[test]
fn transport_refresh_reuses_pixels_but_restore_and_rollback_retire_the_bench() {
    let _guard = guard();
    for restore in [true, false] {
        let mut state = desk();
        grant_for_test(&mut state, &[ReactToWindows]);
        refresh_scene(&mut state);
        let original = state.background_rasters.clone();
        for (visible, captured) in [(true, false), (false, true), (true, true)] {
            if visible {
                state.appearance.gpu_scene.retained_scene = None
            }
            if captured {
                state.appearance.gpu_scene.capture_retained_scene = None
            }
            refresh_scene(&mut state);
            assert_eq!(original, state.background_rasters);
            for (a, b) in original.iter().zip(&state.background_rasters) {
                assert!(Arc::ptr_eq(&a.image, &b.image))
            }
        }
        if restore {
            // The broker adopts identical images by identity on receipt.
            // Inspect the generation's own cache for fresh allocations.
            let mut restored = crate::desktop::tests::restore_state(state.clone());
            assert_eq!(restored.background_rasters, original);
            BENCH.with(|held| {
                let bench = held.borrow();
                let rebuilt = &bench.as_ref().unwrap().plates[0].layers;
                assert_eq!(rebuilt, &original);
                for (next, old) in rebuilt.iter().zip(&original) {
                    assert!(!Arc::ptr_eq(&next.image, &old.image));
                }
            });
            restored.windows[0].rectangle.x += 91;
            restored = crate::desktop::tests::restore_state(restored);
            assert!(!restored.background_rasters.is_empty());
            assert_ne!(restored.background_id, state.background_id);
            grant_for_test(&mut restored, &[]);
            let denied = crate::desktop::tests::restore_state(restored);
            assert!(denied.background_rasters.is_empty());
        } else {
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
            state.windows[0].rectangle.x += 84;
            refresh_scene(&mut state);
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
        assert!(BENCH.with(|held| held.borrow().is_none()));
        state.appearance.held_desktop_frame =
            Some(seeddesk_core::desktop_protocol::HeldDesktopFrame {
                frame: 1,
                presented: true,
            });
        draw(&mut state);
        assert!(state.background_rasters.is_empty());
    }
}

// Hold the delivery until the worker has returned, independently of
// thread scheduling. The next draw charges adoption and the live field.
fn prepare_dials(state: &mut DesktopState) {
    use seeddesk_core::clock::{measurement_cpu, CpuClock};
    let cpu = || measurement_cpu(CpuClock::Thread).unwrap_or_default();
    discard();
    state.background_rasters.clear();
    let (send, receive) = ArtDelivery::test_channel();
    let mut pending = None;
    let start = cpu();
    append_with(state, false, |grids, spec, delivery| {
        pending = Some(delivery);
        send.launch("magnetic-dials", grids, spec, instruments)
    });
    let launch = cpu().saturating_sub(start);
    assert!(state.background_rasters.is_empty());
    assert!(preparing() && backgrounds_preparing(false) && !backgrounds_preparing(true));
    let tools = receive.recv().unwrap();
    assert_eq!(tools.len(), state.displays.len());
    assert!(pending.unwrap().supply(tools));
    eprintln!("Lodestone preparation launch, thread CPU {launch:?}");
}

#[test]
fn scaled_plates_fit_migration_and_charge_only_dirty_outputs() {
    use seeddesk_core::clock::{measurement_cpu, CpuClock};
    let _guard = guard();
    let cpu = || measurement_cpu(CpuClock::Thread).unwrap_or_default();
    for scale in [100, 125, 200] {
        let mut state = desk();
        state.outputs = vec![rect(0, 0, 1920, 1080), rect(1920, 0, 1920, 1080)];
        rehome_displays(&mut state);
        for display in &mut state.displays {
            display.scale_percent = scale;
            display.mode.width = 1920 * scale as i32 / 100;
            display.mode.height = 1080 * scale as i32 / 100;
            display.modes = vec![display.mode];
        }
        state.windows[1].rectangle.x += 1920;
        state = migrate_state(state);
        grant_for_test(&mut state, &[ReactToWindows]);
        let before = state.clone();
        prepare_dials(&mut state);
        let start = cpu();
        draw(&mut state);
        let elapsed = cpu().saturating_sub(start);
        eprintln!("Lodestone adoption, two 1920 x 1080 outputs at {scale}%, thread CPU including raster and background hashes {elapsed:?}");
        validate_migration(&before, &state).unwrap();
        for (label, moving, stride) in [
            ("rest", 0, 0),
            ("one", 1, 2),
            ("both", 2, 2),
            ("sparse", 2, 32),
        ] {
            let mut peak = 0;
            let mut ids = std::collections::BTreeSet::new();
            let start = cpu();
            for _ in 0..16 {
                for w in &mut state.windows[..moving] {
                    w.rectangle.x += stride
                }
                draw(&mut state);
                ids.insert(state.background_id);
                let bytes = state
                    .background_rasters
                    .iter()
                    .map(|r| r.image.pixels.len())
                    .sum::<usize>();
                assert!((1..=MAX_BYTES).contains(&bytes));
                peak = peak.max(bytes);
            }
            let elapsed = cpu().saturating_sub(start) / 16;
            assert_eq!(ids.len(), if moving == 0 { 1 } else { 16 });
            eprintln!("Lodestone {label}, {scale}%, mean thread CPU including raster and background hashes {elapsed:?}, peak {peak} bytes");
        }
        // A full plate on each screen must reach both retained trees.
        state.windows[0].rectangle = rect(810, 410, 300, 240);
        state.windows[1].rectangle = rect(2730, 410, 300, 240);
        retained_scene::reset_session();
        invalidate_scene_refresh_cache();
        refresh_scene(&mut state);
        let ids = state
            .background_rasters
            .iter()
            .map(|r| retained_scene::fnv1a_64(r.image.id.as_bytes()).max(1))
            .collect::<Vec<_>>();
        assert!((200..=retained_scene::MAX_BACKGROUND_RASTERS).contains(&ids.len()));
        for &output in &state.outputs {
            assert!(!state
                .background_rasters
                .iter()
                .any(|r| r.rectangle == SceneRect::from_logical(output)));
        }
        expect_layers(&state, &mut [None, None], &ids, 2);
        let image = state.background_rasters[0].clone();
        state.background_rasters = vec![image; retained_scene::MAX_BACKGROUND_RASTERS];
        append(&mut state, false);
        assert_eq!(
            state.background_rasters.len(),
            retained_scene::MAX_BACKGROUND_RASTERS
        );
        assert!(BENCH.with(|held| held.borrow().is_none()));
    }
}

#[test]
fn sixteen_poles_on_both_sides_of_the_seam_keep_both_fields_visible() {
    use seeddesk_core::clock::{measurement_cpu, CpuClock};
    let _guard = guard();
    let mut state = desk();
    state.outputs = vec![rect(0, 0, 1920, 1080), rect(1920, 0, 1920, 1080)];
    rehome_displays(&mut state);
    for display in &mut state.displays {
        display.mode.refresh_mhz = 165_000;
        display.modes = vec![display.mode];
    }
    state = migrate_state(state);
    grant_for_test(&mut state, &[ReactToWindows]);
    let sample = state.windows[0].clone();
    state.windows = (0..MAX_WINDOWS)
        .map(|index| {
            let mut w = sample.clone();
            w.id = index as u64 + 1;
            let i = index as i32;
            w.rectangle = rect(1920 - 214 - 83 * (i % 4), 40 + i * 121, 830, 105);
            w
        })
        .collect();
    let before = state.clone();
    let cpu = || measurement_cpu(CpuClock::Thread).unwrap_or_default();
    prepare_dials(&mut state);
    let mut previous_dipoles = [Vec::new(), Vec::new()];
    let mut trees = [None, None];
    retained_scene::reset_session();
    state.appearance.gpu_scene.retained_scene = None;
    state.appearance.gpu_scene.capture_retained_scene = None;
    let mut peak = (0, 0);
    let mut elapsed = std::time::Duration::ZERO;
    for sample in 0..=16 {
        if sample > 0 {
            state.windows[3].rectangle.x += 3;
        }
        let start = cpu();
        draw(&mut state);
        let cost = cpu().saturating_sub(start);
        let count = state.background_rasters.len();
        let bytes = state
            .background_rasters
            .iter()
            .map(|r| r.image.pixels.len())
            .sum::<usize>();
        assert!((1..=MAX_BYTES).contains(&bytes));
        if sample == 0 {
            eprintln!("Lodestone seam adoption, 2 displays, 8 windows, thread CPU including image and composition hashes {cost:?}, {count} placements, {bytes} bytes");
            validate_migration(&before, &state).unwrap();
        } else {
            peak = (count.max(peak.0), bytes.max(peak.1));
            elapsed += cost;
        }
        retained_scene::emit_desktop_scenes(&mut state, &[], &[], &[]);
        let fields = expect_layers(&state, &mut trees, &[], 2);
        for (i, &output) in state.outputs.iter().enumerate() {
            let layers = state
                .background_rasters
                .iter()
                .filter(|r| r.rectangle.intersects(output));
            assert!(!layers
                .clone()
                .any(|r| r.rectangle == SceneRect::from_logical(output)));
            assert!(layers.count() > 20);
            assert_eq!(fields[0][i].1.len(), MAX_WINDOWS);
            assert_ne!(fields[0][i].1, previous_dipoles[i]);
            previous_dipoles[i].clone_from(&fields[0][i].1);
        }
    }
    let refresh = state.displays[0].mode.refresh_mhz;
    eprintln!("Lodestone seam moving, 2 displays at {refresh} mHz, 8 windows, mean thread CPU including image and composition hashes {:?}, peak {} placements, {} bytes", elapsed/16,peak.0,peak.1);
}
