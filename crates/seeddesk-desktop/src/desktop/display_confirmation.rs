use super::*;
use seeddesk_ui::appearance::skin;

pub(super) const DISPLAY_CONFIRMATION_SECONDS: u32 = 15;
pub(super) const DISPLAY_CONFIRMATION_DRAW: WidgetSite = widget_site!(Draw);

struct DisplayControlGuard {
    prompt: (u64, bool),
    outputs: Vec<Rect>,
    ready: Instant,
}

thread_local! {
    static DISPLAY_BUTTONS: RefCell<ButtonInteraction<DisplayButtonTarget>> = const { RefCell::new(ButtonInteraction::new()) };
    static DISPLAY_POINTER_CLAIMED: Cell<bool> = const { Cell::new(false) };
    static DISPLAY_CONTROL_GUARD: RefCell<Option<DisplayControlGuard>> = const { RefCell::new(None) };
}

// A wake measures the broker's run of wakeups, which may predate this UI.
// Measure this interaction's appearance on the same process-local monotonic
// clock used by keyboard interactions. A new generation arms a fresh guard.
fn display_control_wait(state: &DesktopState, prompt: Option<(u64, bool)>, changed: bool) -> u64 {
    DISPLAY_CONTROL_GUARD.with(|guard| {
        let mut guard = guard.borrow_mut();
        let Some(prompt) = prompt.filter(|_| display_confirmation_visible(state)) else {
            *guard = None;
            return 0;
        };
        let now = keyboard_now();
        if changed
            || guard
                .as_ref()
                .is_none_or(|guard| guard.prompt != prompt || guard.outputs != state.outputs)
        {
            *guard = Some(DisplayControlGuard {
                prompt,
                outputs: state.outputs.clone(),
                ready: now + Duration::from_millis(500),
            });
        }
        u64::try_from(
            guard
                .as_ref()
                .expect("armed guard")
                .ready
                .saturating_duration_since(now)
                .as_micros(),
        )
        .unwrap_or(u64::MAX)
    })
}

pub(super) fn display_confirmation_visible(state: &DesktopState) -> bool {
    if generation_state(state).locked() {
        return false;
    }
    match state.display_change {
        DisplayChange::Pending { .. } => true,
        DisplayChange::Finished { id, outcome } => {
            outcome != DisplayChangeOutcome::Kept
                && id != generation_state(state).display_notice_dismissed
        }
        DisplayChange::Idle | DisplayChange::Saving { .. } => false,
    }
}

pub(super) fn settle_display_confirmation(state: &mut DesktopState) {
    let prompt = match state.display_change {
        DisplayChange::Pending { id, .. } => Some((id, true)),
        DisplayChange::Finished { id, .. } => Some((id, false)),
        DisplayChange::Idle | DisplayChange::Saving { .. } => None,
    };
    let changed = prompt != generation_state(state).display_prompt;
    let present = match state.display_change {
        DisplayChange::Pending { .. } => true,
        DisplayChange::Finished { id, outcome } => {
            outcome != DisplayChangeOutcome::Kept
                && id != generation_state(state).display_notice_dismissed
        }
        DisplayChange::Idle | DisplayChange::Saving { .. } => false,
    };
    if changed || present != generation_state(state).display_surface.is_some() {
        update_generation_state(state, |generation| {
            generation.display_surface = present.then(SurfaceIdentity::new);
        });
    }
    let wait = display_control_wait(state, prompt, changed);
    if wait != generation_state(state).display_controls_wait_micros {
        update_generation_state(state, |generation| {
            generation.display_controls_wait_micros = wait
        });
    }
    if changed {
        update_generation_state(state, |generation| {
            generation.display_prompt = prompt;
            generation.display_focus_keep = false;
        });
    }
    if display_confirmation_visible(state) {
        if let Some(focused) = state.focused_window.take() {
            update_generation_state(state, |generation| {
                generation.display_previous_focus.get_or_insert(focused);
            });
        }
        if !state.outputs.is_empty() {
            // Once its controls are live, the prompt is next drawn when the
            // seconds it counts down turn over, on the broker's reading of
            // what remains.
            let next_second = match state.display_change {
                DisplayChange::Pending {
                    remaining_millis, ..
                } => match u64::from(remaining_millis) % 1000 {
                    0 => 1_000_000,
                    millis => millis * 1000,
                },
                _ => 1_000_000,
            };
            request_wake(
                state,
                if wait > 0 {
                    wait.max(MIN_DESKTOP_WAKE_MICROS)
                } else {
                    next_second
                },
            );
        }
    } else if !generation_state(state).locked() && generation_state(state).authentication.is_none()
    {
        if let Some(previous) = generation_state(state).display_previous_focus {
            update_generation_state(state, |generation| generation.display_previous_focus = None);
            if state
                .windows
                .iter()
                .any(|window| window.id == previous && window.mapped && window.presentation.shown)
            {
                state.focused_window = Some(previous);
            }
        }
    }
}

