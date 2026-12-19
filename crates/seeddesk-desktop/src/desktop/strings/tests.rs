use super::*;
use crate::desktop::tests::{
    attach_portal_monitor_share, desk_state, rehome_displays, AppearanceGuard,
};
use seeddesk_core::desktop_protocol::{validate_migration, DesktopDragId};
use seeddesk_scene::{decode_batch, NodeKind, SceneBudget, SceneTree};
use theme_access::Operation::ReactToWindows;

fn spec() -> Strings {
    theme::named("soundboard").unwrap().strings.unwrap()
}

fn sample(x: f32, fraction: f32) -> Option<Pick> {
    Some(Pick { x, fraction })
}

#[test]
fn sparse_sweeps_catch_relax_and_release_in_order() {
    let spec = spec();
    let mut bank = Bank::default();
    assert!(bank.sweep(&spec, 0, sample(FIRST - 10., 0.5)).is_empty());
    assert!(bank
        .sweep(&spec, 20_000, sample(FIRST + 12., 0.5))
        .is_empty());
    let bent = bank.shape(0, FIRST, 20_000);
    assert_eq!(bent.offset(0.), 0.);
    assert_eq!(bent.offset(1.), 0.);
    assert_eq!(bent.offset(0.5), 12.);
    assert!(bank
        .sweep(&spec, 40_000, sample(FIRST - 10., 0.5))
        .is_empty());
    assert_eq!(bank.shape(0, FIRST, 40_000), Shape::Still);
    let names = |v: Vec<Pluck>| v.iter().map(Pluck::name).collect::<Vec<_>>();
    let right = bank.sweep(&spec, 140_000, sample(FIRST + 140., 0.5));
    assert_eq!(names(right), ["string_1_d", "string_2_d"]);
    let left = bank.sweep(&spec, 240_000, sample(FIRST - 30., 0.5));
    assert_eq!(names(left), ["string_2_d", "string_1_d"]);
    assert!(bank.active());
    bank.sweep(&spec, 10_000_000, None);
    assert!(!bank.active());
    // Fast sweeps across multiple strings, zero-gap motion events, and strokes
    // after a pause all pluck in crossing order.
    for (dx, dt) in [(230., 120_000), (130., 1000), (130., 300_000), (130., 0)] {
        bank.release_pick();
        bank.sweep(&spec, 0, sample(FIRST - 10., 0.5));
        let plucks = bank.sweep(&spec, dt, sample(FIRST + dx, 0.5));
        assert!(
            names(plucks).starts_with(&["string_1_d", "string_2_d"]),
            "dx={dx} dt={dt}"
        );
    }
    // A full-width fast strum from well outside the outer strings catches every wire.
    bank.release_pick();
    assert!(bank.sweep(&spec, 0, sample(FIRST - 140., 0.5)).is_empty());
    assert_eq!(
        names(bank.sweep(&spec, 16_000, sample(LAST + 140., 0.5))),
        [
            "string_1_d",
            "string_2_d",
            "string_3_d",
            "string_4_d",
            "string_5_d",
            "string_6_d",
            "string_7_d",
        ]
    );
    // Stationary wake redraws between mouse packets must not disturb the sweep.
    assert!(bank
        .sweep(&spec, 22_000, sample(LAST + 140., 0.5))
        .is_empty());
    assert!(bank
        .sweep(&spec, 28_000, sample(LAST + 140., 0.5))
        .is_empty());
    assert_eq!(
        names(bank.sweep(&spec, 29_000, sample(FIRST - 140., 0.5))),
        [
            "string_7_d",
            "string_6_d",
            "string_5_d",
            "string_4_d",
            "string_3_d",
            "string_2_d",
            "string_1_d",
        ]
    );
    // Diagonal entry and exit across the middle 80% still pluck, while crossings
    // outside the middle 80% and backward timestamps stay silent.
    bank.release_pick();
    bank.sweep(&spec, 0, sample(FIRST - 20., 0.02));
    assert_eq!(
        names(bank.sweep(&spec, 20_000, sample(FIRST + 30., 0.22))),
        ["string_1_a"]
    );
    bank.release_pick();
    bank.sweep(&spec, 0, sample(FIRST - 10., 0.85));
    assert!(bank
        .sweep(&spec, 10_000, sample(FIRST + 12., 0.85))
        .is_empty());
    assert_eq!(
        names(bank.sweep(&spec, 20_000, sample(FIRST + 30., 0.92))),
        ["string_1_a"]
    );
    // Sliding vertically off the active 80% before reaching release relaxes silently.
    bank.release_pick();
    bank.sweep(&spec, 0, sample(FIRST - 10., 0.85));
    assert!(bank
        .sweep(&spec, 10_000, sample(FIRST + 12., 0.85))
        .is_empty());
    assert!(bank
        .sweep(&spec, 20_000, sample(FIRST + 12., 0.95))
        .is_empty());
    assert_eq!(bank.shape(0, FIRST, 20_000), Shape::Still);
    for (t0, t1, fraction) in [
        (0, 100_000, 0.96),
        (0, 100_000, 0.04),
        (50_000, 40_000, 0.5),
    ] {
        bank.release_pick();
        bank.sweep(&spec, t0, sample(FIRST - 10., fraction));
        assert!(bank
            .sweep(&spec, t1, sample(FIRST + 110., fraction))
            .is_empty());
    }
}

