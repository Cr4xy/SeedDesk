use super::*;
use crate::desktop::tests::{
    attach_portal_monitor_share, desk_state, rehome_displays, AppearanceGuard,
};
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
fn spec() -> Granular {
    theme::named("hourglass").unwrap().granular.unwrap()
}

fn inventory(bed: &Bed, first: usize) -> [usize; 3] {
    let mut n = [0; 3];
    for g in &bed.cells[first * bed.cols..] {
        if g.mineral != 0 {
            n[usize::from(g.mineral) - 1] += 1;
        }
    }
    n
}

fn region() -> Rect {
    area(0, 0, 1280, 720)
}

fn ledges(b: &Bed, gap: usize) -> Vec<Rect> {
    let left = b.x(b.source - gap / 2);
    let right = b.x(b.source + gap.div_ceil(2));
    vec![area(0, 372, left, 1), area(right, 372, 1280 - right, 1)]
}

fn deposit(s: Granular, hz: u64, seconds: u64) -> Bed {
    let mut b = Bed::new(s, region(), 0);
    let walls = ledges(&b, 0);
    for frame in 0..=seconds * hz {
        b.advance(frame * 1_000_000 / hz, walls.clone());
    }
    b
}

#[test]
fn sparse_and_fast_frames_pack_identical_strata_under_two_recipes() {
    // A half-second pause during the pour. The shelf is already
    // carrying grains, and a frame may spend only 32 ticks on it.
    let mut delayed = deposit(spec(), 60, 4);
    let mut regular = delayed.clone();
    let shelf = ledges(&delayed, 0);
    let contact = (0..delayed.rows).find(|&y| delayed.y(y + 1) > 372).unwrap() - 1;
    assert!(delayed.active && delayed.issued < spec().charge());
    assert!(inventory(&delayed, contact).iter().sum::<usize>() > 10);
    let mut stationary = delayed.clone();
    delayed.advance(4_500_000, vec![]);
    regular.advance(4_160_000, vec![]);
    assert_eq!(delayed.cells, regular.cells);
    assert!(!delayed.advance(4_500_000, vec![]));
    assert_eq!(delayed.cells, regular.cells);
    for n in 1..=12 {
        delayed.advance(4_500_000 + n * 5_000, vec![]);
        regular.advance(4_160_000 + n * 5_000, vec![]);
        assert_eq!(delayed.cells, regular.cells);
    }
    assert!(inventory(&delayed, contact + 1).iter().sum::<usize>() > 0);

    // With no geometry change, the delayed bed must catch up completely.
    let mut uninterrupted = deposit(spec(), 60, 4);
    for n in 1..=5 {
        stationary.advance(4_500_000, shelf.clone());
        uninterrupted.advance(4_000_000 + n * 100_000, shelf.clone());
    }
    assert_eq!(stationary.cells, uninterrupted.cells);
    assert_eq!(inventory(&stationary, contact + 1), [0; 3]);

    let mut other = spec();
    other.strata = [140, 85, 150];
    other.cycles = 3;
    other.source = 650;
    other.gravity = 16;
    other.rate = 172;
    other.pitch = 5;
    other.friction = [1, 1, 2];
    for s in [spec(), other] {
        let sparse = deposit(s, 8, 4);
        assert!(sparse.active && sparse.issued > 0);
        assert_eq!(sparse.cells, deposit(s, 165, 4).cells);
        let mut bed = deposit(s, 10, 15);
        assert!(!bed.active);
        assert_eq!(bed.issued, s.charge());
        assert_eq!(
            inventory(&bed, 0),
            s.strata.map(|n| usize::from(n) * usize::from(s.cycles))
        );
        assert_eq!(
            inventory(&bed, bed.rows / 2),
            [0; 3],
            "a one-pixel shelf must hold"
        );
        let held = bed.cells.clone();
        assert!(!bed.advance(600_000_000, ledges(&bed, 0)));
        assert_eq!(held, bed.cells);
        bed.advance(600_000_000, vec![]);
        assert_eq!(held, bed.cells, "idle time cannot be saved up");
        assert!(bed.active);
    }
}

