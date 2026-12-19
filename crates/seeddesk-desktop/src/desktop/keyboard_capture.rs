//! One capture policy for native inhibition and isolated Xwayland requests.
use super::*;
use seeddesk_core::desktop_protocol::{
    KeyboardDeliveryOwner, KeyboardDeliveryRequest, KeyboardReleaseChord,
};
use seeddesk_ui::appearance::skin;
pub(super) const KEYBOARD_CAPTURE_DRAW: WidgetSite = widget_site!(Draw);

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct CaptureGrantIdentity {
    request: u64,
    epoch: u64,
    approval_epoch: u64,
}
pub(super) fn capture_grant_identity(state: &DesktopState) -> Option<CaptureGrantIdentity> {
    let row = capture_indicator(state)?;
    (row.action == "Enable").then_some(CaptureGrantIdentity {
        request: row.request.id,
        epoch: state.keyboard_delivery_state.epoch,
        approval_epoch: state.keyboard_delivery_state.approval_epoch,
    })
}
pub(super) fn capture_widget_nodes(state: &DesktopState) -> Option<Vec<WidgetNode>> {
    let row = capture_indicator(state)?;
    if !row.rectangle.contains(state.pointer) {
        return None;
    }
    let mut nodes = vec![widget_node(
        format!("{}: {}", row.label, ui_static(row.detail)),
        "status",
        false,
        row.rectangle,
        vec![KEYBOARD_CAPTURE_DRAW.source()],
    )];
    if row.button.contains(state.pointer) {
        nodes.push(widget_node(
            ui_static(row.action),
            "button",
            true,
            row.button,
            vec![KEYBOARD_CAPTURE_DRAW.source(), widget_source!(HitTest)],
        ));
    }
    Some(nodes)
}

pub(super) use seeddesk_desktop_input::keyboard_capture::KeyboardCaptureState;
/// A generation declaration, used by native release and the local enable UI.
pub(super) fn capture_release_chord() -> KeyboardReleaseChord {
    let declaration = shortcut_declarations()
        .iter()
        .find(|d| d.action == FixedShortcut::CaptureToggle)
        .expect("capture toggle is a fixed semantic declaration");
    KeyboardReleaseChord {
        code: declaration.code,
        modifiers: declaration.modifiers,
    }
}

fn candidate(state: &DesktopState) -> Option<&KeyboardDeliveryRequest> {
    state
        .keyboard_delivery_state
        .requests
        .iter()
        .find(|request| {
            request.focused && request.available && state.focused_window == Some(request.window)
        })
}
fn approval(state: &DesktopState, request: &KeyboardDeliveryRequest) -> Option<()> {
    generation_state(state)
        .keyboard_capture
        .approved(
            request,
            state.keyboard.epoch,
            state.keyboard_delivery_state.approval_epoch,
        )
        .then_some(())
}
pub(super) fn keyboard_capture_needs_consent(state: &DesktopState) -> bool {
    candidate(state).is_some_and(|request| approval(state, request).is_none())
}
pub(super) fn keyboard_capture_requested(state: &DesktopState) -> bool {
    candidate(state).is_some()
}
pub(super) fn keyboard_capture_pointer_pending(state: &DesktopState) -> bool {
    generation_state(state).keyboard_capture.pressed().is_some()
}
pub(super) fn reset_keyboard_capture(state: &mut DesktopState) {
    update_generation_state(state, |generation| {
        generation.keyboard_capture = KeyboardCaptureState::default()
    });
    state.keyboard_delivery = None;
}
fn capture_allowed(state: &DesktopState) -> bool {
    InteractionRoute::of(state).keyboard() == InteractionOwner::Shell
        && !state.power.lock_required
        && !state.appearance.lock_screen
        && state.keyboard_hold.is_none()
        && generation_state(state).switcher.is_none()
        && open_menu_output(state).is_none()
        && desktop_menu_state(state).is_none()
        && bar_menu_state(state).is_none()
}