#[test]
fn a_stationary_bend_sleeps_and_resumes_at_the_new_attack() {
    let spec = spec();
    for (stationary_refresh, release_x) in [
        (false, FIRST + 22.),
        (true, FIRST + 22.),
        (false, FIRST + 54.),
        (true, FIRST + 54.),
    ] {
        let mut bank = Bank::default();
        bank.sweep(&spec, 0, sample(FIRST - 10., 0.5));
        let held = sample(FIRST + 12., 0.5);
        bank.sweep(&spec, 20_000, held);
        if stationary_refresh {
            assert!(bank.sweep(&spec, 1_020_000, held).is_empty());
        }
        assert_eq!(bank.shape(0, FIRST, 1_020_000).offset(0.5), 12.);
        assert!(!bank.active());
        let notes = bank.sweep(&spec, 1_040_000, sample(release_x, 0.5));
        assert_eq!(notes.len(), 1);
        assert_eq!(notes[0].name(), "string_1_d");
        let Shape::Ring { energy, .. } = bank.shape(0, FIRST, 1_040_000) else {
            panic!("The attack must begin on resuming the drag");
        };
        assert_eq!(energy, 1.);
    }
}

#[test]
fn a_retuned_gut_instrument_and_each_bronze_pluck_share_visual_and_audible_modes() {
    use theme::sounds::Sound;
    let spec = spec();
    let gut = Strings {
        tuning: vec![76, 40, 68],
        material: Material::Gut,
        damping: 9,
        gain: 16,
        ..spec.clone()
    };
    let play = |instrument: &Strings, fraction| {
        let mut bank = Bank::default();
        bank.sweep(instrument, 0, sample(FIRST - 20., fraction));
        let notes = bank.sweep(instrument, 50_000, sample(FIRST + BEND, fraction));
        let Sound::Synthesized(synth) = notes[0].sound(instrument.gain) else {
            panic!()
        };
        (
            synth,
            bank.shape(0, FIRST, 55_000),
            bank.shape(0, FIRST, 1_350_000),
        )
    };
    let (edge, sharp, _) = play(&spec, 0.125);
    let (middle, soft, tail) = play(&spec, 0.5);
    assert!(edge.notes.len() > middle.notes.len());
    assert_eq!(edge.notes[0].hertz, middle.notes[0].hertz);
    assert!(sharp.offset(0.125) > soft.offset(0.125));
    assert!(sharp.offset(0.5) < soft.offset(0.5));
    let (short, changed, silence) = play(&gut, 0.125);
    assert!(short.notes[0].hertz > edge.notes[0].hertz * 4.);
    assert!(short.milliseconds < edge.milliseconds);
    assert_ne!(changed, sharp);
    assert_eq!(silence, Shape::Still);
    assert_ne!(tail, Shape::Still);
    let mut bronze = gut.clone();
    bronze.material = Material::Bronze;
    let (bright, _, _) = play(&bronze, 0.125);
    assert!(short.notes[5].hertz < bright.notes[5].hertz);
    assert!(short.notes[5].duration_ms < bright.notes[5].duration_ms);
    let mut names = std::collections::HashSet::new();
    for wire in 0..spec.tuning.len() {
        for eighth in 1..=4 {
            let p = eighth as f32 / 8.;
            let note = Pluck::new(&spec, wire, p);
            assert!(names.insert(note.name()));
            let sound = note.sound(spec.gain);
            assert_eq!(sound, Pluck::new(&spec, wire, 1. - p).sound(spec.gain));
            let rendered = sound.render().unwrap().unwrap();
            let peak = rendered
                .samples
                .iter()
                .map(|s| s.unsigned_abs())
                .max()
                .unwrap();
            assert!((4500..=4590).contains(&peak));
            if let Some(dir) = std::env::var_os("SEEDDESK_APP_FRAME_DIR") {
                let dir = std::path::PathBuf::from(dir).join("soundboard");
                std::fs::create_dir_all(&dir).unwrap();
                let file = dir.join(format!("{}.wav", note.name()));
                let mut out = seeddesk_atomic_file::Replacing::create(file).unwrap();
                rendered
                    .write_wav(std::io::BufWriter::new(&mut out))
                    .unwrap();
                out.commit().unwrap();
            }
        }
    }
}