#[test]
fn a_jammed_throat_a_trickle_and_a_surge_release_the_same_grains() {
    let piled = deposit(spec(), 10, 14);
    let total = inventory(&piled, 0);
    let released = |gap| {
        let mut b = piled.clone();
        let walls = ledges(&b, gap);
        for n in 0..=16 {
            b.advance(14_000_000 + n * 100_000, walls.clone());
        }
        assert_eq!(inventory(&b, 0), total);
        inventory(&b, b.rows / 2).into_iter().sum::<usize>()
    };
    let narrow = released(3);
    let wide = released(18);
    eprintln!("After 1.6 s, three cells released {narrow} grains, eighteen released {wide}");
    assert_eq!(released(1), 0);
    assert!(narrow > 30 && wide > narrow * 2);
    let mut b = piled;
    let block = vec![area(550, 230, 160, 200)];
    b.advance(15_000_000, block.clone());
    assert_eq!(
        b.cells
            .iter()
            .enumerate()
            .filter(|(i, g)| b.covered[*i] && g.mineral != 0)
            .count(),
        0,
        "a window with free room around it displaces every covered grain"
    );
    assert_eq!(inventory(&b, 0), total);
    // Covering the entire work area leaves nowhere to displace to, so grains
    // remain conserved underneath until uncovered.
    let full = vec![region()];
    b.advance(15_100_000, full.clone());
    let covered = b
        .cells
        .iter()
        .enumerate()
        .filter(|(i, g)| b.covered[*i] && g.mineral != 0)
        .map(|(i, g)| (i, g.mineral, g.facet))
        .collect::<Vec<_>>();
    assert_eq!(covered.len(), total.iter().sum::<usize>());
    for n in 1..=45 {
        b.advance(15_100_000 + n * 100_000, full.clone());
    }
    assert!(covered
        .iter()
        .all(|&(i, m, f)| (b.cells[i].mineral, b.cells[i].facet) == (m, f)));
    assert_eq!(inventory(&b, 0), total);
    for n in 0..=55 {
        b.advance(20_000_000 + n * 100_000, vec![]);
    }
    assert!(!b.active);
    assert_eq!(inventory(&b, b.rows / 2), total);
    assert_eq!(b.issued, spec().charge());
}

