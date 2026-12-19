use super::*;
use crate::desktop::tests::{
    attach_portal_monitor_share, desk_state, rect, rehome_displays, validated_wake, AppearanceGuard,
};
use seeddesk_core::desktop_protocol::{validate_migration, DesktopDragId, DisplayPower};
use seeddesk_scene::{decode_batch, NodeKind, SceneBudget, SceneTree};
use seeddesk_ui::appearance as visual;
use theme_access::{grant_for_test, Operation::ReactToWindows};

fn guard() -> AppearanceGuard {
    guard_for(false)
}

fn guard_for(repository: bool) -> AppearanceGuard {
    discard();
    retained_scene::reset_session();
    shown_text::reset();
    let base = if repository {
        AppearanceGuard::repository_theme("cyanotype", |_| {})
    } else {
        AppearanceGuard::theme("cyanotype", |_| {})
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
    state.pointer = Point { x: 500., y: 120. };
    state.windows.truncate(1);
    let w = &mut state.windows[0];
    w.decoration = WindowDecoration::Server;
    w.rectangle = rect(295, 235, 510, 500);
    w.title = "Specimen".into();
    migrate_state(state)
}

fn carry(state: &mut DesktopState) {
    let id = state.windows[0].id;
    update_generation_state(state, |g| {
        g.drag = Some(WindowDrag {
            window: id,
            drag_id: Some(DesktopDragId(11)),
            button: PRIMARY_POINTER_BUTTON,
            offset_x: 0.,
            offset_y: 0.,
        })
    });
}

fn grant(state: &mut DesktopState) {
    grant_for_test(state, &[ReactToWindows]);
}

fn draw(clock: &seeddesk_core::clock::harness::HarnessClock, state: &mut DesktopState, dt: u64) {
    clock.advance(std::time::Duration::from_micros(dt));
    let _ = advance_motion(state, dt);
    let before = state.clone();
    refresh_scene(state);
    validate_migration(&before, state).unwrap();
    assert_eq!(before.windows, state.windows);
}

#[test]
fn transmission_accumulates_through_sweeps_and_respects_partial_cover() {
    let _guard = guard();
    let mut state = desk();
    grant(&mut state);
    carry(&mut state);
    let key = theme_access::moving_extent(&state).unwrap().0;
    let s = theme::current().photogram.unwrap();
    let stencil = mask::Stencil::cut(240, s);
    let path = |step: usize, shadows: &[Rect]| {
        let mut field = dose::Field::new(480);
        let mut contact = dose::Contact::new(key, [0, 24], 0);
        contact.shade(&field, shadows.iter().copied());
        for x in (step..=200).step_by(step) {
            let now = x as u64 * 4000;
            let to = [x as i32, 24];
            field.expose(&stencil, &contact, to, now);
            contact.last = now;
            contact.origin = to;
        }
        field.dose
    };
    let steady = path(2, &[]);
    assert_eq!(steady, path(200, &[]));
    assert_eq!(steady, path(25, &[]));
    let partial = path(200, &[rect(60, 0, 55, 160)]);
    let (mut lit, mut shaded) = (0, 0);
    for (i, &dose) in steady.iter().enumerate() {
        let covered = (60..115).contains(&(i % 240));
        assert_eq!(partial[i], if covered { 0 } else { dose });
        if dose != 0 {
            if covered {
                shaded += 1
            } else {
                lit += 1
            }
        }
    }
    assert!(lit > 2000 && shaded > 2000);
    assert!(steady.iter().sum::<u32>() > 0);
    let mut long = dose::Field::new(480);
    let contact = dose::Contact::new(key, [0, 24], 0);
    long.expose(&stencil, &contact, [200, 24], u64::MAX);
    assert!(long.dose.contains(&u32::MAX));
}

#[test]
fn cover_changes_affect_only_the_next_interval_even_at_lift() {
    let _guard = guard();
    let mut state = desk();
    grant(&mut state);
    carry(&mut state);
    let key = theme_access::moving_extent(&state).unwrap().0;
    let spec = theme::current().photogram.unwrap();
    let grid = OutputGrid {
        output: rect(0, 0, 1920, 1080),
        scale_percent: 100,
    };
    let source = rect(900, 350, 300, 380);
    let open = [source];
    let shaded = [source, rect(1150, 350, 550, 410)];
    let print = |start_shaded: bool, switch: u64, steady: bool| {
        let mut sheet = sheet::Sheet::new(grid, stock::Stock::make(480, spec));
        let step = if steady { 20_000 } else { 1_000_000 };
        for now in (0..=3_000_000).step_by(step) {
            let covered = start_shaded != (now >= switch);
            let walls = if covered { &shaded[..] } else { &open[..] };
            let moving = (now < 3_000_000).then_some((key, source));
            assert_eq!(sheet.advance(now, spec, moving, walls), moving.is_none());
        }
        let end = 3_000_000 + u64::from(spec.wash_ms) * 1000;
        if steady {
            for now in (3_020_000..end).step_by(20_000) {
                assert!(sheet.advance(now, spec, None, &[]));
            }
        }
        assert!(!sheet.advance(end, spec, None, &[]));
        let mut layers = Vec::new();
        sheet.append(&mut layers);
        layers
            .into_iter()
            .map(|r| r.image.id.clone())
            .collect::<Vec<_>>()
    };
    let blank = print(true, u64::MAX, false);
    let full = print(false, u64::MAX, false);
    assert_ne!(blank, full);
    for covered in [false, true] {
        let unchanged = if covered { &blank } else { &full };
        for steady in [true, false] {
            assert_eq!(&print(covered, 3_000_000, steady), unchanged);
            // Swapping the first and last lit second must give the
            // same result for a stationary, evenly transmitting mask.
            let mixed = print(covered, 1_000_000, steady);
            assert_eq!(mixed, print(!covered, 2_000_000, !steady));
            assert_ne!(mixed, blank);
            assert_ne!(mixed, full);
        }
    }
}

#[test]
fn a_lower_window_can_enter_or_leave_without_replacing_the_carried_stencil() {
    let _guard = guard();
    let mut open = desk();
    open.windows[0].rectangle = rect(900, 350, 300, 380);
    grant(&mut open);
    carry(&mut open);
    let mut covered = open.clone();
    let mut lower = open.windows[0].clone();
    lower.id += 1;
    lower.rectangle = rect(1310, 350, 180, 410);
    covered.windows.insert(0, lower);
    let mut aside = covered.clone();
    aside.windows[0].rectangle.x = 100;

    let key = |state: &DesktopState| theme_access::moving_extent(state).unwrap().0;
    assert_eq!((key(&open).index, key(&covered).index), (0, 1));
    assert!(key(&open) != key(&covered));
    assert!(key(&open).same_carry(key(&covered)));
    let spec = theme::current().photogram.unwrap();
    let grid = OutputGrid::of(&open, 0);
    let print = |first: Option<&DesktopState>, second: &DesktopState| {
        let mut sheet = sheet::Sheet::new(grid, stock::Stock::make(480, spec));
        for (now, state) in [(0, first), (2_000_000, Some(second))] {
            if let Some(state) = state {
                let walls = theme_access::window_extents(state).collect::<Vec<_>>();
                assert!(!sheet.advance(now, spec, theme_access::moving_extent(state), &walls));
            }
        }
        assert!(sheet.advance(3_000_000, spec, None, &[]));
        assert!(!sheet.advance(7_000_000, spec, None, &[]));
        let mut layers = Vec::new();
        sheet.append(&mut layers);
        layers
            .into_iter()
            .map(|r| r.image.id.clone())
            .collect::<Vec<_>>()
    };

    // Removing a partial cover is optically equivalent to moving it off
    // the sheet. Inserting it below the source is the converse.
    let entering = print(Some(&open), &covered);
    let leaving = print(Some(&covered), &open);
    assert_eq!(entering, print(Some(&aside), &covered));
    assert_eq!(leaving, print(Some(&covered), &aside));
    assert_ne!(entering, leaving);
    let uninterrupted = print(Some(&open), &open);
    assert_ne!(uninterrupted, entering);
    assert_ne!(uninterrupted, leaving);
    let mut another = open.clone();
    update_generation_state(&mut another, |g| {
        g.drag.as_mut().unwrap().drag_id = Some(DesktopDragId(12))
    });
    let mut resized = open.clone();
    resized.windows[0].rectangle.width += 20;
    let mut replacement = open.clone();
    replacement.windows[0].id += 1;
    carry(&mut replacement);
    for new in [&another, &resized, &replacement] {
        assert!(!key(&open).same_carry(key(new)));
        let fresh = print(None, new);
        assert_eq!(print(Some(&open), new), fresh);
        assert_ne!(fresh, uninterrupted);
    }
}

#[test]
fn two_recipes_distinguish_dwell_and_overlap_and_fix_irreversibly() {
    let _guard = guard();
    let mut state = desk();
    grant(&mut state);
    carry(&mut state);
    let key = theme_access::moving_extent(&state).unwrap().0;
    let base = theme::current().photogram.unwrap();
    let other = Photogram {
        mask: theme::photogram::Mask::Fern,
        span_percent: 42,
        response: theme::photogram::Response::Soft,
        half_dose_ms: 900,
        wash_ms: 600,
        paper: theme::Color::rgb(252, 250, 223),
        emulsion: theme::Color::rgb(252, 220, 160),
        stencil: theme::Color::rgb(20, 53, 23),
        pigments: [
            theme::Color::rgb(221, 131, 19),
            theme::Color::rgb(127, 67, 23),
            theme::Color::rgb(31, 17, 12),
        ],
    };
    let print = |spec: Photogram| {
        let stock = stock::Stock::make(480, spec);
        let expose = |x, duration| {
            let mut field = dose::Field::new(480);
            let contact = dose::Contact::new(key, [x, 40], 0);
            field.expose(&stock.mask, &contact, contact.origin, duration);
            field
        };
        let t = u64::from(spec.half_dose_ms) * 1000;
        let a = expose(20, t);
        let b = expose(68, 2 * t);
        let mut both = expose(20, t);
        let second = dose::Contact::new(key, [68, 40], 0);
        both.expose(&stock.mask, &second, second.origin, 2 * t);
        let mut overlaps = 0;
        for ((a, b), sum) in a.dose.iter().zip(&b.dose).zip(&both.dose) {
            assert_eq!(a + b, *sum);
            if *a > 0
                && *b > 0
                && stock.tones[(sum >> 4) as usize] != stock.tones[(b >> 4) as usize]
            {
                overlaps += 1;
            }
        }
        assert!(overlaps > 100);
        let print = |field: &dose::Field| {
            (0..stock.blue.len())
                .map(|i| stock.develop(field, i, 400.).id.clone())
                .collect::<Vec<_>>()
        };
        assert_ne!(print(&a), print(&expose(20, 2 * t)));
        assert_ne!(print(&both), print(&b));
        let grid = OutputGrid::of(&state, 0);
        let mut sheet = sheet::Sheet::new(grid, stock);
        let moving = Some((key, rect(850, 300, 400, 360)));
        assert!(!sheet.advance(0, spec, moving, &[]));
        assert!(sheet.advance(t, spec, None, &[]));
        let end = t + u64::from(spec.wash_ms) * 1000;
        assert!(sheet.advance(end - 1, spec, None, &[]));
        assert!(!sheet.advance(end, spec, None, &[]));
        let mut fixed = Vec::new();
        sheet.append(&mut fixed);
        assert!(!sheet.advance(end + 8 * t, spec, None, &[grid.output]));
        let mut later = Vec::new();
        sheet.append(&mut later);
        assert_eq!(fixed, later);
        assert!(fixed
            .iter()
            .zip(&later)
            .all(|(a, b)| Arc::ptr_eq(&a.image, &b.image)));
        fixed
    };
    assert_ne!(print(base), print(other));
}

fn layers(state: &DesktopState) -> Vec<u64> {
    state
        .background_rasters
        .iter()
        .map(|r| retained_scene::fnv1a_64(r.image.id.as_bytes()).max(1))
        .collect()
}

fn check(state: &DesktopState, trees: &mut [Option<SceneTree>; 2], ids: &[u64], present: bool) {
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
        let images = tree
            .nodes()
            .values()
            .filter_map(|n| match &n.kind {
                NodeKind::Image { resource_id, .. } => Some(resource_id.0),
                _ => None,
            })
            .collect::<BTreeSet<_>>();
        for id in ids {
            assert_eq!(images.contains(id), present);
        }
    }
}