pub(super) fn display_expiry_action(state: &DesktopState) -> DesktopAction {
    match state.display_change {
        DisplayChange::Pending {
            id,
            remaining_millis: 0,
        } => DesktopAction::ResolveDisplayConfiguration { id, keep: false },
        _ => DesktopAction::None,
    }
}

pub(super) fn display_confirmation_layout(output: Rect) -> (Rect, Rect, Rect) {
    let width = (output.width - 16).clamp(1, 460);
    let height = (output.height - 16).clamp(1, 184);
    let panel = Rect {
        x: output.x + (output.width - width) / 2,
        y: output.y + (output.height - height) / 2,
        width,
        height,
    };
    let button_width = ((width - 36) / 2).max(1);
    let revert = Rect {
        x: panel.x + 12,
        y: panel.bottom() - 44,
        width: button_width,
        height: 32,
    };
    let keep = Rect {
        x: revert.right() + 12,
        ..revert
    };
    (panel, revert, keep)
}

fn resolve_display_confirmation(state: &mut DesktopState, keep: bool) -> DesktopAction {
    match state.display_change {
        DisplayChange::Pending { id, .. } => {
            DesktopAction::ResolveDisplayConfiguration { id, keep }
        }
        DisplayChange::Finished { id, .. } => {
            update_generation_state(state, |generation| generation.display_notice_dismissed = id);
            DesktopAction::None
        }
        DisplayChange::Idle | DisplayChange::Saving { .. } => DesktopAction::None,
    }
}

/// Publish the same receiver that draws the selection and handles Enter.
/// Each output represents this one modal route; a matching label elsewhere
/// cannot borrow its focus or the transaction's lifetime.
pub(super) fn display_confirmation_control_focus(
    state: &DesktopState,
    node: &WidgetNode,
) -> Option<bool> {
    if !display_confirmation_visible(state)
        || node.role != "button"
        || node.sources.first() != Some(&DISPLAY_CONFIRMATION_DRAW.source())
    {
        return None;
    }
    let pending = matches!(state.display_change, DisplayChange::Pending { .. });
    let keep = match node.label.as_str() {
        "Keep" if pending => true,
        "Revert" if pending => false,
        "Close" if !pending => false,
        _ => return None,
    };
    if !state.outputs.iter().any(|output| {
        let (_, revert, confirm) = display_confirmation_layout(*output);
        node.region == WidgetRegion::logical(if keep { confirm } else { revert })
    }) {
        return None;
    }
    Some(
        InteractionRoute::of(state).keyboard() == InteractionOwner::DisplayConfirmation
            && generation_state(state).display_focus_keep == keep,
    )
}