#[test]
fn moving_windows_displace_sand_along_their_path_without_tunneling() {
    let s = spec();
    let total = s.strata.map(|n| usize::from(n) * usize::from(s.cycles));
    let covered_count = |b: &Bed| {
        b.cells
            .iter()
            .enumerate()
            .filter(|(i, g)| b.covered[*i] && g.mineral != 0)
            .count()
    };

    // 1. Pushing a window rightward across a settled floor cone plows sand
    // ahead without losing grains or tunneling behind the window.
    let mut plow = Bed::new(s, region(), 0);
    for n in 0..=150 {
        plow.advance(n * 100_000, vec![]);
    }
    assert!(!plow.active);
    assert_eq!(inventory(&plow, 0), total);
    let mut t = 15_100_000;
    let mean_x = |b: &Bed| {
        let (sum, count) = b
            .cells
            .iter()
            .enumerate()
            .filter(|(_, g)| g.mineral != 0)
            .fold((0_usize, 0_usize), |(sum, count), (i, _)| {
                (sum + i % b.cols, count + 1)
            });
        sum / count
    };
    let start_mean_x = mean_x(&plow);
    for step in 0..=16 {
        let wall = area(320 + step * 24, 480, 180, 240);
        plow.advance(t, vec![wall]);
        t += 16_000;
        assert_eq!(inventory(&plow, 0), total);
        assert_eq!(covered_count(&plow), 0);
    }
    for _ in 0..40 {
        plow.advance(t, vec![area(320 + 16 * 24, 480, 180, 240)]);
        t += 100_000;
    }
    assert!(
        mean_x(&plow) > start_mean_x + 15,
        "sweeping right should shift the pile rightward"
    );

    // 2. Lifting a window with sand resting on top carries the pile upward.
    let mut lift = Bed::new(s, region(), 0);
    let base_shelf = area(420, 440, 440, 160);
    for n in 0..=220 {
        lift.advance(n * 100_000, vec![base_shelf]);
    }
    assert!(!lift.active);
    assert_eq!(inventory(&lift, 0), total);
    let mut lift_t = 22_100_000;
    for step in 1..=10 {
        let raised = area(420, 440 - step * 12, 440, 160);
        lift.advance(lift_t, vec![raised]);
        lift_t += 16_000;
        assert_eq!(inventory(&lift, 0), total);
        assert_eq!(covered_count(&lift), 0);
    }
    let raised_top_row = (0..lift.rows)
        .find(|&y| lift.y(y + 1) > 440 - 10 * 12)
        .unwrap();
    let above_raised = lift.cells[..raised_top_row * lift.cols]
        .iter()
        .filter(|g| g.mineral != 0)
        .count();
    assert!(
        above_raised > total.iter().sum::<usize>() / 2,
        "lifting a supporting window should raise the sand sitting on it"
    );

    // 3. Pressing a window straight down onto a floor cone squeezes sand out
    // to both sides without leaving grains covered.
    let mut press = Bed::new(s, region(), 0);
    for n in 0..=150 {
        press.advance(n * 100_000, vec![]);
    }
    let mut press_t = 15_100_000;
    for step in 0..=12 {
        let block = area(490, 360 + step * 15, 300, 180);
        press.advance(press_t, vec![block]);
        press_t += 16_000;
        assert_eq!(inventory(&press, 0), total);
        assert_eq!(covered_count(&press), 0);
    }
    let left_col = (0..press.cols).find(|&x| press.x(x + 1) > 490).unwrap();
    let right_col = (0..press.cols).find(|&x| press.x(x) >= 790).unwrap();
    let mut left_side = 0_usize;
    let mut right_side = 0_usize;
    for (i, g) in press.cells.iter().enumerate() {
        if g.mineral != 0 {
            let col = i % press.cols;
            if col < left_col {
                left_side += 1;
            } else if col >= right_col {
                right_side += 1;
            }
        }
    }
    assert!(
        left_side > 100 && right_side > 100,
        "pressing down onto a centred pile should squeeze sand to both sides ({left_side}, {right_side})"
    );

    // 4. Pressing a full-width window down onto a floor pile cannot tunnel
    // grains through the solid window onto its roof; narrowing it later
    // releases them sideways through the new opening.
    let mut piston = Bed::new(s, region(), 0);
    for n in 0..=150 {
        piston.advance(n * 100_000, vec![]);
    }
    let mut piston_t = 15_100_000;
    for step in 0..=12 {
        let bar = area(0, 320 + step * 16, 1280, 220);
        piston.advance(piston_t, vec![bar]);
        piston_t += 16_000;
        assert_eq!(inventory(&piston, 0), total);
    }
    let final_bar_top = 320 + 12 * 16;
    let roof_row = (0..piston.rows)
        .find(|&y| piston.y(y + 1) > final_bar_top)
        .unwrap();
    let above_piston = piston.cells[..roof_row * piston.cols]
        .iter()
        .filter(|g| g.mineral != 0)
        .count();
    assert_eq!(
        above_piston, 0,
        "sand trapped under a full-width window must never tunnel onto its roof"
    );
    let trapped_before = covered_count(&piston);
    assert!(trapped_before > 0);
    // Opening a gap on the right side lets the adjacent trapped pile squeeze
    // out laterally; sand may spill around the newly opened right corner, but
    // never tunnels vertically onto the far side of the window's roof.
    piston.advance(piston_t, vec![area(0, final_bar_top, 1080, 220)]);
    assert_eq!(inventory(&piston, 0), total);
    assert!(
        covered_count(&piston) < trapped_before,
        "opening a side gap should release adjacent trapped sand"
    );
    let far_left_col = (0..piston.cols).find(|&x| piston.x(x) >= 600).unwrap();
    let on_far_roof = piston.cells[..roof_row * piston.cols]
        .iter()
        .enumerate()
        .filter(|(i, g)| g.mineral != 0 && i % piston.cols < far_left_col)
        .count();
    assert_eq!(on_far_roof, 0);
    // Removing the window frees every remaining grain cleanly.
    piston.advance(piston_t + 16_000, vec![]);
    assert_eq!(covered_count(&piston), 0);
    assert_eq!(inventory(&piston, 0), total);
}