fn hold_title(state: &mut DesktopState) {
    let title = shown_text::shown()
        .lines()
        .iter()
        .find(|line| &*line.text == "Specimen")
        .unwrap()
        .bounds();
    state.pointer = Point {
        x: f64::from(title.x + 2),
        y: f64::from(title.y + title.height / 2),
    };
    let mut modifiers = held_modifiers();
    modifiers.alt = true;
    let old = HELD_MODIFIERS.with(|v| v.replace(modifiers));
    shown_text::before_button(state, PRIMARY_POINTER_BUTTON, true, None);
    HELD_MODIFIERS.with(|v| v.set(old));
    state.pointer.x += 26.;
    assert!(shown_text::motion(state));
    assert!(shown_text::holding());
    state.windows[0].title = "Changed".into();
}

#[test]
fn every_withdrawal_retires_fixed_art_from_display_and_capture() {
    seeddesk_test_seal::seal_test!();
    let directory = tempfile::tempdir().unwrap();
    let clock = seeddesk_core::clock::harness::HarnessClock::install(directory.path());
    for mode in 0..18 {
        let _guard = guard_for(matches!(mode, 2 | 3 | 5));
        let mut state = desk();
        let snapshot = visual::current();
        refresh_scene(&mut state);
        assert!(state.background_rasters.is_empty());
        grant(&mut state);
        draw(clock, &mut state, 0);
        let plain = layers(&state);
        assert!(plain.len() > 10);
        carry(&mut state);
        draw(clock, &mut state, 0);
        // Let the shell's own hover and press transitions finish first.
        draw(clock, &mut state, 1_000_000);
        assert_eq!(motion_wake(), None, "stationary carry {mode}");
        update_generation_state(&mut state, |g| g.drag = None);
        motion::adopt_refresh(Some(165_000));
        draw(clock, &mut state, 2_000_000);
        assert_eq!(motion_wake(), Some(6_061));
        motion::adopt_refresh(None);
        retained_scene::reset_session();
        draw(clock, &mut state, 4_000_000);
        let ids = layers(&state)
            .into_iter()
            .filter(|id| !plain.contains(id))
            .collect::<Vec<_>>();
        assert!(ids.len() > 5);
        let mut trees = [None, None];
        check(&state, &mut trees, &ids, true);
        let mut resume = state.clone();
        match mode {
            0 => hold_title(&mut state),
            1 => grant_for_test(&mut state, &[]),
            2 => state.target_geometry.caret_sensitive = true,
            3 => state.target_geometry.host_card_shown = true,
            4 => update_generation_state(&mut state, |g| g.lock = Some(Lock::default())),
            5 => attach_portal_monitor_share(
                &mut state,
                "/org/freedesktop/portal/desktop/session/1_2/share",
                91,
                1,
            ),
            6 => Arc::make_mut(state.theme_access.as_mut().unwrap()).identity[0] ^= 1,
            7 => {
                Arc::make_mut(state.theme_access.as_mut().unwrap()).preview_owner =
                    Some("a".repeat(32))
            }
            8 => state.power.lock_required = true,
            9 => state.power.preparing = true,
            10 => state.power.display_power = DisplayPower::Off,
            11 => state.power.display_power = DisplayPower::Blank,
            12 => grant_for_test(
                &mut state,
                &[ReactToWindows, theme_access::Operation::LinkControls],
            ),
            13 => state.displays[0].name = "Replacement".into(),
            _ => {
                let mut next = snapshot.clone();
                match mode {
                    14 => next.preferences.high_contrast = true,
                    15 => next.preferences.reduced_motion = true,
                    16 => next.preferences.screen_effects = false,
                    _ => next.preferences.background = visual::Background::Solid { rgb: [1, 2, 3] },
                }
                visual::adopt(next);
            }
        }
        refresh_scene(&mut state);
        check(&state, &mut trees, &ids, false);
        if mode == 12 || mode == 13 {
            assert_eq!(layers(&state), plain);
        } else {
            assert!(state.background_rasters.is_empty(), "withdrawal {mode}");
            assert!(TABLE.with(|s| s.borrow().is_none()));
        }
        shown_text::reset();
        reset_portal_indicators();
        visual::adopt(snapshot);
        refresh_scene(&mut resume);
        assert_eq!(layers(&resume), plain, "resume {mode}");
    }
}

