use super::*;
use seeddesk_core::camera_portal::CameraConsentChoice;
use seeddesk_core::desktop_protocol::{
    DesktopTool, DesktopToolOwner, DesktopToolRequest, LayerAnchor, LayerMargin, ScreenCopier,
};

fn owner() -> DesktopToolOwner {
    DesktopToolOwner {
        application_id: "desktop-entry".into(),
        instance: DesktopApplicationInstance::Launch { serial: 77 },
        launch_context: 0,
    }
}

fn panel(id: u64, level: LayerLevel, anchor: LayerAnchor) -> DesktopLayerSurface {
    DesktopLayerSurface {
        id,
        owner: owner(),
        namespace: "panel".into(),
        display: None,
        level,
        anchor,
        margin: LayerMargin::default(),
        exclusive_zone: 0,
        width: 0,
        height: 0,
        keyboard: LayerKeyboard::None,
        mapped: true,
        placement: None,
    }
}

const TOP_BAR: LayerAnchor = LayerAnchor {
    top: true,
    bottom: false,
    left: true,
    right: true,
};
const EVERY_EDGE: LayerAnchor = LayerAnchor {
    top: true,
    bottom: true,
    left: true,
    right: true,
};

fn desk() -> DesktopState {
    let mut state = super::super::tests::desk_state();
    state.layer_surfaces.clear();
    state.focused_layer_surface = None;
    state
}

fn placement(state: &DesktopState, id: u64) -> Option<Rect> {
    state
        .layer_surfaces
        .iter()
        .find(|surface| surface.id == id)
        .and_then(|surface| surface.placement)
}

/// A bar such as Waybar, held against the top edge and reserving its own
/// height, stands across the top of the display, and windows keep clear of
/// it: maximizing and tiling read the same work area.
#[test]
fn a_bar_reserving_the_top_edge_stands_there_and_windows_keep_clear_of_it() {
    let mut state = desk();
    let output = state.outputs[0];
    let before = work_area(shell_outputs(&state)[0]);
    let mut bar = panel(1, LayerLevel::Top, TOP_BAR);
    bar.height = 30;
    bar.exclusive_zone = 30;
    state.layer_surfaces.push(bar);
    place_layer_surfaces(&mut state);
    assert_eq!(
        placement(&state, 1),
        Some(Rect {
            x: output.x,
            y: output.y,
            width: output.width,
            height: 30,
        })
    );
    let after = work_area(shell_outputs(&state)[0]);
    assert_eq!(after.y, before.y + 30);
    assert_eq!(after.height, before.height - 30);
    assert_eq!(
        after.bottom(),
        before.bottom(),
        "SeedDesk's own bar keeps its room"
    );
}

/// Verifies panels ignoring reserved space (e.g. `slurp`) cover the full display including
/// SeedDesk's bar, while a launcher respecting reserved space clears a reserving bar even when
/// created before the bar.
#[test]
fn a_region_picker_covers_the_whole_display_and_a_launcher_stands_clear_of_bars() {
    let mut state = desk();
    let output = state.outputs[0];
    let mut picker = panel(1, LayerLevel::Overlay, EVERY_EDGE);
    picker.exclusive_zone = -1;
    let mut launcher = panel(2, LayerLevel::Overlay, TOP_BAR);
    launcher.height = 40;
    let mut bar = panel(3, LayerLevel::Top, TOP_BAR);
    bar.height = 30;
    bar.exclusive_zone = 30;
    state.layer_surfaces = vec![picker, launcher, bar];
    place_layer_surfaces(&mut state);
    assert_eq!(placement(&state, 1), Some(output));
    assert_eq!(placement(&state, 2).map(|rect| rect.y), Some(output.y + 30));
    assert_eq!(placement(&state, 3).map(|rect| rect.y), Some(output.y));
}

#[test]
fn an_unanchored_panel_is_centred_and_a_margin_moves_an_anchored_one() {
    let mut state = desk();
    let area = work_area(shell_outputs(&state)[0]);
    let mut centred = panel(1, LayerLevel::Overlay, LayerAnchor::default());
    centred.width = 200;
    centred.height = 100;
    let mut cornered = panel(
        2,
        LayerLevel::Overlay,
        LayerAnchor {
            top: true,
            left: true,
            ..LayerAnchor::default()
        },
    );
    cornered.width = 50;
    cornered.height = 20;
    cornered.margin = LayerMargin {
        top: 5,
        left: 7,
        ..LayerMargin::default()
    };
    state.layer_surfaces = vec![centred, cornered];
    place_layer_surfaces(&mut state);
    assert_eq!(
        placement(&state, 1),
        Some(Rect {
            x: area.x + (area.width - 200) / 2,
            y: area.y + (area.height - 100) / 2,
            width: 200,
            height: 100,
        })
    );
    assert_eq!(
        placement(&state, 2),
        Some(Rect {
            x: area.x + 7,
            y: area.y + 5,
            width: 50,
            height: 20,
        })
    );
}