#[test]
fn clicking_the_hopper_refills_only_its_display_on_bare_desktop() {
    use crate::desktop::tests::{pointer_down_event, pointer_up_event, validated_event};

    let _guard = guard();
    let mut state = desk_state();
    state.windows.clear();
    state.focused_window = None;
    state.outputs.push(area(-1280, 0, 1280, 720));
    rehome_displays(&mut state);
    let mut state = migrate_state(state);
    grant(&mut state);
    refresh_scene(&mut state);

    // Let both displays pour all strata and settle completely.
    for _ in 0..140 {
        let _ = advance_motion(&mut state, 120_000);
        begin_motion_frame(&mut state);
        advance(&state, false);
        end_motion_frame(&mut state);
    }
    refresh_scene(&mut state);
    assert_eq!(motion_wake(), None);

    let full_charge = spec().charge();
    let snapshot = || {
        GLASS.with(|held| {
            let collection = held.borrow();
            let collection = collection.as_ref().expect("two active cabinets");
            collection
                .cabinets
                .iter()
                .map(|c| {
                    (
                        c.bed.issued,
                        paint::level(&c.bed),
                        paint::hopper_rect(&c.bed),
                        c.hopper.image.id.clone(),
                        c.bed.active,
                    )
                })
                .collect::<Vec<_>>()
        })
    };
    let settled = snapshot();
    assert_eq!(settled.len(), 2);
    assert_eq!(settled[0].0, full_charge);
    assert_eq!(settled[0].1, 0);
    assert!(!settled[0].4);
    assert_eq!(settled[1].0, full_charge);
    assert_eq!(settled[1].1, 0);
    assert!(!settled[1].4);

    let hopper0 = settled[0].2;
    let hopper0_center = Point {
        x: f64::from(hopper0.x + hopper0.width / 2),
        y: f64::from(hopper0.y + hopper0.height / 2),
    };

    // Secondary-clicking the hopper opens the desktop menu without refilling.
    state = validated_event(
        state,
        pointer_down_event(CONTEXT_MENU_BUTTON, hopper0_center),
    );
    state = validated_event(state, pointer_up_event(CONTEXT_MENU_BUTTON, hopper0_center));
    assert!(open_desktop_menu(&state).is_some());
    assert_eq!(snapshot()[0].0, full_charge);
    assert!(!snapshot()[0].4);

    // Primary-clicking the hopper while a menu is open dismisses the menu
    // rather than resetting the hourglass.
    state = validated_event(
        state,
        pointer_down_event(PRIMARY_POINTER_BUTTON, hopper0_center),
    );
    state = validated_event(
        state,
        pointer_up_event(PRIMARY_POINTER_BUTTON, hopper0_center),
    );
    assert!(open_desktop_menu(&state).is_none());
    assert_eq!(snapshot()[0].0, full_charge);
    assert!(!snapshot()[0].4);

    // Clicking bare desktop outside the hopper does not refill.
    let outside = Point {
        x: f64::from(hopper0.x - 40),
        y: f64::from(hopper0.bottom() + 40),
    };
    state = validated_event(state, pointer_down_event(PRIMARY_POINTER_BUTTON, outside));
    state = validated_event(state, pointer_up_event(PRIMARY_POINTER_BUTTON, outside));
    assert_eq!(snapshot()[0].0, full_charge);
    assert!(!snapshot()[0].4);

    // Clicking a window that covers the hopper targets the window, not refill.
    let cover = crate::desktop::tests::test_window(99, area(hopper0.x - 10, hopper0.y, 200, 140));
    state.windows.push(cover);
    state = migrate_state(state);
    let mut covered_click = pointer_down_event(PRIMARY_POINTER_BUTTON, hopper0_center);
    if let DesktopEvent::PointerButton { target_window, .. } = &mut covered_click {
        *target_window = Some(99);
    }
    state = validated_event(state, covered_click);
    state = validated_event(
        state,
        pointer_up_event(PRIMARY_POINTER_BUTTON, hopper0_center),
    );
    assert_eq!(snapshot()[0].0, full_charge);
    state.windows.clear();
    state.focused_window = None;
    state = migrate_state(state);
    for _ in 0..20 {
        let _ = advance_motion(&mut state, 120_000);
        begin_motion_frame(&mut state);
        advance(&state, false);
        end_motion_frame(&mut state);
    }
    refresh_scene(&mut state);
    assert_eq!(motion_wake(), None);

    // Clicking directly on display 0's hopper refills only display 0 and wakes
    // the simulation back up.
    state = validated_event(
        state,
        pointer_down_event(PRIMARY_POINTER_BUTTON, hopper0_center),
    );
    state = validated_event(
        state,
        pointer_up_event(PRIMARY_POINTER_BUTTON, hopper0_center),
    );
    let refilled = snapshot();
    assert_eq!(refilled[0].0, 0, "clicked hopper resets to full charge");
    assert_eq!(refilled[0].1, 35, "hopper fill level returns to full");
    assert_ne!(refilled[0].3, settled[0].3, "hopper graphic repaints full");
    assert!(refilled[0].4, "clicked hopper becomes active again");
    assert_eq!(
        refilled[1].0, full_charge,
        "other display's hourglass stays untouched"
    );
    assert!(!refilled[1].4);
    assert!(motion_wake().is_some(), "refill wakes motion for pouring");

    let _ = advance_motion(&mut state, 160_000);
    refresh_scene(&mut state);
    let pouring = snapshot();
    assert!(
        pouring[0].0 > 0,
        "fresh sand pours immediately after refill"
    );
    assert_eq!(pouring[1].0, full_charge);

    // Without permission, pressing the hopper queues nothing.
    theme_access::grant_for_test(&mut state, &[]);
    state.pointer = hopper0_center;
    assert!(!press_hopper(&state));
    assert!(PENDING_REFILL.with(|slot| slot.borrow().is_none()));
    // Discard also clears any pending refill.
    grant(&mut state);
    refresh_scene(&mut state);
    state.pointer = hopper0_center;
    assert!(press_hopper(&state));
    discard();
    assert!(PENDING_REFILL.with(|slot| slot.borrow().is_none()));
}

