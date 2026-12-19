use super::*;
use crate::desktop::tests::{click_focus_state, validated_wake, AppearanceGuard};
use seeddesk_core::desktop_protocol::{WindowDecoration, SCENE_UNITS_PER_PIXEL};
use seeddesk_ui::appearance as visual;
use std::time::Duration;
use theme_access::{
    grant_for_test,
    Operation::{DeformWindows, ReadPointer},
};

fn dragging(x: i32) -> DesktopState {
    fix_pointer_clock(pointer_now());
    let mut state = click_focus_state();
    state.windows.retain(|window| window.id == 1);
    state.windows[0].decoration = WindowDecoration::Server;
    state.windows[0].rectangle = Rect {
        x: 100,
        y: 110,
        width: 420,
        height: 240,
    };
    state.pointer = Point {
        x: f64::from(x),
        y: 124.0,
    };
    refresh_scene(&mut state);
    begin_window_drag(&mut state, 1, 272, None, None);
    refresh_scene(&mut state);
    state
}

fn pull(state: &mut DesktopState) {
    fix_pointer_clock(pointer_now() + Duration::from_millis(16));
    state.pointer.x += 24.0;
    state.pointer.y += 12.0;
    continue_window_drag(state);
    refresh_scene(state);
}

fn flat(state: &DesktopState) {
    let scene = &state.appearance.gpu_scene;
    assert!(scene.windows.iter().all(|w| w.deform.is_none()));
    assert!(scene
        .scene_presentations
        .iter()
        .chain(&scene.capture_presentations)
        .all(|r| r.deform.is_none()));
    assert_eq!(bends_wake(), None);
}

#[test]
fn fabric_needs_both_grants_and_forgets_private_motion() {
    let _restore = AppearanceGuard::theme("sailcloth", |_| {});
    let mut state = dragging(126);
    for grant in [&[][..], &[ReadPointer], &[DeformWindows]] {
        grant_for_test(&mut state, grant);
        pull(&mut state);
        flat(&state);
    }
    let resume = |state: &mut DesktopState| {
        grant_for_test(state, &[DeformWindows, ReadPointer]);
        refresh_scene(state);
        flat(state);
        pull(state);
        assert!(bent_presentation(1).is_some());
    };
    resume(&mut state);
    grant_for_test(&mut state, &[]);
    refresh_scene(&mut state);
    flat(&state);
    // Built-in Sailcloth keeps bending across sensitive fields, host cards and
    // passive sharing indicators, flattening only for revoked grants, settings
    // and exclusive planes (such as the lock screen).
    resume(&mut state);
    state.target_geometry.caret_sensitive = true;
    refresh_scene(&mut state);
    assert!(bent_presentation(1).is_some());
    state.target_geometry.caret_sensitive = false;
    state.target_geometry.host_card_shown = true;
    refresh_scene(&mut state);
    assert!(bent_presentation(1).is_some());
    state.target_geometry.host_card_shown = false;
    grant_for_test(&mut state, &[]);
    refresh_scene(&mut state);
    flat(&state);
    for mode in 0..4 {
        resume(&mut state);
        let _back = AppearanceGuard::capture();
        let mut snapshot = visual::current();
        match mode {
            0 => snapshot.preferences.high_contrast = true,
            1 => snapshot.preferences.reduced_motion = true,
            2 => snapshot.preferences.screen_effects = false,
            _ => snapshot = visual::Snapshot::default(),
        }
        visual::adopt(snapshot);
        refresh_scene(&mut state);
        flat(&state);
        assert!(!BENDS.with(|b| b.borrow().fabric.is_some()));
    }
    resume(&mut state);
    update_generation_state(&mut state, |g| g.lock = Some(Lock::default()));
    refresh_scene(&mut state);
    flat(&state);
    assert!(!BENDS.with(|b| b.borrow().fabric.is_some()));

    // External Asset Repository themes still flatten immediately on sensitive
    // fields, host cards and active sharing indicators (discovered late during
    // portal overlay composition).
    {
        let _repo = AppearanceGuard::repository_theme("sailcloth", |_| {});
        let mut repo_state = dragging(126);
        resume(&mut repo_state);
        repo_state.target_geometry.caret_sensitive = true;
        refresh_scene(&mut repo_state);
        flat(&repo_state);
        repo_state.target_geometry.caret_sensitive = false;
        refresh_scene(&mut repo_state);
        resume(&mut repo_state);
        repo_state.target_geometry.host_card_shown = true;
        refresh_scene(&mut repo_state);
        flat(&repo_state);
        repo_state.target_geometry.host_card_shown = false;
        refresh_scene(&mut repo_state);
        resume(&mut repo_state);
        let scene = &repo_state.appearance.gpu_scene;
        assert!(scene.windows.iter().any(|w| w.deform.is_some()));
        assert!(scene
            .scene_presentations
            .iter()
            .any(|run| run.deform.is_some()));
        assert!(bends_wake().is_some());
        let mut sharing = repo_state.clone();
        crate::desktop::tests::attach_portal_monitor_share(
            &mut sharing,
            "/org/freedesktop/portal/desktop/session/1_2/share",
            91,
            1,
        );
        assert!(theme_access::allows(&sharing, DeformWindows));
        assert!(theme_access::allows(&sharing, ReadPointer));
        refresh_scene(&mut sharing);
        let indicator = {
            let _trusted = visual::TrustedSurface::enter();
            portal_indicator_rgba()
        };
        assert!(sharing
            .scene
            .iter()
            .any(|element| element.rgba == indicator));
        assert!(sharing
            .capture_scene
            .iter()
            .all(|element| element.rgba != indicator));
        assert!(shown_text::private_input_shown(&sharing));
        flat(&sharing);
        assert!(!BENDS.with(|b| b.borrow().fabric.is_some()));
        assert!(bent_presentation(1).is_none());
    }
    forget_pointer_motion();
}

