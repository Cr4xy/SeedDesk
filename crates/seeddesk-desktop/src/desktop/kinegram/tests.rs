use super::*;
use crate::desktop::tests::{
    attach_portal_monitor_share, desk_state, pointer_motion, rehome_displays, validated_event,
    validated_wake, AppearanceGuard,
};
use seeddesk_core::desktop_protocol::validate_migration;
use seeddesk_scene::{decode_batch, NodeKind, SceneBudget, SceneTree};
use theme_access::Operation::ReactToWindows;

fn guard() -> AppearanceGuard {
    guard_for(false)
}

fn guard_for(repository: bool) -> AppearanceGuard {
    shown_text::reset();
    retained_scene::reset_session();
    let base = if repository {
        AppearanceGuard::repository_theme("zoetrope", |_| {})
    } else {
        AppearanceGuard::theme("zoetrope", |_| {})
    };
    base.with_cleanup(|| {
        shown_text::reset();
        retained_scene::reset_session();
        reset_portal_indicators();
        invalidate_scene_refresh_cache();
    })
}

fn desktop(count: usize) -> DesktopState {
    let mut state = desk_state();
    state.windows.truncate(count);
    for (i, w) in state.windows.iter_mut().enumerate() {
        w.decoration = WindowDecoration::Server;
        w.title = if i == 0 { "Calculator" } else { "Notepad" }.into();
        w.rectangle = Rect {
            x: 192,
            y: 170 + 390 * i as i32,
            width: 500,
            height: 310,
        };
    }
    state.focused_window = Some(count as u64);
    let mut state = migrate_state(state);
    theme_access::grant_for_test(&mut state, &[ReactToWindows]);
    state
}

fn refresh(state: &mut DesktopState) {
    let before = state.clone();
    refresh_scene(state);
    validate_migration(&before, state).unwrap();
}

fn images(state: &DesktopState) -> Vec<&RasterSceneElement> {
    let in_bar = |r: &&RasterSceneElement| {
        state
            .windows
            .iter()
            .any(|w| window_title_bar(w).is_some_and(|bar| r.rectangle.intersects(bar)))
    };
    assert!(state.capture_scene_rasters.iter().all(|r| !in_bar(&r)));
    let images = state
        .scene_rasters
        .iter()
        .filter(in_bar)
        .collect::<Vec<_>>();
    assert!(images.iter().all(|r| !r.pointer_opaque));
    images
}

#[test]
fn title_print_tracks_horizontal_registration_only_and_stays_passive() {
    let _guard = guard();
    let mut state = desktop(2);
    theme_access::grant_for_test(&mut state, &[]);
    refresh(&mut state);
    assert!(images(&state).is_empty());
    let hit_map = |state: &mut DesktopState| {
        let original = state.pointer;
        let bar = window_title_bar(&state.windows[0]).unwrap();
        let mut hits = Vec::new();
        for y in [bar.y, bar.y + bar.height / 2, bar.bottom() - 1] {
            for x in bar.x..bar.right() {
                state.pointer = Point {
                    x: f64::from(x),
                    y: f64::from(y),
                };
                hits.push(title_bar_at(state));
            }
        }
        state.pointer = original;
        hits
    };
    let hits = hit_map(&mut state);
    let base = state.scene.clone();
    let capture = state.capture_scene.clone();
    let chrome = portal_window_chrome(&state, &state.windows[0]);
    theme_access::grant_for_test(&mut state, &[ReactToWindows]);
    refresh(&mut state);
    assert_eq!(base, state.scene);
    assert_eq!(hits, hit_map(&mut state));
    assert_eq!(capture, state.capture_scene);
    assert_eq!(chrome, portal_window_chrome(&state, &state.windows[0]));
    let expected = images(&state)[0].image.clone();
    assert_eq!(images(&state).len(), 2);
    assert_eq!(expected, images(&state)[1].image);
    let mut samples = Vec::new();
    for dx in [0, 8, 27, 48, 65, 48, 27, 8, 0, 96] {
        state.windows[0].rectangle.x = 192 + dx;
        state.windows[0].rectangle.y += 1;
        refresh(&mut state);
        let art = images(&state);
        assert_eq!(art.len(), 2);
        assert_eq!(art[0].image, expected);
        samples.push(art[1].image.id.clone());
    }
    assert_eq!(
        samples[..4],
        samples[5..9].iter().rev().cloned().collect::<Vec<_>>()
    );
    assert!(samples[..5].windows(2).all(|pair| pair[0] != pair[1]));
    assert_eq!(samples[0], samples[9]);
    let still = validated_wake(state, 2_000_000);
    assert_eq!(images(&still)[1].image, expected);
    assert_eq!(still.wake_after_micros, None);

    let mut state = still;
    state.pointer = Point { x: 368., y: 579. };
    begin_window_drag(&mut state, 2, PRIMARY_POINTER_BUTTON, None, None);
    let mut carried = Vec::new();
    for dx in [0, 8, 27, 48, 65, 48, 27, 8, 0, 96] {
        state = validated_event(state, pointer_motion(f64::from(368 + dx), 579.));
        assert_eq!(state.windows[1].rectangle.x, 192 + dx);
        carried.push(images(&state)[0].image.id.clone());
    }
    assert_eq!(carried, samples);
}