fn guard() -> AppearanceGuard {
    guard_for(false)
}

fn guard_for(repository: bool) -> AppearanceGuard {
    shown_text::reset();
    retained_scene::reset_session();
    let base = if repository {
        AppearanceGuard::repository_theme("hourglass", |_| {})
    } else {
        AppearanceGuard::theme("hourglass", |_| {})
    };
    base.with_cleanup(|| {
        discard();
        retained_scene::reset_session();
        shown_text::reset();
        reset_portal_indicators();
        invalidate_scene_refresh_cache();
    })
}

fn grant(state: &mut DesktopState) {
    theme_access::grant_for_test(state, &[ReactToWindows]);
}

#[test]
fn only_granted_ordinary_extents_on_builtin_outputs_reach_the_bed() {
    let _guard = guard();
    let mut state = desk_state();
    let absent = || GLASS.with(|g| g.borrow().is_none());
    for operations in [&[][..], &[theme_access::Operation::ReadPointer]] {
        theme_access::grant_for_test(&mut state, operations);
        advance(&state, false);
        assert!(absent());
        let _ground = backgrounds::GridGround::enter(&state, Some(0));
        assert!(print_ground().is_none());
    }
    grant(&mut state);
    state.windows[0].rectangle = area(105, 103, 450, 140);
    state.windows[1].client_modal = true;
    assert_eq!(
        walls(&state, state.outputs[0]),
        Some(vec![window_extent(&state.windows[0])])
    );
    let windows = state.windows.clone();
    let cursor = state.pointer;
    advance(&state, false);
    assert!(!absent());
    assert_eq!(state.windows, windows);
    assert_eq!(state.pointer, cursor);
    {
        let _ground = backgrounds::GridGround::enter(&state, Some(0));
        assert!(print_ground().is_some());
    }
    state.power.preparing = true;
    advance(&state, false);
    assert!(absent());
    state.power.preparing = false;
    advance(&state, false);
    assert!(!absent());
    state.windows = vec![state.windows[0].clone(); MAX_WINDOWS + 1];
    advance(&state, false);
    assert!(absent());
    state.windows.clear();
    advance(&state, false);
    assert!(!absent());
    let mut settings = visual::current();
    settings.preferences.background = visual::Background::Solid { rgb: [11, 29, 49] };
    visual::adopt(settings);
    advance(&state, false);
    assert!(absent());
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
fn held_text_cannot_retain_grains_or_their_history_on_either_plane() {
    for mode in 0..12 {
        let _guard = guard_for(matches!(mode, 1..=3));
        let mut state = desk_state();
        state.windows.retain(|w| w.id == 1);
        state.windows[0].decoration = WindowDecoration::Server;
        state.windows[0].title = "Cinnabar".into();
        state.focused_window = Some(1);
        let mut state = migrate_state(state);
        grant(&mut state);
        refresh_scene(&mut state);
        let _ = advance_motion(&mut state, 135_000);
        retained_scene::reset_session();
        refresh_scene(&mut state);
        let mut trees = [None, None];
        let ids = state
            .background_rasters
            .iter()
            .map(|r| retained_scene::fnv1a_64(r.image.id.as_bytes()).max(1))
            .collect::<Vec<_>>();
        assert!(ids.len() > 4);
        inspect(&state, &mut trees, &ids, true);
        let title = shown_text::shown()
            .lines()
            .iter()
            .find(|line| &*line.text == "Cinnabar")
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
            9 => Arc::make_mut(state.theme_access.as_mut().unwrap()).identity[0] ^= 1,
            10 => {
                Arc::make_mut(state.theme_access.as_mut().unwrap()).preview_owner =
                    Some("a".repeat(32))
            }
            _ => update_generation_state(&mut state, |generation| {
                generation.lock = Some(Lock::default())
            }),
        }
        visual::adopt(settings);
        let old = state.clone();
        if mode == 4 {
            // The plane is an output of refresh, an input of composition.
            compose_desktop(&mut state, None);
        } else {
            refresh_scene(&mut state);
        }
        if mode != 4 {
            validate_migration(&old, &state).unwrap();
        }
        assert!(shown_text::holding());
        assert!(GLASS.with(|t| t.borrow().is_none()), "{mode}");
        assert!(state.background_rasters.is_empty(), "{mode}");
        assert_ne!(before, state.background_id);
        inspect(&state, &mut trees, &ids, false);
    }
}