fn guard() -> AppearanceGuard {
    guard_for(false)
}

fn guard_for(repository: bool) -> AppearanceGuard {
    shown_text::reset();
    retained_scene::reset_session();
    let base = if repository {
        AppearanceGuard::repository_theme("soundboard", |_| {})
    } else {
        AppearanceGuard::theme("soundboard", |_| {})
    };
    base.with_cleanup(|| {
        INSTRUMENT.with(|held| held.borrow_mut().take());
        PENDING.with(|slot| slot.borrow_mut().take());
        shown_text::reset();
        retained_scene::reset_session();
        reset_portal_indicators();
        invalidate_scene_refresh_cache();
    })
}

fn player() -> DesktopState {
    let mut state = desk_state();
    state.windows.retain(|w| w.id == 1);
    state.windows[0].decoration = WindowDecoration::Server;
    state.windows[0].title = "Concert".into();
    state.focused_window = Some(1);
    state.windows[0].rectangle = Rect {
        x: 410,
        y: 275,
        width: 400,
        height: 300,
    };
    let mut state = migrate_state(state);
    theme_access::grant_for_test(&mut state, &[ReactToWindows]);
    state
}

fn start(state: &mut DesktopState, window: u64, drag: u64) {
    update_generation_state(state, |g| {
        g.drag = Some(WindowDrag {
            window,
            drag_id: Some(DesktopDragId(drag)),
            button: PRIMARY_POINTER_BUTTON,
            offset_x: 0.,
            offset_y: 0.,
        })
    });
}

fn notes() -> Vec<&'static str> {
    crate::sound::played()
        .into_iter()
        .filter(|s| s.starts_with("string_"))
        .collect()
}

fn step_clock(
    clock: &seeddesk_core::clock::harness::HarnessClock,
    state: &mut DesktopState,
    elapsed: u64,
) {
    clock.advance(std::time::Duration::from_micros(elapsed));
    let _ = advance_motion(state, elapsed);
}

#[test]
fn the_instrument_requests_frames_only_while_a_wire_rings() {
    seeddesk_test_seal::seal_test!();
    let dir = tempfile::tempdir().unwrap();
    let clock = seeddesk_core::clock::harness::HarnessClock::install(dir.path());
    // The global wake also covers independent desktop transitions.
    let _guard = guard();
    let mut state = player();
    start(&mut state, 1, 4);
    for (elapsed, x, release, ringing) in [
        (0, 410, false, false),
        (25_000, 450, false, false),
        (1_000_000, 450, false, false),
        (20_000, 475, true, true),
        (250_000, 475, false, true),
        (3_000_000, 475, false, false),
    ] {
        step_clock(clock, &mut state, elapsed);
        state.windows[0].rectangle.x = x;
        assert_eq!(advance(&state, false).len(), usize::from(release));
        assert_eq!(
            INSTRUMENT.with(|held| held.borrow().as_ref().unwrap().next_frame()),
            ringing.then(visual::motion::frame_micros),
            "after {elapsed} us"
        );
    }
}