pub(super) fn handle_display_confirmation_key(
    state: &mut DesktopState,
    key: KeyPress,
) -> (DesktopAction, bool) {
    if key.broker_owned {
        return (DesktopAction::None, false);
    }
    if key.state != ShortcutKeyState::Pressed {
        return (DesktopAction::None, false);
    }
    if key.evdev_code == ESCAPE_EVDEV_CODE
        && matches!(state.display_change, DisplayChange::Pending { .. })
    {
        return (resolve_display_confirmation(state, false), true);
    }
    if generation_state(state).display_controls_wait_micros != 0 {
        return (DesktopAction::None, true);
    }
    match key.evdev_code {
        15 | 105 | 106 if matches!(state.display_change, DisplayChange::Pending { .. }) => {
            update_generation_state(state, |generation| {
                generation.display_focus_keep = !generation.display_focus_keep
            })
        }
        28 | 57 => {
            return (
                resolve_display_confirmation(state, generation_state(state).display_focus_keep),
                true,
            )
        }
        ESCAPE_EVDEV_CODE => return (resolve_display_confirmation(state, false), true),
        _ => {}
    }
    (DesktopAction::None, true)
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct DisplayButtonTarget {
    id: u64,
    pending: bool,
    keep: bool,
    surface: Option<SurfaceIdentity>,
    connector: String,
    outputs: Vec<(String, Rect)>,
}

pub(super) fn prompt_output_layout(state: &DesktopState) -> Vec<(String, Rect)> {
    state
        .displays
        .iter()
        .zip(&state.outputs)
        .map(|(display, output)| (display.name.clone(), *output))
        .collect()
}

pub(super) fn cancel_prompt_pointer_gestures() {
    DISPLAY_BUTTONS.with(|buttons| buttons.borrow_mut().cancel());
    DISPLAY_POINTER_CLAIMED.with(|claimed| claimed.set(false));
    cancel_polkit_pointer_gesture();
}

pub(super) fn display_pointer_claimed() -> bool {
    DISPLAY_POINTER_CLAIMED.with(Cell::get)
}

fn display_button_target(state: &DesktopState) -> Option<DisplayButtonTarget> {
    if !display_confirmation_visible(state)
        || generation_state(state).display_controls_wait_micros != 0
    {
        return None;
    }
    let (id, pending) = match state.display_change {
        DisplayChange::Pending { id, .. } => (id, true),
        DisplayChange::Finished { id, .. } => (id, false),
        DisplayChange::Idle | DisplayChange::Saving { .. } => return None,
    };
    state
        .outputs
        .iter()
        .enumerate()
        .find_map(|(index, output)| {
            let (_, revert, keep) = display_confirmation_layout(*output);
            let chosen = if revert.contains(state.pointer) {
                false
            } else if pending && keep.contains(state.pointer) {
                true
            } else {
                return None;
            };
            Some(DisplayButtonTarget {
                id,
                pending,
                keep: chosen,
                surface: generation_state(state).display_surface,
                connector: state.displays.get(index)?.name.clone(),
                outputs: prompt_output_layout(state),
            })
        })
}

pub(super) fn prompt_pointer_gesture_armed() -> bool {
    DISPLAY_BUTTONS.with(|buttons| buttons.borrow().armed().is_some())
        || polkit_pointer_gesture_armed()
}

pub(super) fn settle_prompt_pointer_gestures(state: &DesktopState) {
    DISPLAY_BUTTONS.with(|buttons| {
        let mut buttons = buttons.borrow_mut();
        if buttons.armed().is_some_and(|target| {
            !display_confirmation_visible(state)
                || generation_state(state).display_prompt != Some((target.id, target.pending))
                || generation_state(state).display_surface != target.surface
                || target.outputs != prompt_output_layout(state)
        }) {
            buttons.cancel();
        }
    });
    settle_polkit_pointer_gesture(state);
}

pub(super) fn handle_display_confirmation_pointer(
    state: &mut DesktopState,
    button: u32,
    button_state: DesktopPointerButtonState,
) -> DesktopAction {
    if button != PRIMARY_POINTER_BUTTON {
        return DesktopAction::None;
    }
    let target = display_button_target(state);
    if button_state == DesktopPointerButtonState::Pressed {
        DISPLAY_POINTER_CLAIMED.with(|claimed| claimed.set(true));
        DISPLAY_BUTTONS.with(|buttons| buttons.borrow_mut().press(target));
        return DesktopAction::None;
    }
    let claimed = DISPLAY_POINTER_CLAIMED.with(|claimed| claimed.replace(false));
    let activated = DISPLAY_BUTTONS.with(|buttons| {
        buttons
            .borrow_mut()
            .release(if claimed { target.as_ref() } else { None })
    });
    activated.map_or(DesktopAction::None, |target| {
        resolve_display_confirmation(state, target.keep)
    })
}

pub(super) fn push_display_confirmation(
    elements: &mut Vec<SolidSceneElement>,
    state: &DesktopState,
) {
    if !display_confirmation_visible(state) {
        return;
    }
    let pending = matches!(state.display_change, DisplayChange::Pending { .. });
    let generation = generation_state(state);
    let (title, message, hint) = match state.display_change {
        DisplayChange::Pending {
            remaining_millis, ..
        } => (
            ui_static("Keep these settings?"),
            format!("Reverting in {} seconds", remaining_millis.div_ceil(1000)),
            ui_static("Tab: choose   Enter: confirm   Esc: revert"),
        ),
        DisplayChange::Finished { id, outcome } => match outcome {
            DisplayChangeOutcome::Reverted => (
                ui_static("Settings restored"),
                ui_static("The previous display settings are back.").to_owned(),
                ui_static("You can try another change in Settings."),
            ),
            DisplayChangeOutcome::Recovered => (
                ui_static("Display layout recovered"),
                ui_static("The displays available now have been arranged.").to_owned(),
                ui_static("Check Settings before trying another change."),
            ),
            DisplayChangeOutcome::ApplyFailed => (
                ui_static("Could not apply settings"),
                ui_static("The previous display settings are back.").to_owned(),
                ui_static("Try another mode or scale in Settings."),
            ),
            DisplayChangeOutcome::SaveFailed if generation.display_color.save_failed_id == id => (
                ui_static("Could not save settings"),
                if color_live_configuration_confirmed(state) {
                    ui_static("Previous display colors are active.")
                } else {
                    ui_static("Color rollback is not confirmed.")
                }
                .to_owned(),
                ui_static("Saved choices may be uncertain; check after restart."),
            ),
            DisplayChangeOutcome::SaveFailed => (
                ui_static("Settings kept; saving failed"),
                ui_static("The change is active for this session.").to_owned(),
                ui_static("It may not be remembered after restarting."),
            ),
            DisplayChangeOutcome::RecoveryFailed => (
                ui_static("Display recovery needs attention"),
                ui_static("Some displays could not be restored.").to_owned(),
                ui_static("Check display connections and reopen Settings."),
            ),
            DisplayChangeOutcome::Kept => return,
        },
        DisplayChange::Idle | DisplayChange::Saving { .. } => return,
    };
    for (index, output) in state.outputs.iter().copied().enumerate() {
        // Full-output input coverage and a prompt on each output keep both
        // pointer and keyboard operation independent of the new primary.
        let grid = OutputGrid::of(state, index);
        push_veil(
            elements,
            grid,
            output,
            display_confirmation_veil_rgba(),
            true,
        );
        let (panel, revert, keep) = display_confirmation_layout(output);
        let theme = shell_theme();
        skin::dialog(
            &mut ScenePainter::solids(elements, grid).claiming(Claim::Ground),
            &theme,
            area(panel),
            &panel_look(),
        );
        for (line, text) in [title, &message, hint].into_iter().enumerate() {
            let font = if line == 0 {
                heading_font()
            } else {
                detail_font()
            };
            push_text(
                elements,
                grid,
                font,
                &fitted_text(font, text, panel.width - 24),
                panel.x + 12,
                panel.y + 16 + i32::try_from(line).unwrap() * 28,
                text_rgba(),
            );
        }
        for (button, label, selected) in [
            (
                revert,
                if pending {
                    ui_static("Revert")
                } else {
                    ui_static("Close")
                },
                !generation.display_focus_keep,
            ),
            (keep, ui_static("Keep"), generation.display_focus_keep),
        ] {
            if label == ui_static("Keep") && !pending {
                continue;
            }
            let enabled = generation.display_controls_wait_micros == 0;
            let pressed = DISPLAY_BUTTONS.with(|buttons| {
                buttons.borrow().armed().is_some_and(|target| {
                    target.connector == state.displays[index].name
                        && target.keep == (label == ui_static("Keep"))
                        && button.contains(state.pointer)
                })
            });
            skin::button(
                &mut ScenePainter::solids(elements, grid),
                &theme,
                area(button),
                &plain_button_look().pressed(ink(panel_edge_rgba())).edge(
                    edge_width(),
                    ink(if selected && enabled {
                        seed_rgba()
                    } else {
                        panel_edge_rgba()
                    }),
                ),
                skin::State::REST.pressed(pressed && enabled),
            );
            push_button_label(
                elements,
                grid,
                label,
                button,
                if enabled {
                    text_rgba()
                } else {
                    panel_disabled_rgba()
                },
            );
        }
    }
}