#[test]
fn full_pictures_preserve_the_sand_but_restore_and_rollback_clear_it() {
    use crate::desktop::tests::{pipe_round, restore_state, PipeExchange};

    let _guard = guard();
    let mut exchange = PipeExchange::restored(desk_state());
    let poured = || {
        GLASS.with(|slot| {
            slot.borrow()
                .as_ref()
                .map_or(0, |c| c.cabinets[0].bed.issued)
        })
    };
    let pour = |state: &mut DesktopState| {
        grant(state);
        refresh_scene(state);
        let _ = advance_motion(state, 135_000);
        refresh_scene(state);
        let count = poured();
        assert!(count > 0);
        // The broker can ask for complete pictures while a pour is in
        // progress. Neither request changes the physical supports.
        state.appearance.gpu_scene.retained_scene = None;
        state.appearance.gpu_scene.capture_retained_scene = None;
        refresh_scene(state);
        assert_eq!(count, poured());
    };
    pipe_round(&mut exchange, DesktopChanges::default(), pour);
    assert!(poured() > 0);
    assert!(matches!(
        complete_request(&mut exchange.held, WireRequest::DiscardAnswer).unwrap(),
        Completed::Discarded
    ));
    assert_eq!(poured(), 0, "discard the rejected geometry");

    let mut state = migrate_state(desk_state());
    pour(&mut state);
    let _ = restore_state(state);
    assert_eq!(poured(), 0, "a new session starts with a full hopper");
}