#[test]
fn fast_drags_without_motion_wakes_and_across_outer_edges_pluck_all_strings() {
    seeddesk_test_seal::seal_test!();
    let dir = tempfile::tempdir().unwrap();
    let clock = seeddesk_core::clock::harness::HarnessClock::install(dir.path());
    let _guard = guard();
    let mut state = player();
    // Start well left of the first string's old 65-unit margin.
    state.windows[0].rectangle.x = 120;
    let baseline = notes().len();
    start(&mut state, 1, 4);
    refresh_scene(&mut state);
    assert_eq!(notes().len(), baseline);
    // Move fast across all seven strings without calling advance_motion(),
    // matching real PointerMotion events arriving while motion_clock() is still.
    for (dt, x) in [(0, 620), (8_000, 1040), (8_000, 1520)] {
        clock.advance(std::time::Duration::from_micros(dt));
        state.windows[0].rectangle.x = x;
        refresh_scene(&mut state);
    }
    assert_eq!(
        notes()[baseline..],
        [
            "string_1_d",
            "string_2_d",
            "string_3_d",
            "string_4_d",
            "string_5_d",
            "string_6_d",
            "string_7_d",
        ]
    );
    // Pause past the old 180 ms rest limit, absorb a stationary redraw, then
    // strum rapidly back across all seven strings in two coarse steps.
    clock.advance(std::time::Duration::from_micros(300_000));
    refresh_scene(&mut state);
    clock.advance(std::time::Duration::from_micros(1_000));
    state.windows[0].rectangle.x = 760;
    refresh_scene(&mut state);
    clock.advance(std::time::Duration::from_micros(8_000));
    state.windows[0].rectangle.x = 120;
    refresh_scene(&mut state);
    assert_eq!(
        notes()[baseline + 7..],
        [
            "string_7_d",
            "string_6_d",
            "string_5_d",
            "string_4_d",
            "string_3_d",
            "string_2_d",
            "string_1_d",
        ]
    );
}