#[test]
fn fabric_follows_the_grip_without_moving_input_and_stops() {
    // Replay one title drag at the same cadence. Check the actual published
    // bends, including the short predictions sent during a continuing pull.
    for name in ["original", "kintsugi", "sailcloth"] {
        let _appearance = AppearanceGuard::theme(name, |_| {});
        let mut state = dragging(126);
        if name == "sailcloth" {
            grant_for_test(&mut state, &[DeformWindows, ReadPointer]);
        }
        refresh_scene(&mut state);
        for i in 0..32 {
            fix_pointer_clock(pointer_now() + Duration::from_micros(6061));
            state.pointer.x += if i < 16 { 12.0 } else { -12.0 };
            let _ = advance_motion(&mut state, 6061);
            continue_window_drag(&mut state);
            refresh_scene(&mut state);
            let scene = &state.appearance.gpu_scene;
            let bend = scene
                .windows
                .iter()
                .find(|w| w.window == 1)
                .and_then(|w| w.deform.as_ref());
            assert!(scene.accepts_window_input(1));
            assert_eq!(bend.is_some(), name != "original", "{name} at {i}");
            if let Some(mesh) = bend {
                if name == "kintsugi" {
                    assert!(mesh.frames.len() <= 4);
                }
            }
        }
    }

    let _restore = AppearanceGuard::theme("sailcloth", |_| {});
    let mut compare = Vec::new();
    for x in [126, 385] {
        let mut state = dragging(x);
        grant_for_test(&mut state, &[DeformWindows, ReadPointer]);
        refresh_scene(&mut state);
        flat(&state);
        pull(&mut state);
        let scene = &state.appearance.gpu_scene;
        let transform = scene.windows.iter().find(|w| w.window == 1).unwrap();
        assert!(scene.accepts_window_input(1) && transform.takes_input());
        let track = transform.track.as_ref().unwrap().id;
        let bend = transform.deform.as_ref().unwrap();
        assert!(bend.keeps_input);
        let point =
            [state.pointer.x, state.pointer.y].map(|v| v * f64::from(SCENE_UNITS_PER_PIXEL));
        assert_eq!(bend.at(19_000).displacement(point).0, [0.0, 0.0]);
        assert!(bend
            .frames
            .iter()
            .any(|frame| frame.shade.iter().any(|&s| s != 0)));
        compare.push(bend.frames.clone());
        assert!(scene
            .scene_presentations
            .iter()
            .any(|run| run.deform.as_ref() == Some(bend)));
        fix_pointer_clock(pointer_now() + Duration::from_millis(8));
        state = validated_wake(state, 8_000);
        assert_eq!(bent_presentation(1).unwrap().track.id, track);
        if x == 126 {
            fix_pointer_clock(pointer_now() + Duration::from_millis(1950));
            state = validated_wake(state, 1_950_000);
            flat(&state);
            assert_eq!(state.wake_after_micros, None);
            pull(&mut state);
            assert!(bends_wake().is_some());
        }
        update_generation_state(&mut state, |g| g.drag = None);
        refresh_scene(&mut state);
        assert!(bends_wake().is_some());
        fix_pointer_clock(pointer_now() + Duration::from_millis(1950));
        state = validated_wake(state, 1_950_000);
        flat(&state);
        assert_eq!(state.wake_after_micros, None);
        assert!(!BENDS.with(|b| b.borrow().fabric.is_some()));
    }
    assert_ne!(compare[0], compare[1]);

    // Even when the broker cannot accept a separate run, the window
    // is still being dragged. Compare every fallback title and ring
    // solid against the same chrome drawn flat in the same location.
    let mut state = dragging(126);
    grant_for_test(&mut state, &[DeformWindows, ReadPointer]);
    refresh_scene(&mut state);
    let _unpresented = UnpresentedScope::enter();
    pull(&mut state);
    assert_eq!(state.windows[0].rectangle.x, 124);
    assert!(state
        .appearance
        .gpu_scene
        .windows
        .iter()
        .any(|w| w.deform.is_some()));
    assert!(state.appearance.gpu_scene.scene_presentations.is_empty());
    let chrome = || {
        let mut solids = Vec::new();
        let _moving = MovingChromeScope::enter();
        push_window_title_bars(&mut solids, &state, SceneRungs::TOP.standing);
        assert!(!solids.is_empty());
        let title = solids.len();
        push_focus_border(&mut solids, &state);
        assert!(solids.len() > title);
        solids
    };
    let fallback = chrome();
    assert!(discard_fabric());
    assert_eq!(fallback, chrome());
    forget_pointer_motion();
}