// A repeated one-pixel image spends placement slots without filling the
// byte budget. Verify both retained trees through a change in each direction.
fn check_background_slots(mut state: DesktopState) {
    let pixels = desktop_background_rgba();
    let tile = RasterSceneElement {
        rectangle: SceneRect::from_logical(area(1, 1, 1, 1)),
        solid_elements_before: 0,
        pointer_opaque: false,
        image: Arc::new(RasterImage {
            id: raster_image_identity(1, 1, &pixels),
            width: 1,
            height: 1,
            pixels: Arc::from(pixels),
        }),
    };
    let limit = retained_scene::MAX_BACKGROUND_RASTERS;
    state.background_rasters.clear();
    append(&mut state);
    let ids = state
        .background_rasters
        .iter()
        .map(|r| retained_scene::fnv1a_64(r.image.id.as_bytes()).max(1))
        .collect::<Vec<_>>();
    assert!(ids.len() > 4 && ids.len() < limit);
    let room = limit - ids.len();
    let tile_id = retained_scene::fnv1a_64(tile.image.id.as_bytes()).max(1);
    assert!(!ids.contains(&tile_id));

    let mut trees = [None, None];
    retained_scene::reset_session();
    state.appearance.gpu_scene.retained_scene = None;
    state.appearance.gpu_scene.capture_retained_scene = None;
    for occupied in [room, room + 1, room] {
        let fits = occupied == room;
        state.background_rasters = vec![tile.clone(); occupied];
        append(&mut state);
        let layers = &state.background_rasters;
        assert_eq!(layers.len(), if fits { limit } else { occupied });
        assert!(layers[..occupied].iter().all(|r| *r == tile));
        state.background_id = composition_identity(&state.background, layers);
        retained_scene::emit_desktop_scenes(&mut state, &[], &[], &[]);
        inspect(&state, &mut trees, &ids, fits);
        for tree in trees.iter().flatten() {
            let kept = tree.nodes().values().filter(|node| {
                matches!(&node.kind, NodeKind::Image {resource_id, ..} if resource_id.0 == tile_id)
            }).count();
            assert_eq!(kept, occupied);
        }
    }
}

#[test]
fn two_outputs_validate_fractional_native_tiles_and_settle_without_wakes() {
    let _guard = guard();
    let mut state = desk_state();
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
    for elapsed in [0, 90_000, 125_000] {
        let before = state.clone();
        let _ = advance_motion(&mut state, elapsed);
        refresh_scene(&mut state);
        validate_migration(&before, &state).unwrap();
        assert!(motion_wake().is_some());
        assert_eq!(
            state
                .background_rasters
                .iter()
                .filter(|r| r.image.width == 192 && r.image.height == 160)
                .count(),
            2
        );
        assert!(state.background_rasters.iter().all(|r| !r.pointer_opaque));
    }
    check_background_slots(state.clone());
    // Advance the same cabinets with the manual clock, keeping the
    // expensive protocol round trips for the beginning and end.
    for _ in 0..135 {
        let _ = advance_motion(&mut state, 120_000);
        begin_motion_frame(&mut state);
        advance(&state, false);
        end_motion_frame(&mut state);
    }
    let before = state.clone();
    refresh_scene(&mut state);
    validate_migration(&before, &state).unwrap();
    assert_eq!(motion_wake(), None);
    let id = state.background_id;
    let images = state.background_rasters.clone();
    let _ = advance_motion(&mut state, 90_000_000);
    refresh_scene(&mut state);
    assert_eq!(id, state.background_id);
    assert_eq!(motion_wake(), None);
    assert!(
        images.len() > 8
            && images
                .iter()
                .zip(&state.background_rasters)
                .all(|(a, b)| Arc::ptr_eq(&a.image, &b.image))
    );
    let held = HeldComposition::of(&state);
    theme_access::grant_for_test(&mut state, &[]);
    refresh_scene_for_request(&mut state, held);
    assert!(state.background_rasters.is_empty());
    assert!(GLASS.with(|held| held.borrow().is_none()));
}