#[test]
fn only_a_continuous_visible_ordinary_drag_plays_after_publication() {
    seeddesk_test_seal::seal_test!();
    let dir = tempfile::tempdir().unwrap();
    let clock = seeddesk_core::clock::harness::HarnessClock::install(dir.path());
    let _guard = guard();
    let mut state = player();
    let baseline = notes().len();
    start(&mut state, 1, 4);
    refresh_scene(&mut state);
    let base = state.background_id;
    step_clock(clock, &mut state, 25_000);
    state.windows[0].rectangle.x += 40;
    refresh_scene(&mut state);
    assert_ne!(base, state.background_id);
    assert_eq!(baseline, notes().len());
    step_clock(clock, &mut state, 20_000);
    state.windows[0].rectangle.x += 25;
    let before = state.clone();
    refresh_scene(&mut state);
    validate_migration(&before, &state).unwrap();
    assert_eq!(notes()[baseline..], ["string_1_d"]);
    assert!(motion_wake().is_some());
    update_generation_state(&mut state, |g| g.drag = None);
    refresh_scene(&mut state);
    assert!(INSTRUMENT.with(|held| held.borrow().as_ref().unwrap().boards[0].bank.active()));
    step_clock(clock, &mut state, 90_000_000);
    refresh_scene(&mut state);
    assert_eq!(base, state.background_id);
    assert!(INSTRUMENT.with(|held| !held.borrow().as_ref().unwrap().boards[0].bank.active()));
    for mode in 0..13 {
        let mut state = player();
        let prior = notes().len();
        if mode != 0 {
            start(&mut state, 1, 7);
        }
        let mut other = state.windows[0].clone();
        other.id = 8;
        other.rectangle.x = 0;
        if matches!(mode, 5..=7) {
            state.windows.push(other.clone());
        }
        if mode == 7 {
            state.windows[1].rectangle.x = 725;
        }
        assert!(advance(&state, false).is_empty());
        step_clock(clock, &mut state, 40_000);
        state.windows[0].rectangle.x += 85;
        match mode {
            0 => (),
            1 => {
                state.windows[0].id = 9;
                start(&mut state, 9, 7);
            }
            2 => start(&mut state, 1, 9),
            3 => state.windows[0].rectangle.width += 1,
            4 => state.windows.push(other),
            5 => {
                state.windows.pop();
            }
            6 => state.windows.reverse(),
            7 => (),
            8 => state.windows[0].client_modal = true,
            9 => state.windows[0].presentation.pointer_input = WindowPointerInput::Desktop,
            10 => update_generation_state(&mut state, |g| g.drag = None),
            11 => forget_contact(),
            _ => theme_access::grant_for_test(
                &mut state,
                &[ReactToWindows, theme_access::Operation::LinkControls],
            ),
        }
        assert!(advance(&state, false).is_empty(), "{mode}");
        assert_eq!(notes().len(), prior);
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
        .find(|line| &*line.text == "Concert")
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
fn private_and_revoked_compositions_drop_the_bank_on_both_planes_even_under_held_text() {
    seeddesk_test_seal::seal_test!();
    let dir = tempfile::tempdir().unwrap();
    let clock = seeddesk_core::clock::harness::HarnessClock::install(dir.path());
    for mode in 0..11 {
        let _guard = guard_for(matches!(mode, 1..=3));
        let mut state = player();
        retained_scene::reset_session();
        refresh_scene(&mut state);
        let mut trees = [None, None];
        let ids = state
            .background_rasters
            .iter()
            .map(|r| retained_scene::fnv1a_64(r.image.id.as_bytes()).max(1))
            .collect::<Vec<_>>();
        assert_eq!(ids.len(), 11);
        check_both_planes(&state, &mut trees, &ids, true);
        hold_title(&mut state);
        let before = state.background_id;
        let prior = notes();
        state.windows[0].title = "Changed".into();
        start(&mut state, 1, 3);
        step_clock(clock, &mut state, 20_000);
        refresh_scene(&mut state);
        step_clock(clock, &mut state, 40_000);
        state.windows[0].rectangle.x += 85;
        refresh_scene(&mut state);
        assert_eq!(state.background_id, before);
        assert_eq!(notes(), prior);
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
            _ => {
                shown_text::before_button(&mut state, PRIMARY_POINTER_BUTTON, false, None);
                refresh_scene(&mut state);
                assert_eq!(notes(), prior);
                continue;
            }
        }
        visual::adopt(settings);
        if mode == 4 {
            compose_desktop(&mut state, None);
        } else {
            refresh_scene(&mut state);
        }
        assert!(shown_text::holding());
        assert!(INSTRUMENT.with(|held| held.borrow().is_none()), "{mode}");
        assert!(state.background_rasters.is_empty(), "{mode}");
        assert_ne!(before, state.background_id);
        check_both_planes(&state, &mut trees, &ids, false);
        assert_eq!(notes(), prior);
        shown_text::before_button(&mut state, PRIMARY_POINTER_BUTTON, false, None);
        refresh_scene(&mut state);
        assert_eq!(notes(), prior);
    }
}

#[test]
fn absent_or_replaced_authority_personal_wallpaper_and_exhausted_budget_stay_silent() {
    seeddesk_test_seal::seal_test!();
    let dir = tempfile::tempdir().unwrap();
    let clock = seeddesk_core::clock::harness::HarnessClock::install(dir.path());
    let _guard = guard();
    let mut state = player();
    let prior = notes();
    for permissions in [&[][..], &[theme_access::Operation::ReadPointer]] {
        theme_access::grant_for_test(&mut state, permissions);
        assert!(advance(&state, false).is_empty());
        assert!(INSTRUMENT.with(|held| held.borrow().is_none()));
    }
    theme_access::grant_for_test(&mut state, &[ReactToWindows]);
    Arc::make_mut(state.theme_access.as_mut().unwrap()).preview_owner = Some("b".repeat(32));
    assert!(advance(&state, false).is_empty());
    assert!(INSTRUMENT.with(|held| held.borrow().is_none()));
    theme_access::grant_for_test(&mut state, &[ReactToWindows]);
    for mode in 0..5 {
        let mut settings = visual::current();
        settings.preferences.event_sounds = mode != 0;
        visual::adopt(settings);
        let mut state = player();
        start(&mut state, 1, 7);
        let n = advance(&state, false);
        assert!(n.is_empty());
        append(&mut state, n);
        step_clock(clock, &mut state, 40_000);
        state.windows[0].rectangle.x += 85;
        if mode == 2 {
            theme_access::grant_for_test(&mut state, &[]);
        }
        if mode == 3 {
            state.power.preparing = true;
        }
        let n = advance(&state, mode == 4);
        assert_eq!(n.len(), usize::from(mode < 2));
        if mode == 1 {
            state.background_rasters =
                vec![state.background_rasters[0].clone(); MAX_RASTER_SCENE_ELEMENTS - 1];
        } else {
            state.background_rasters.clear();
        }
        append(&mut state, n);
        if mode == 1 {
            assert!(INSTRUMENT.with(|held| held.borrow().is_none()));
        }
        assert_eq!(notes(), prior);
    }
    let mut settings = visual::current();
    settings.preferences.background = visual::Background::Solid { rgb: [2, 4, 6] };
    visual::adopt(settings);
    advance(&state, false);
    assert!(INSTRUMENT.with(|held| held.borrow().is_none()));
}

#[test]
fn attack_limits_discard_excess_without_scheduling_later_notes() {
    seeddesk_test_seal::seal_test!();
    let dir = tempfile::tempdir().unwrap();
    let clock = seeddesk_core::clock::harness::HarnessClock::install(dir.path());
    let _guard = guard();
    let mut state = player();
    let before = notes().len();
    let spec = spec();
    for frame in 0..4 {
        step_clock(clock, &mut state, 40_000);
        assert!(advance(&state, false).is_empty());
        state.background_rasters.clear();
        let chord = (0..10)
            .map(|i| Pluck::new(&spec, i % spec.tuning.len(), 0.5))
            .collect();
        append(&mut state, chord);
        assert_eq!(
            notes().len() - before,
            ((frame + 1) * MAX_FRAME_ATTACKS).min(MAX_ATTACKS_PER_SECOND)
        );
    }
    step_clock(clock, &mut state, 1_000_000);
    state.background_rasters.clear();
    let silent = advance(&state, false);
    append(&mut state, silent);
    assert_eq!(notes().len() - before, MAX_ATTACKS_PER_SECOND);
    state.background_rasters.clear();
    append(&mut state, vec![Pluck::new(&spec, 0, 0.5)]);
    assert_eq!(notes().len() - before, MAX_ATTACKS_PER_SECOND + 1);
}

#[test]
fn fractional_native_layers_validate_and_never_send_empty_images() {
    seeddesk_test_seal::seal_test!();
    let dir = tempfile::tempdir().unwrap();
    let clock = seeddesk_core::clock::harness::HarnessClock::install(dir.path());
    let _guard = guard();
    let mut state = player();
    state.outputs.push(Rect {
        x: -1280,
        y: -43,
        width: 1280,
        height: 720,
    });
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
    theme_access::grant_for_test(&mut state, &[ReactToWindows]);
    start(&mut state, 1, 25);
    for (x, us) in [
        (410, 1),
        (450, 30_000),
        (480, 25_000),
        (510, 50_000),
        (510, 10_000_000),
    ] {
        state.windows[0].rectangle.x = x;
        step_clock(clock, &mut state, us);
        let before = state.clone();
        refresh_scene(&mut state);
        validate_migration(&before, &state).unwrap();
        assert_eq!(state.background_rasters.len(), 22);
        for layer in &state.background_rasters {
            assert!(!layer.pointer_opaque);
            let pixels = layer.image.pixels.as_chunks::<4>().0;
            assert!(pixels.iter().any(|px| px[3] != 0));
            assert!(pixels.iter().all(|px| px[..3].iter().all(|c| *c <= px[3])));
        }
    }
}

#[test]
fn four_voices_repaint_only_native_strips_then_sleep() {
    use seeddesk_core::clock::{measurement_cpu, CpuClock};
    let cpu = || measurement_cpu(CpuClock::Thread).unwrap_or_default();
    let spec = spec();
    let grid = OutputGrid {
        output: Rect {
            x: 0,
            y: 0,
            width: 2560,
            height: 1440,
        },
        scale_percent: 100,
    };
    let start = cpu();
    let mut board = Board::new(grid, &spec);
    board.advance(&spec, 0, sample(FIRST - 20., 0.5));
    let cold = cpu().saturating_sub(start);
    let still = board
        .wood
        .iter()
        .map(|r| r.image.pixels.len())
        .sum::<usize>();
    for bridge in &board.wood[..2] {
        let width = bridge.image.width as usize * 4;
        let rows = bridge.image.pixels.chunks_exact(width);
        assert!(rows.clone().next().unwrap().iter().all(|c| *c == 0));
        assert!(rows.last().unwrap().iter().all(|c| *c == 0));
    }
    let wood = board.wood[0].image.clone();
    for i in 0..5 {
        let x = resonance::position(spec.tuning.len(), i);
        assert_eq!(
            board
                .advance(&spec, (i + 1) as u64 * 60_000, sample(x + 23., 0.5))
                .len(),
            1
        );
    }
    let start = cpu();
    let mut largest = 0;
    for i in 1..=64 {
        board.advance(&spec, 300_000 + i * 1_000_000 / 165, None);
        let moving = board.wires.iter().filter(|(s, _)| *s != Shape::Still);
        assert_eq!(moving.clone().count(), 4);
        largest = largest.max(moving.map(|(_, r)| r.image.pixels.len()).sum::<usize>());
        assert!(Arc::ptr_eq(&wood, &board.wood[0].image));
    }
    let moving = cpu().saturating_sub(start) / 64;
    assert!(largest < 3 * 1024 * 1024);
    assert!(still < 6 * 1024 * 1024);
    board.advance(&spec, 10_000_000, None);
    assert!(!board.bank.active());
    let layers = board
        .wires
        .iter()
        .map(|(_, r)| r.image.clone())
        .collect::<Vec<_>>();
    let start = cpu();
    for i in 0..64 {
        board.advance(&spec, 10_000_000 + i * 20_000, None);
    }
    let idle = cpu().saturating_sub(start) / 64;
    assert!(board
        .wires
        .iter()
        .zip(layers)
        .all(|((_, r), image)| Arc::ptr_eq(&image, &r.image)));
    eprintln!("strings 2560x1440 at 165 Hz, cold {cold:?}, four moving strips mean {moving:?}, idle mean {idle:?}, largest moving {largest} bytes, cached cabinet {still} bytes");
}

#[test]
fn pending_wood_cannot_replay_a_contact_or_survive_a_change_of_authority() {
    seeddesk_test_seal::seal_test!();
    let dir = tempfile::tempdir().unwrap();
    let clock = seeddesk_core::clock::harness::HarnessClock::install(dir.path());
    {
        let _guard = guard();
        let state = player();
        let mut delivery = None;
        assert!(advance_with(&state, false, |_, _, send| {
            delivery = Some(send);
            true
        })
        .is_empty());
        assert!(backgrounds_preparing(false));
        drop(delivery);
        assert!(advance_with(&state, false, |_, _, _| panic!("immediate retry")).is_empty());
        assert!(!backgrounds_preparing(false));
    }
    for mode in 0..6 {
        let _guard = guard();
        let mut state = player();
        start(&mut state, 1, 5);
        let before = notes();
        let mut work = None;
        let n = advance_with(&state, false, |grids, spec, send| {
            work = Some((grids, spec, send));
            true
        });
        append(&mut state, n);
        assert!(state.background_rasters.is_empty());
        assert!(backgrounds_preparing(false));
        assert!(!backgrounds_preparing(true));
        let (grids, spec, send) = work.unwrap();
        let prior = state.clone();
        state.windows[0].rectangle.x += 85;
        step_clock(clock, &mut state, 40_000);
        let settings = visual::current();
        match mode {
            0 | 1 => (),
            2 => theme_access::grant_for_test(&mut state, &[]),
            3 => state.displays[0].name.push_str(" replaced"),
            4 => theme_access::grant_for_test(
                &mut state,
                &[ReactToWindows, theme_access::Operation::LinkControls],
            ),
            _ => {
                let mut changed = settings.clone();
                changed.preferences.theme = theme::ThemeName::new("original").unwrap();
                visual::adopt(changed);
            }
        }
        let n = advance_with(&state, mode == 1, |_, _, _| panic!("second worker"));
        append(&mut state, n);
        assert!(state.background_rasters.is_empty());
        // A renamed output or a new grant needs another cabinet.
        // A private, revoked or unrelated frame needs none.
        let waiting = matches!(mode, 0 | 3 | 4);
        assert_eq!(backgrounds_preparing(false), waiting);
        assert!(send.send(cabinets(grids, &spec)).is_ok());
        assert_eq!(backgrounds_preparing(false), waiting);
        if mode != 0 {
            state = prior;
            visual::adopt(settings);
        }
        let mut replaced = false;
        let n = advance_with(&state, false, |_, _, _| {
            replaced = true;
            false
        });
        assert_eq!(replaced, mode != 0);
        assert!(n.is_empty());
        append(&mut state, n);
        assert_eq!(state.background_rasters.is_empty(), mode != 0);
        assert!(PENDING.with(|p| p.borrow().is_none()));
        assert!(!backgrounds_preparing(false));
        assert_eq!(notes(), before);
        if mode == 0 {
            step_clock(clock, &mut state, 40_000);
            state.windows[0].rectangle.x -= 85;
            // Back at the original position, the wire is still bent
            // left by 14 design units. Continue past the 21-unit slip.
            assert!(advance(&state, false).is_empty());
            step_clock(clock, &mut state, 20_000);
            state.windows[0].rectangle.x -= 20;
            assert_eq!(advance(&state, false).len(), 1);
        }
    }
}

#[test]
fn one_worker_supplies_two_complete_cabinets_before_the_first_drag_sample() {
    use seeddesk_core::clock::{measurement_cpu, CpuClock};
    let _guard = guard();
    let mut state = player();
    state.outputs = vec![
        Rect {
            x: 0,
            y: 0,
            width: 2560,
            height: 1440,
        },
        Rect {
            x: 2560,
            y: 0,
            width: 2560,
            height: 1440,
        },
    ];
    rehome_displays(&mut state);
    let cpu = || measurement_cpu(CpuClock::Thread).unwrap_or_default();
    let (send, receive) = mpsc::sync_channel(1);
    let mut handoff = None;
    let start = cpu();
    assert!(advance_with(&state, false, |grids, spec, delivery| {
        assert_eq!(grids.len(), 2);
        handoff = Some(delivery);
        launch(grids, spec, send)
    })
    .is_empty());
    let launched = cpu().saturating_sub(start);
    let boards = receive.recv().unwrap();
    let art = boards[0].wood[0].image.clone();
    assert!(handoff.unwrap().send(boards).is_ok());
    assert!(backgrounds_preparing(false));
    let start = cpu();
    let n = advance(&state, false);
    assert!(n.is_empty());
    append(&mut state, n);
    let adopted = cpu().saturating_sub(start);
    assert!(!backgrounds_preparing(false));
    assert_eq!(state.background_rasters.len(), 22);
    assert!(state
        .background_rasters
        .iter()
        .any(|layer| Arc::ptr_eq(&layer.image, &art)));
    let start = cpu();
    for _ in 0..64 {
        state.background_rasters.clear();
        let n = advance(&state, false);
        append(&mut state, n);
    }
    let idle = cpu().saturating_sub(start) / 64;
    eprintln!("strings two 2560x1440 outputs, launch {launched:?}, adoption + append {adopted:?}, idle advance + append mean {idle:?}");
}