#[test]
fn full_transport_preserves_latent_dose_while_restore_and_rollback_destroy_it() {
    seeddesk_test_seal::seal_test!();
    let directory = tempfile::tempdir().unwrap();
    let clock = seeddesk_core::clock::harness::HarnessClock::install(directory.path());
    for mode in 0..4 {
        let _guard = guard();
        let mut state = desk();
        grant(&mut state);
        draw(clock, &mut state, 0);
        let blank = layers(&state);
        carry(&mut state);
        draw(clock, &mut state, 0);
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
        draw(clock, &mut state, 2_000_000);
        match mode {
            0 => {
                for which in 0..3 {
                    if which != 1 {
                        state.appearance.gpu_scene.retained_scene = None;
                    }
                    if which != 0 {
                        state.appearance.gpu_scene.capture_retained_scene = None;
                    }
                    draw(clock, &mut state, 0);
                }
            }
            1 => {
                // Restore drops the drag, then composes a fresh authorised
                // sheet in the same answer. Inspect the actual replacement.
                state = crate::desktop::tests::restore_state(state);
                assert!(theme_access::moving_extent(&state).is_none());
                assert_eq!(layers(&state), blank);
            }
            2 => {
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
            _ => {
                grant_for_test(&mut state, &[]);
                refresh_scene(&mut state);
                grant(&mut state);
            }
        }
        if mode >= 2 {
            assert!(TABLE.with(|s| s.borrow().is_none()));
        }
        update_generation_state(&mut state, |g| g.drag = None);
        draw(clock, &mut state, 0);
        draw(clock, &mut state, 4_000_000);
        assert_eq!(layers(&state) == blank, mode != 0, "withdrawal {mode}");
        let id = state.background_id;
        // Release can start a fresh hover on the title bar or the panel.
        draw(clock, &mut state, 1_000_000);
        assert_eq!(state.background_id, id);
        assert_eq!(motion_wake(), None, "settled print {mode}");
        let after = validated_wake(state, 5_000_000);
        assert_eq!(after.background_id, id);
        let idle = validated_wake(after, 1_000_000);
        assert_eq!(idle.background_id, id);
        assert_eq!(idle.wake_after_micros, None, "idle {mode}");
    }
}

#[test]
fn discarded_or_superseded_stock_never_arrives_after_an_equal_size_request() {
    let _guard = guard();
    let mut state = desk();
    grant(&mut state);
    let spec = theme::current().photogram.unwrap();
    let request = |state: &DesktopState| ArtRequest {
        theme: theme::current(),
        access: state.theme_access.clone(),
        outputs: vec![(state.displays[0].name.clone(), OutputGrid::of(state, 0))],
    };
    for mode in 0..4 {
        let mut late = None;
        WORKER.with(|slot| {
            assert!(slot
                .borrow_mut()
                .adopt(request(&state), &spec, |_, _, delivery| {
                    late = Some(delivery);
                    true
                })
                .is_none());
        });
        let mut other = request(&state);
        match mode {
            0 => {
                grant_for_test(&mut state, &[]);
                advance(&state, false);
                assert!(!preparing());
                grant(&mut state);
            }
            1 => other.outputs[0].0 = "New display".into(),
            2 => other.theme = Arc::new((*other.theme).clone()),
            _ => other.access = None,
        }
        WORKER.with(|slot| {
            assert!(slot
                .borrow_mut()
                .adopt(other, &spec, |_, _, _| {
                    panic!("started a second worker while the old one was still painting")
                })
                .is_none());
        });
        assert!(preparing());
        assert!(!late.unwrap().supply(Vec::new()));
        let (_, stock) = WORKER
            .with(|slot| slot.borrow_mut().adopt(request(&state), &spec, start_stock))
            .unwrap();
        assert_eq!(stock.len(), 1);
        assert!(!preparing());
    }
}

#[test]
fn grazing_either_mask_at_fractional_scale_preserves_a_valid_desktop() {
    let _guard = guard();
    let mut state = desk();
    state.outputs = vec![rect(0, 0, 1920, 1080), rect(-1280, 0, 1280, 720)];
    rehome_displays(&mut state);
    for (index, scale) in [125, 175].into_iter().enumerate() {
        state.displays[index].scale_percent = scale;
        let g = OutputGrid::of(&state, index);
        let display = &mut state.displays[index];
        display.mode.width = g.device_offset(g.output.width);
        display.mode.height = g.device_offset(g.output.height);
        display.modes = vec![display.mode];
    }
    let mut state = migrate_state(state);
    grant(&mut state);
    carry(&mut state);
    let key = theme_access::moving_extent(&state).unwrap().0;
    for mask in [
        theme::photogram::Mask::Dragonfly,
        theme::photogram::Mask::Fern,
    ] {
        let mut spec = theme::current().photogram.unwrap();
        spec.mask = mask;
        spec.span_percent = 64;
        let mut sheets = [0, 1].map(|index| {
            let grid = OutputGrid::of(&state, index);
            sheet::Sheet::new(grid, stock::Stock::make(width(grid), spec))
        });
        for edge in [0, 1920] {
            for inset in [0, 8, 11, 12, 14, 23, 40, 101, 270, 650] {
                let before = state.clone();
                let r = rect(edge - 300 - inset, 168, 300, 310);
                state.background_rasters.clear();
                for s in &mut sheets {
                    s.advance(0, spec, Some((key, r)), &[r]);
                    s.append(&mut state.background_rasters);
                }
                let count = state.background.len() as u32;
                for layer in &mut state.background_rasters {
                    layer.solid_elements_before = count;
                }
                state.background_id =
                    composition_identity(&state.background, &state.background_rasters);
                assert!(
                    state
                        .background_rasters
                        .iter()
                        .map(|r| r.image.pixels.len())
                        .sum::<usize>()
                        <= 8 * 1024 * 1024
                );
                validate_migration(&before, &state).unwrap();
            }
        }
    }
}

#[test]
fn two_sheet_work_includes_hashing_moving_sparse_washing_and_resting() {
    use seeddesk_core::clock::{measurement_cpu, CpuClock};
    let cpu = || measurement_cpu(CpuClock::Thread).unwrap_or_default();
    let _guard = guard();
    let mut state = desk();
    grant(&mut state);
    carry(&mut state);
    let key = theme_access::moving_extent(&state).unwrap().0;
    let s = theme::current().photogram.unwrap();
    let start = cpu();
    let mut sheets = [(-1920, 125), (0, 200)].map(|(x, scale_percent)| {
        let g = OutputGrid {
            output: rect(x, 0, 1920, 1080),
            scale_percent,
        };
        sheet::Sheet::new(g, stock::Stock::make(width(g), s))
    });
    let cold = cpu().saturating_sub(start);
    let mut held = Vec::<RasterSceneElement>::new();
    let mut bytes = 0;
    let mut fresh = 0;
    let mut frame = |now: u64, x: Option<i32>, covered: bool| {
        let start = cpu();
        let moving = x.map(|x| (key, rect(x, 370, 300, 320)));
        let mut walls = Vec::new();
        if let Some((_, r)) = moving {
            walls.push(r);
        }
        if covered {
            walls.extend((0..23).map(|i| rect(1160 + i * 18, 430 + i * 3, 7, 140)));
        }
        let mut layers = Vec::new();
        let mut active = false;
        for sheet in &mut sheets {
            active |= sheet.advance(now, s, moving, &walls);
            sheet.append(&mut layers);
        }
        std::hint::black_box(composition_identity(&[], &layers));
        let elapsed = cpu().saturating_sub(start);
        bytes = bytes.max(layers.iter().map(|r| r.image.pixels.len()).sum::<usize>());
        let changed = layers
            .iter()
            .filter(|r| !held.iter().any(|h| Arc::ptr_eq(&h.image, &r.image)))
            .map(|r| r.image.pixels.len())
            .sum::<usize>();
        if !held.is_empty() {
            fresh = fresh.max(changed);
        }
        held = layers;
        (elapsed, active, changed)
    };
    let mut moving = std::time::Duration::ZERO;
    let mut peak = moving;
    for n in 0..96 {
        let (t, active, _) = frame(n * 1_000_000 / 165, Some(860 + n as i32), false);
        assert!(!active);
        moving += t;
        peak = peak.max(t);
    }
    assert!(!frame(600_000, Some(956), true).1);
    let sparse = frame(15_000_000, Some(1110), true).0;
    assert!(frame(16_000_000, None, false).1);
    let mut wash = std::time::Duration::ZERO;
    let mut wash_peak = wash;
    for n in 1..=40 {
        let (t, active, changed) = frame(16_000_000 + n * 1_000_000 / 165, None, false);
        assert!(active && changed > 0);
        wash += t;
        wash_peak = wash_peak.max(t);
    }
    let finish = frame(24_000_000, None, false);
    assert!(!finish.1);
    let (idle, active, changed) = frame(95_000_000, None, false);
    assert_eq!((active, changed), (false, 0));
    assert!(bytes <= 8 * 1024 * 1024 && fresh > 0);
    eprintln!("Cyanotype 1920x1080 at 125% + 200%, thread CPU with raster and composition hashes: cold stock {cold:?}, moving 165 Hz mean {:?} peak {peak:?}, sparse with 23 shadows {sparse:?}, wash mean {:?} peak {wash_peak:?}, sparse finish {:?} ({} B replaced), idle {idle:?}, placed peak {bytes} B, replaced peak {fresh} B, field {} B, occlusion mask {} B",moving/96,wash/40,finish.0,finish.2,960*640,480*320);
}