#[test]
fn two_cabinets_bound_cold_and_moving_art_and_reuse_the_settled_layers() {
    use seeddesk_core::clock::{measurement_cpu, CpuClock};
    let cpu = || measurement_cpu(CpuClock::Thread).unwrap_or_default();
    let s = spec();
    let start = cpu();
    let mut pair = [(-1920, 125), (0, 200)].map(|(x, scale_percent)| {
        let grid = OutputGrid {
            output: area(x, 0, 1920, 1080),
            scale_percent,
        };
        Cabinet::new("Glass", grid, grid.output, s, 0)
    });
    let cold = cpu().saturating_sub(start);
    let mut bytes = 0;
    for c in &mut pair {
        let wash = &c.frame.last().unwrap().image;
        assert!(
            wash.width <= 256
                && wash.height <= 256
                && wash.pixels.as_chunks::<4>().0.iter().all(|p| p[3] == 255)
        );
        bytes += c.frame.iter().map(|r| r.image.pixels.len()).sum::<usize>();
        let full = c.hopper.image.clone();
        bytes += full.pixels.len();
        let shelf = vec![area(c.grid.output.x, 500, 1920, 240)];
        for n in 0..=140 {
            c.advance(n * 100_000, shelf.clone());
        }
        assert!(!c.bed.active);
        assert_eq!(paint::level(&c.bed), 0);
        assert_ne!(c.hopper.image.id, full.id);
        let empty = c.hopper.image.clone();
        c.advance(14_000_000, vec![]);
        assert!(Arc::ptr_eq(&empty, &c.hopper.image));
    }
    let mut elapsed = std::time::Duration::ZERO;
    let mut peak = elapsed;
    let mut changed = 0;
    let mut total = 0;
    let mut tiles = 0;
    for n in 1..=192 {
        let mut fresh = 0;
        let mut held = 0;
        let mut count = 0;
        let mut frame = std::time::Duration::ZERO;
        for c in &mut pair {
            let old = c.sand.images.clone();
            let start = cpu();
            c.advance(14_000_000 + n * 1_000_000 / 165, vec![]);
            frame += cpu().saturating_sub(start);
            assert!(!c.sand.images.is_empty());
            for r in &c.sand.images {
                held += r.image.pixels.len();
                if !old.iter().any(|o| Arc::ptr_eq(&r.image, &o.image)) {
                    fresh += r.image.pixels.len();
                }
            }
            count += c.sand.images.len();
        }
        elapsed += frame;
        peak = peak.max(frame);
        changed = changed.max(fresh);
        total = total.max(held);
        tiles = tiles.max(count);
    }
    assert!(total <= 8 * 1024 * 1024 && changed > 0 && tiles < MAX_RASTER_SCENE_ELEMENTS - 8);
    for c in &mut pair {
        for n in 0..40 {
            c.bed.advance(16_000_000 + n * 100_000, vec![]);
        }
        assert!(!c.bed.active);
        c.sand.update(c.grid, &c.bed);
    }
    let start = cpu();
    for c in &mut pair {
        c.advance(91_000_000, vec![]);
    }
    let idle = cpu().saturating_sub(start);
    eprintln!("Hourglass two 1920x1080 outputs, 125% + 200%, thread CPU cold {cold:?}, release at 165 Hz mean {:?}, peak {peak:?}, idle {idle:?}. Cabinets {bytes} bytes, sand peak {total} bytes in up to {tiles} tiles, changed peak {changed} bytes",elapsed/192);
}