pub(super) fn settle_keyboard_capture(state: &mut DesktopState) {
    if state.keyboard_delivery_state.requests.is_empty() && state.keyboard_delivery.is_none() && {
        let capture = &generation_state(state).keyboard_capture;
        capture.idle()
    } {
        return;
    }
    let epoch = state.keyboard.epoch;
    let approval_epoch = state.keyboard_delivery_state.approval_epoch;
    let interactive = capture_allowed(state);
    let resource_epoch = state.keyboard_delivery_state.epoch;
    let target = candidate(state).map(|request| request.id);
    let live_requests = state.keyboard_delivery_state.requests.clone();
    let owners = state
        .windows
        .iter()
        .filter(|window| window.mapped)
        .map(|window| {
            (
                window.id,
                KeyboardDeliveryOwner {
                    instance: window.application_instance,
                    connection: window.client_connection,
                },
            )
        })
        .collect::<Vec<_>>();
    update_generation_state(state, |generation| {
        let locked = generation.locked();
        generation.keyboard_capture.settle(
            seeddesk_desktop_input::keyboard_capture::CaptureFacts {
                keyboard_epoch: epoch,
                approval_epoch,
                resource_epoch,
                target,
                interactive,
                locked,
                requests: &live_requests,
                owners: &owners,
            },
        );
    });
    state.keyboard_delivery = if capture_allowed(state) {
        candidate(state).and_then(|request| {
            generation_state(state).keyboard_capture.lease(
                request,
                state.keyboard.epoch,
                state.keyboard_delivery_state.approval_epoch,
                state.keyboard_delivery_state.epoch,
                capture_release_chord(),
            )
        })
    } else {
        None
    };
}

fn approve(state: &mut DesktopState, request: KeyboardDeliveryRequest) {
    if state.activity.serial == 0 || !capture_allowed(state) {
        return;
    }
    let serial = state.activity.serial;
    let keyboard_epoch = state.keyboard.epoch;
    let approval_epoch = state.keyboard_delivery_state.approval_epoch;
    update_generation_state(state, |generation| {
        generation
            .keyboard_capture
            .approve(&request, serial, keyboard_epoch, approval_epoch);
        // The local consent gesture must not leave a pending Super tap or repeat.
        generation.super_tap = false;
    });
    settle_keyboard_capture(state);
}
fn release(state: &mut DesktopState, request: KeyboardDeliveryRequest) -> DesktopAction {
    update_generation_state(state, |generation| {
        generation.keyboard_capture.release(request.owner);
        generation.super_tap = false;
    });
    state.keyboard_delivery = None;
    DesktopAction::RevokeKeyboardDelivery {
        request: request.id,
    }
}

/// Ordinary shortcut matching calls this after host-required semantic actions.
/// Both halves still update held input; capture never starts a shell repeat.
pub(super) fn keyboard_capture_key(
    state: &mut DesktopState,
    key: KeyPress,
    local: bool,
    host_required: bool,
) -> Option<(DesktopAction, bool)> {
    if key.broker_owned {
        return None;
    }
    let chord = capture_release_chord();
    if key.evdev_code == chord.code && key.state == ShortcutKeyState::Released {
        update_generation_state(state, |generation| {
            generation.keyboard_capture.set_toggle_down(false)
        });
    }
    if local
        && capture_allowed(state)
        && key
            .physical_modifiers
            .is_some_and(|modifiers| chord.matches(key.evdev_code, modifiers))
    {
        if key.state != ShortcutKeyState::Pressed {
            return Some((DesktopAction::None, true));
        }
        let already = generation_state(state).keyboard_capture.toggle_down();
        update_generation_state(state, |generation| {
            generation.keyboard_capture.set_toggle_down(true)
        });
        if already {
            return Some((DesktopAction::None, true));
        }
        let request = candidate(state)?.clone();
        if state.keyboard_delivery_state.active == Some(request.id)
            || approval(state, &request).is_some()
        {
            return Some((release(state, request), true));
        }
        approve(state, request);
        return Some((DesktopAction::None, true));
    }
    if !host_required
        && capture_allowed(state)
        && candidate(state)
            .is_some_and(|request| state.keyboard_delivery_state.active == Some(request.id))
    {
        return Some((DesktopAction::None, false));
    }
    None
}