/// A bar over a fullscreen game is what fullscreen asks to remove: a top
/// panel is shown nowhere on a display a fullscreen window covers, while an
/// overlay — a notification — still is.
#[test]
fn a_top_panel_is_not_shown_over_a_fullscreen_window() {
    let mut state = desk();
    let output = state.outputs[0];
    // The frontmost window is the one that covers the display.
    let window = state.windows.last_mut().expect("the desk has a window");
    window.rectangle = output;
    window.mapped = true;
    window.presentation.shown = true;
    window.presentation.fullscreen = true;
    let mut bar = panel(1, LayerLevel::Top, TOP_BAR);
    bar.height = 30;
    let mut note = panel(2, LayerLevel::Overlay, TOP_BAR);
    note.height = 30;
    state.layer_surfaces = vec![bar, note];
    place_layer_surfaces(&mut state);
    assert_eq!(placement(&state, 1), None);
    assert!(placement(&state, 2).is_some());
}

#[test]
fn a_launcher_holds_the_keyboard_until_a_protected_prompt_stands() {
    let mut state = desk();
    let mut launcher = panel(4, LayerLevel::Overlay, LayerAnchor::default());
    launcher.width = 300;
    launcher.height = 200;
    launcher.keyboard = LayerKeyboard::Exclusive;
    state.layer_surfaces.push(launcher);
    place_layer_surfaces(&mut state);
    settle_layer_focus(&mut state);
    assert_eq!(state.focused_layer_surface, Some(4));
    state.appearance.scene_plane = ScenePlane::Exclusive;
    settle_layer_focus(&mut state);
    assert_eq!(state.focused_layer_surface, None);
}

#[test]
fn an_on_demand_panel_takes_the_keyboard_when_pressed_on() {
    let mut state = desk();
    let mut bar = panel(5, LayerLevel::Top, TOP_BAR);
    bar.height = 30;
    bar.keyboard = LayerKeyboard::OnDemand;
    state.layer_surfaces.push(bar);
    place_layer_surfaces(&mut state);
    settle_layer_focus(&mut state);
    assert_eq!(state.focused_layer_surface, None);
    let placed = placement(&state, 5).unwrap();
    let inside = Point {
        x: f64::from(placed.x + 3),
        y: f64::from(placed.y + 3),
    };
    note_layer_press(&mut state, inside, None);
    settle_layer_focus(&mut state);
    assert_eq!(state.focused_layer_surface, Some(5));
    let window = state.windows[0].id;
    note_layer_press(&mut state, Point { x: 200.0, y: 200.0 }, Some(window));
    settle_layer_focus(&mut state);
    assert_eq!(state.focused_layer_surface, None);
}

/// A program reaching for a desktop tool its launch was not started with is
/// asked about on the protected consent route, and the answer the person
/// presses is the one the broker hears.
#[test]
fn a_desktop_tool_question_is_answered_with_the_press_made_on_it() {
    reset_camera_consent_press();
    let mut state = desk();
    state.power.session_active = true;
    state.power.lock_required = false;
    state.desktop_tools.requests.push(DesktopToolRequest {
        id: 9,
        tool: DesktopTool::ScreenCopy,
        owner: owner(),
    });
    assert!(consent_question_pending(&state));
    let layout = camera_consent_layout(&state).expect("the question is shown");
    assert_eq!(layout.title, "Allow copying the screen?");
    settle_consent_for_test(&state);
    let allow = layout
        .buttons
        .iter()
        .find(|button| button.choice == CameraConsentChoice::AllowForRun)
        .expect("the question offers to allow")
        .rectangle;
    state.pointer = Point {
        x: f64::from(allow.x + allow.width / 2),
        y: f64::from(allow.y + allow.height / 2),
    };
    camera_consent_pointer_button(
        &mut state,
        PRIMARY_POINTER_BUTTON,
        DesktopPointerButtonState::Pressed,
    );
    let action = camera_consent_pointer_button(
        &mut state,
        PRIMARY_POINTER_BUTTON,
        DesktopPointerButtonState::Released,
    );
    assert_eq!(
        action,
        DesktopAction::AnswerDesktopTool {
            request: 9,
            allow: true,
        }
    );
}

#[test]
fn a_program_copying_the_screen_is_shown_with_a_stop() {
    let mut state = desk();
    state.desktop_tools.copiers.push(ScreenCopier {
        id: 12,
        owner: owner(),
    });
    let targets = portal_share_targets(&state);
    assert_eq!(targets.len(), 1);
    assert_eq!(targets[0].capture, 12);
    assert_eq!(
        stop_portal_share_target(&mut state, &targets[0]),
        DesktopAction::StopScreenCopy { copier: 12 }
    );
    synchronize_portal_indicators(&state);
    let rows = portal_indicator_rows(&state);
    assert!(rows
        .iter()
        .any(|row| row.label.contains("copies of the screen")));
}