#[test]
fn title_art_requires_an_ordinary_window_with_server_chrome() {
    let _guard = guard();
    let mut state = desktop(2);
    refresh(&mut state);
    let strip = compose_scene(&state, None, SceneDetail::IMAGES)
        .prints
        .plates[0]
        .pieces[0]
        .clip;
    let grid = OutputGrid::of(&state, 0);
    for case in 0..=8 {
        let mut window = state.windows[0].clone();
        match case {
            0 => window.mapped = false,
            1 => window.presentation.shown = false,
            2 => window.presentation.minimized = true,
            3 => window.presentation.pointer_input = WindowPointerInput::Desktop,
            4 => window.parent = Some(state.windows[1].id),
            5 => window.client_modal = true,
            6 => window.presentation.fullscreen = true,
            7 => window.decoration = WindowDecoration::Client,
            _ => {}
        }
        let mut plate = Plate::default();
        plate.place(&state, &window, grid, strip, &[strip], 0);
        assert_eq!(plate.pieces.len(), usize::from(case == 8), "case {case}");
    }
}

#[test]
fn fractional_clips_crop_the_same_print_at_an_occluder_and_a_display_seam() {
    let _guard = guard();
    let mut state = desktop(2);
    state.outputs.push(Rect {
        x: -1280,
        y: 0,
        width: 1280,
        height: 720,
    });
    rehome_displays(&mut state);
    for (index, scale) in [125, 175].into_iter().enumerate() {
        state.displays[index].scale_percent = scale;
        let grid = OutputGrid::of(&state, index);
        let display = &mut state.displays[index];
        display.mode.width = grid.device_offset(grid.output.width);
        display.mode.height = grid.device_offset(grid.output.height);
        display.modes = vec![display.mode];
    }
    let mut state = migrate_state(state);
    theme_access::grant_for_test(&mut state, &[ReactToWindows]);
    refresh(&mut state);
    let whole = images(&state)[1].clone();
    let middle = (whole.rectangle.x + whole.rectangle.width / 2) / SCENE_UNITS_PER_PIXEL;
    state.windows[1].rectangle.x = middle;
    state.windows[1].rectangle.y = 100;
    refresh(&mut state);
    let cut = images(&state)[1];
    assert_eq!(
        cut.rectangle.right(),
        i64::from(middle * SCENE_UNITS_PER_PIXEL)
    );
    assert_eq!(cut.image.width * 2, whole.image.width);
    for (a, b) in cut
        .image
        .pixels
        .chunks_exact(cut.image.width as usize * 4)
        .zip(
            whole
                .image
                .pixels
                .chunks_exact(whole.image.width as usize * 4),
        )
    {
        assert_eq!(a, &b[..a.len()]);
    }
    state.windows[1].rectangle.y = 560;
    state.windows[0].rectangle.x -= middle;
    refresh(&mut state);
    let art = images(&state);
    assert_eq!(art.len(), 3);
    assert_eq!(art[1].rectangle.right(), 0);
    assert_eq!(art[2].rectangle.x, 0);
    assert_eq!(art[1].image.height * 5, art[2].image.height * 7);
}