pub(super) struct CaptureIndicator {
    pub rectangle: Rect,
    pub button: Rect,
    pub output: usize,
    pub request: KeyboardDeliveryRequest,
    pub label: String,
    pub detail: &'static str,
    pub action: &'static str,
}
pub(super) fn capture_indicator(state: &DesktopState) -> Option<CaptureIndicator> {
    if !capture_allowed(state) {
        return None;
    }
    let request = candidate(state)?.clone();
    let window = state
        .windows
        .iter()
        .find(|window| window.id == request.window)?;
    let output = state
        .outputs
        .iter()
        .position(|bounds| {
            bounds.contains(Point {
                x: f64::from(window.rectangle.x + window.rectangle.width / 2),
                y: f64::from(window.rectangle.y + window.rectangle.height / 2),
            })
        })
        .unwrap_or(0);
    let bounds = *state.outputs.get(output)?;
    let width = 520.min(bounds.width - 24).max(1);
    let rectangle = Rect {
        x: bounds.x + bounds.width - width - 12,
        y: bounds.y + 72.min((bounds.height - 76).max(0)),
        width,
        height: 64,
    };
    let button = Rect {
        x: rectangle.x + rectangle.width - 92,
        y: rectangle.y + 18,
        width: 80,
        height: 28,
    };
    let label = window
        .application_id
        .as_deref()
        .map(shortcut_application_label)
        .unwrap_or_else(|| ui_text("this application"));
    let label = label
        .chars()
        .take(MAX_WIDGET_LABEL_CHARS)
        .collect::<String>();
    let active = state.keyboard_delivery_state.active == Some(request.id);
    let approved = approval(state, &request).is_some();
    let released = state
        .keyboard_delivery_state
        .last_release
        .is_some_and(|release| release.owner.same_owner(request.owner));
    Some(CaptureIndicator {
        rectangle,
        button,
        output,
        request,
        label: if active {
            ui_format(
                "Keyboard captured by {application}",
                &[("application", &label)],
            )
        } else if approved {
            ui_format(
                "Keyboard capture is waiting for {application}",
                &[("application", &label)],
            )
        } else if released {
            ui_format(
                "Keyboard capture is off for {application}",
                &[("application", &label)],
            )
        } else {
            ui_format(
                "Keyboard capture requested by {application}",
                &[("application", &label)],
            )
        },
        detail: if active {
            "Ctrl+Alt+Esc releases capture"
        } else if approved {
            "Capture starts when all keys are released"
        } else {
            "Ctrl+Alt+Esc sends shortcuts to this window"
        },
        action: if active || approved {
            "Release"
        } else {
            "Enable"
        },
    })
}
pub(super) fn capture_indicator_claims(state: &DesktopState, pointer: Point) -> bool {
    capture_indicator(state).is_some_and(|row| row.rectangle.contains(pointer))
}
pub(super) fn keyboard_capture_pointer(
    state: &mut DesktopState,
    button: u32,
    direction: DesktopPointerButtonState,
    local: bool,
) -> Option<DesktopAction> {
    if button != PRIMARY_POINTER_BUTTON || !local {
        return None;
    }
    let row = capture_indicator(state);
    let pressed = generation_state(state).keyboard_capture.pressed();
    if direction == DesktopPointerButtonState::Released {
        update_generation_state(state, |generation| {
            generation.keyboard_capture.set_pressed(None)
        });
        let row =
            row.filter(|row| pressed == Some(row.request.id) && row.button.contains(state.pointer));
        if let Some(row) = row {
            if row.action == "Release" {
                return Some(release(state, row.request));
            }
            approve(state, row.request);
            return Some(DesktopAction::None);
        }
        return pressed.map(|_| DesktopAction::None);
    }
    let row = row.filter(|row| row.rectangle.contains(state.pointer))?;
    let pressed = row.button.contains(state.pointer).then_some(row.request.id);
    update_generation_state(state, |generation| {
        generation.keyboard_capture.set_pressed(pressed)
    });
    Some(DesktopAction::None)
}

pub(super) fn push_keyboard_capture(elements: &mut Vec<SolidSceneElement>, state: &DesktopState) {
    let Some(row) = capture_indicator(state) else {
        return;
    };
    let grid = OutputGrid::of(state, row.output);
    let theme = shell_theme();
    // The dialog painter marks this decision for the renderer, even
    // when the indicator is the only protected surface on this display.
    skin::dialog(
        &mut ScenePainter::solids(elements, grid).claiming(Claim::Ground),
        &theme,
        area(row.rectangle),
        &plate_look(
            portal_indicator_rgba(),
            recording_rgba(),
            Rounding::Medium,
            Lift::Popup,
        ),
    );
    skin::button(
        &mut ScenePainter::solids(elements, grid).claiming(Claim::Ground),
        &theme,
        area(row.button),
        &plain_button_look(),
        skin::State::REST.hovered(row.button.contains(state.pointer)),
    );
    let label = fitted_text(
        detail_font(),
        &row.label,
        (row.button.x - row.rectangle.x - 20).max(1),
    );
    push_text(
        elements,
        grid,
        detail_font(),
        &label,
        row.rectangle.x + 10,
        row.rectangle.y + 10,
        text_rgba(),
    );
    let detail = fitted_text(
        detail_font(),
        ui_static(row.detail),
        (row.button.x - row.rectangle.x - 20).max(1),
    );
    push_text(
        elements,
        grid,
        detail_font(),
        &detail,
        row.rectangle.x + 10,
        row.rectangle.y + 34,
        text_rgba(),
    );
    push_text(
        elements,
        grid,
        detail_font(),
        ui_static(row.action),
        row.button.x + (row.button.width - text_width(detail_font(), ui_static(row.action))) / 2,
        row.button.y + (row.button.height - detail_font().line_height) / 2,
        text_rgba(),
    );
}