fn check_planes(state: &DesktopState, trees: &mut [Option<SceneTree>; 2], id: u64, visible: bool) {
    let gpu = &state.appearance.gpu_scene;
    for (index, payload) in [&gpu.retained_scene, &gpu.capture_retained_scene]
        .into_iter()
        .enumerate()
    {
        let payload = payload.as_ref().unwrap();
        let batch = decode_batch(&payload.delta_bytes, &SceneBudget::default()).unwrap();
        if payload.is_full_reset {
            trees[index] = Some(SceneTree::new(batch.scene_id));
        }
        let tree = trees[index].as_mut().unwrap();
        tree.apply_batch(batch).unwrap();
        assert_eq!(
            tree.nodes().values().any(
                |node| matches!(&node.kind,NodeKind::Image{resource_id,..} if resource_id.0==id)
            ),
            visible && index == 0
        );
    }
}

fn hold_name(state: &mut DesktopState) {
    let name = shown_text::shown()
        .lines()
        .iter()
        .find(|line| &*line.text == "Calculator")
        .unwrap()
        .bounds();
    state.pointer = Point {
        x: f64::from(name.x + 2),
        y: f64::from(name.y + name.height / 2),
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
fn authority_changes_and_late_privacy_retire_the_print_despite_held_text() {
    for mode in 0..13 {
        let _guard = guard_for(matches!(mode, 1..=3));
        let mut state = desktop(1);
        retained_scene::reset_session();
        refresh(&mut state);
        let mut trees = [None, None];
        let id = retained_scene::fnv1a_64(images(&state)[0].image.id.as_bytes()).max(1);
        check_planes(&state, &mut trees, id, true);
        hold_name(&mut state);
        let held = state.scene_id;
        state.windows[0].title = "Changed".into();
        refresh_scene(&mut state);
        assert_eq!(state.scene_id, held);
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
            8 => settings.preferences.theme = visual::theme::ThemeName::new("original").unwrap(),
            9 => update_generation_state(&mut state, |g| g.lock = Some(Lock::default())),
            10 => Arc::make_mut(state.theme_access.as_mut().unwrap()).identity[0] ^= 1,
            11 => {
                Arc::make_mut(state.theme_access.as_mut().unwrap()).preview_owner =
                    Some("a".repeat(32))
            }
            _ => theme_access::grant_for_test(&mut state, &[theme_access::Operation::ReadPointer]),
        }
        visual::adopt(settings);
        if mode == 4 {
            compose_desktop(&mut state, None);
        } else {
            refresh_scene(&mut state);
        }
        assert_ne!(state.scene_id, held, "mode {mode}");
        assert!(shown_text::holding());
        assert!(images(&state).is_empty(), "mode {mode}");
        check_planes(&state, &mut trees, id, false);
        shown_text::before_button(&mut state, PRIMARY_POINTER_BUTTON, false, None);
    }
}

#[test]
fn broker_tracks_never_leave_a_detached_print() {
    let _guard = guard();
    let mut state = desktop(1);
    refresh(&mut state);
    state = validated_wake(state, 1_000_000);
    assert_eq!(images(&state).len(), 1);
    for (n, change) in [
        maximize_window,
        unmaximize_window,
        minimize_window,
        restore_window,
    ]
    .into_iter()
    .enumerate()
    {
        change(&mut state, 1);
        refresh(&mut state);
        assert!(window_moving(&state, 1), "transition {n}");
        assert!(images(&state).is_empty());
        if n < 2 {
            let w = &state.windows[0];
            let rect = w.presentation.frame.inset(w.rectangle);
            state = validated_event(
                state,
                DesktopEvent::WindowRedrawn {
                    window: 1,
                    width: rect.width,
                    height: rect.height,
                },
            );
        }
        state = validated_wake(state, 80_000);
        assert!(images(&state).is_empty());
        state = validated_wake(state, 1_000_000);
        assert!(!window_moving(&state, 1));
        assert_eq!(images(&state).len(), usize::from(n != 2), "transition {n}");
    }
}

#[test]
fn registration_is_bounded_at_native_scale_and_uses_no_clock() {
    use seeddesk_core::clock::{measurement_cpu, CpuClock};
    let _guard = guard();
    let mut state = desktop(1);
    refresh(&mut state);
    let layers = compose_scene(&state, None, SceneDetail::IMAGES);
    let piece = layers.prints.plates[0].pieces[0];
    let theme = shell_theme();
    let print = theme.kinegram.as_ref().unwrap();
    let cpu = || measurement_cpu(CpuClock::Thread).unwrap_or_default();
    for scale in [100, 125, 150, 200, 300] {
        let extent = piece.size.map(|length| length * scale / 100);
        let start = cpu();
        let mut ids = std::collections::HashSet::new();
        let mut bytes = 0;
        for x in 0..96 {
            let image = paint::draw(print, x, extent);
            bytes = image.pixels.len();
            assert!(bytes <= MAX_PIXELS * 4);
            ids.insert(image.id.clone());
        }
        let mean = cpu().saturating_sub(start) / 96;
        assert_eq!(ids.len(), 96);
        eprintln!(
            "kinegram at {scale}%: {bytes} bytes, mean thread CPU {mean:?} across a full stride"
        );
    }
    // Eight one-logical-pixel-wide slits at 300%. The aperture charges
    // one whole sheet. At distinct registrations only two full sheets fit.
    let size = piece.size.map(|v| v * 3);
    let start = cpu();
    for x in 0..96 {
        let mut sheets = paint::Sheets::default();
        for sliver in 0..8 {
            let part = Piece {
                size,
                extent: [3, size[1]],
                offset: [sliver * 45, 0],
                registration: x,
                ..piece
            };
            let image = sheets.sample(print, part);
            assert_eq!(image.pixels.len(), 3 * size[1] as usize * 4);
        }
        assert_eq!(sheets.count(), 1);
    }
    eprintln!(
        "Eight strips of three native columns at 300%, mean thread CPU {:?}",
        cpu().saturating_sub(start) / 96
    );
    let mut sheets = paint::Sheets::default();
    for x in 0..8 {
        let part = Piece {
            size,
            extent: [3, size[1]],
            offset: [0, 0],
            registration: x,
            ..piece
        };
        let fits = sheets.fits(print, &Plate { pieces: vec![part] });
        assert_eq!(fits, x < 2);
        if fits {
            sheets.sample(print, part);
        }
    }
    whole_plates(print, piece);
    let mut visible = layers.clone();
    let mut capture = layers.clone();
    let mut vetoed = layers.clone();
    finish(&state, true, &mut vetoed, &mut capture, &state.background);
    assert!(vetoed.prints.plates.is_empty() && capture.prints.plates.is_empty());
    finish(&state, false, &mut vetoed, &mut capture, &state.background);
    assert_eq!(vetoed.rasters.len(), layers.rasters.len());
    finish(&state, false, &mut visible, &mut capture, &state.background);
    assert!(visible.prints.plates.is_empty());
    let cost = SceneCost::of(&visible, &layers, &state.background, &state.outputs);
    assert!(cost.fits());
    assert_eq!(
        visible.raster_bytes() - layers.raster_bytes(),
        layers.prints.pixels() * 4
    );
    let start = cpu();
    for x in 0..96 {
        state.windows[0].rectangle.x = 192 + x;
        refresh_scene(&mut state);
        assert_eq!(images(&state).len(), 1);
    }
    let frame = cpu().saturating_sub(start) / 96;
    eprintln!("Desktop with one window at 100%: {cost:?}, mean composition CPU {frame:?}");
    let mut crowded = layers.clone();
    let raster = crowded.rasters[0].clone();
    crowded.rasters.resize(MAX_RASTER_SCENE_ELEMENTS, raster);
    finish(&state, false, &mut crowded, &mut capture, &state.background);
    assert!(crowded.prints.plates.is_empty());
    assert_eq!(crowded.rasters.len(), MAX_RASTER_SCENE_ELEMENTS);
    for condition in 0..5 {
        let mut state = state.clone();
        let w = &mut state.windows[0];
        match condition {
            0 => w.rectangle.width = 160,
            1 => w.title = "Very long ".repeat(20),
            2 => w.client_modal = true,
            3 => w.parent = Some(2),
            _ => w.presentation.pointer_input = WindowPointerInput::Desktop,
        }
        assert!(compose_scene(&state, None, SceneDetail::IMAGES)
            .prints
            .plates
            .is_empty());
    }
    crowded_desktop();
}

fn crowded_desktop() {
    use seeddesk_core::clock::{measurement_cpu, CpuClock};
    let mut state = desktop(1);
    let prototype = state.windows[0].clone();
    state.windows = (0..6)
        .map(|i| {
            let mut w = prototype.clone();
            w.id = i as u64 + 1;
            w.rectangle.x = 80 + 590 * (i % 3) + 9 * (i / 3);
            w.rectangle.y = 140 + 420 * (i / 3);
            w
        })
        .collect();
    state.focused_window = Some(6);
    state.displays[0].scale_percent = 150;
    let display = &mut state.displays[0];
    display.mode.width = 2880;
    display.mode.height = 1620;
    display.modes = vec![display.mode];
    let mut state = migrate_state(state);
    theme_access::grant_for_test(&mut state, &[ReactToWindows]);
    refresh(&mut state);
    // Five fresh windows are still on their opening tracks. Only the
    // already standing title carries a print until those tracks finish.
    assert_eq!(images(&state).len(), 1);
    state = validated_wake(state, 1_000_000);
    let mut layers = compose_scene(&state, None, SceneDetail::IMAGES);
    let mut capture = layers.clone();
    finish(&state, false, &mut layers, &mut capture, &state.background);
    let cost = SceneCost::of(&layers, &capture, &state.background, &state.outputs);
    assert!(cost.fits());
    let stationary = images(&state)
        .into_iter()
        .skip(1)
        .map(|r| r.image.id.clone())
        .collect::<Vec<_>>();
    assert_eq!(stationary.len(), 5);
    state.pointer = Point { x: 1450., y: 579. };
    begin_window_drag(&mut state, 6, PRIMARY_POINTER_BUTTON, None, None);
    let cpu = || measurement_cpu(CpuClock::Thread).unwrap_or_default();
    let start = cpu();
    let mut moving = std::collections::HashSet::new();
    for _ in 0..96 {
        state.windows[5].rectangle.x += 1;
        state.pointer.x += 1.;
        refresh_scene(&mut state);
        let art = images(&state);
        assert_eq!(art.len(), 6);
        moving.insert(art[0].image.id.clone());
        assert!(art[1..]
            .iter()
            .zip(&stationary)
            .all(|(r, id)| &r.image.id == id));
    }
    assert_eq!(moving.len(), 96);
    let frame = cpu().saturating_sub(start) / 96;
    eprintln!("Six windows at 150%, five stationary, one carried: {cost:?}, mean composition CPU {frame:?}");
}

fn whole_plates(print: &Kinegram, piece: Piece) {
    let sample = |registration, scale, width| {
        let size = piece.size.map(|v| v * scale / 100);
        Piece {
            registration,
            size,
            extent: [width, size[1]],
            offset: [0, 0],
            ..piece
        }
    };
    // Two slits behind seven other placements. The rear keeps both at
    // the exact allowance, and neither once the front row needs one more.
    for count in [6, 7] {
        let mut slots = Slots::default();
        slots.admit(Plate {
            pieces: vec![sample(0, 100, 1); 2],
        });
        for x in 1..=count {
            slots.admit(Plate {
                pieces: vec![sample(x, 100, 128)],
            });
        }
        let ready = slots.reconstruct(print);
        assert_eq!(
            ready.iter().filter(|(p, _)| p.registration == 0).count(),
            if count == 6 { 2 } else { 0 }
        );
        assert_eq!(ready[0].0.registration, count);
    }
    // Both visible halves fit. The full 300% and 275% sheets together
    // exceed the remaining reconstruction allowance after the front one.
    let rear = Plate {
        pieces: vec![sample(0, 300, 192), sample(0, 275, 176)],
    };
    let mut slots = Slots::default();
    slots.admit(rear.clone());
    assert_eq!(slots.clone().reconstruct(print).len(), 2);
    slots.admit(Plate {
        pieces: vec![sample(8, 300, 384)],
    });
    assert_eq!(slots.count(), 3);
    let ready = slots.reconstruct(print);
    assert_eq!(ready.len(), 1);
    assert_eq!(ready[0].0.registration, 8);
    // An identical phase shares one full sheet across the two windows.
    let mut slots = Slots::default();
    slots.admit(rear);
    slots.admit(Plate {
        pieces: vec![sample(96, 300, 384)],
    });
    assert_eq!(slots.clone().reconstruct(print).len(), 3);
    // A third window exhausts the *visible* allowance. Drop both rear
    // halves, retaining both of the higher windows.
    slots.admit(Plate {
        pieces: vec![sample(192, 300, 384)],
    });
    assert_eq!(slots.count(), 2);
    assert_eq!(slots.reconstruct(print).len(), 2);
}
