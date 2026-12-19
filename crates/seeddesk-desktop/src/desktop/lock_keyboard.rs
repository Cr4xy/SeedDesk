//! Layout recovery on the curtain, without exposing Settings or changing saved choices.
use super::*;
use seeddesk_ui::appearance::skin;

pub(super) fn lock_keyboard_choices(state: &DesktopState) -> Vec<KeyboardChoice> {
    let mut choices = Vec::new();
    for keyboard in [
        chosen_keyboard(state),
        Some(default_keyboard()),
        Some(KeyboardChoice {
            layout: "us".into(),
            ..KeyboardChoice::default()
        }),
    ]
    .into_iter()
    .flatten()
    {
        let variants: Vec<_> = keyboard.variant.split(',').collect();
        for (index, layout) in keyboard.layout.split(',').enumerate() {
            let choice = KeyboardChoice {
                layout: layout.into(),
                variant: variants.get(index).copied().unwrap_or_default().into(),
                options: keyboard.options.clone(),
            };
            if !choices.contains(&choice) {
                choices.push(choice);
            }
        }
    }
    choices
}

fn choice_label(choice: &KeyboardChoice) -> String {
    if choice.variant.is_empty() {
        choice.layout.to_uppercase()
    } else {
        format!("{} ({})", choice.layout.to_uppercase(), choice.variant)
    }
}

fn active_keyboard_label(state: &DesktopState) -> String {
    let Some(policy) = &state.keyboard.policy else {
        return "Preparing keyboard…".into();
    };
    let index = usize::try_from(state.keyboard.group).unwrap_or(0);
    let choice = KeyboardChoice {
        layout: policy.layout.split(',').nth(index).unwrap_or("?").into(),
        variant: policy
            .variant
            .split(',')
            .nth(index)
            .unwrap_or_default()
            .into(),
        options: String::new(),
    };
    let caps = if state.keyboard.caps_lock {
        " · Caps Lock"
    } else {
        ""
    };
    format!("{}{caps}", choice_label(&choice))
}

pub(super) fn lock_keyboard_label(state: &DesktopState) -> String {
    format!("Keyboard: {} · Change", active_keyboard_label(state))
}

/// Fixed rows open upwards, inside the output, over the prompt's other content.
pub(super) fn lock_keyboard_rows(state: &DesktopState) -> Vec<(Rect, KeyboardChoice)> {
    let _trusted = seeddesk_ui::appearance::TrustedSurface::enter();
    let Some(output) = lock_text_output(state)
        .and_then(|index| state.outputs.get(index))
        .copied()
    else {
        return Vec::new();
    };
    let Some(layout) = lock_layout(output) else {
        return Vec::new();
    };
    let choices = lock_keyboard_choices(state);
    let height = shell_metric(|s| s.lock_switch_user_height)
        .min(output.height / i32::try_from(choices.len()).unwrap_or(1).max(1));
    let top =
        (layout.keyboard.y - height * i32::try_from(choices.len()).unwrap_or(0)).max(output.y);
    choices
        .into_iter()
        .enumerate()
        .map(|(index, choice)| {
            (
                Rect {
                    x: layout.keyboard.x,
                    y: top + i32::try_from(index).unwrap_or(0) * height,
                    width: layout.keyboard.width,
                    height,
                },
                choice,
            )
        })
        .collect()
}

pub(super) fn lock_keyboard_hit(
    state: &DesktopState,
    point: Point,
) -> Option<(Rect, String, bool)> {
    let lock = generation_state(state).lock?;
    if lock.keyboard_open {
        if let Some((row, choice)) = lock_keyboard_rows(state)
            .into_iter()
            .find(|(row, _)| row.contains(point))
        {
            return Some((row, format!("Use {} keyboard", choice_label(&choice)), true));
        }
    }
    let layout = lock_layout(*state.outputs.get(lock_text_output(state)?)?)?;
    layout.keyboard.contains(point).then(|| {
        (
            layout.keyboard,
            lock_keyboard_label(state),
            lock.keyboard_settle_micros == 0,
        )
    })
}

/// The open list lights one row: whichever the pointer or the arrow keys moved
/// to last. Moving the pointer onto a row makes it the selection, so the arrow
/// keys and Enter go on from there.
pub(super) fn note_lock_keyboard_pointer(state: &mut DesktopState) {
    let Some(lock) = generation_state(state)
        .lock
        .filter(|lock| lock.keyboard_open)
    else {
        return;
    };
    let Some(index) = lock_keyboard_rows(state)
        .iter()
        .position(|(row, _)| row.contains(state.pointer))
    else {
        return;
    };
    if index != lock.keyboard_selected {
        update_generation_state(state, |generation| {
            generation.lock.as_mut().unwrap().keyboard_selected = index;
        });
    }
}

fn toggle(state: &mut DesktopState) {
    update_generation_state(state, |generation| {
        let lock = generation.lock.as_mut().unwrap();
        lock.keyboard_open = !lock.keyboard_open;
        lock.keyboard_selected = 0;
    });
}

pub(super) fn choose_lock_keyboard(
    state: &mut DesktopState,
    choice: KeyboardChoice,
) -> DesktopAction {
    // Changing a keyboard never sends characters typed on the previous one.
    let cancelled = cancel_lock_attempt(state);
    clear_lock_secret();
    set_held_key(None);
    update_generation_state(state, |generation| {
        generation.lock_keyboard = Some(choice);
        let lock = generation.lock.as_mut().unwrap();
        lock.typed = 0;
        lock.keyboard_open = false;
    });
    desktop_actions([cancelled, settle_keyboard(state)])
}

pub(super) fn handle_lock_keyboard_pointer(state: &mut DesktopState) -> Option<DesktopAction> {
    let lock = generation_state(state).lock?;
    if lock.keyboard_open {
        if let Some((_, choice)) = lock_keyboard_rows(state)
            .into_iter()
            .find(|(row, _)| row.contains(state.pointer))
        {
            return Some(choose_lock_keyboard(state, choice));
        }
    }
    let layout = lock_layout(*state.outputs.get(lock_text_output(state)?)?)?;
    if layout.keyboard.contains(state.pointer) {
        if lock.keyboard_settle_micros == 0 {
            toggle(state);
        }
        return Some(DesktopAction::None);
    }
    if lock.keyboard_open {
        toggle(state);
        return Some(DesktopAction::None);
    }
    None
}

pub(super) fn handle_lock_keyboard_key(
    state: &mut DesktopState,
    key: KeyPress,
) -> Option<DesktopAction> {
    let lock = generation_state(state).lock?;
    // A physical key independent of the current text layout.
    if key.evdev_code == 67 && modifiers_are_bare(key.modifiers) {
        // F9
        if lock.keyboard_settle_micros == 0 {
            toggle(state);
        }
        return Some(DesktopAction::None);
    }
    if !lock.keyboard_open {
        return None;
    }
    let choices = lock_keyboard_choices(state);
    match key.evdev_code {
        ESCAPE_EVDEV_CODE => toggle(state),
        RETURN_EVDEV_CODE | KEYPAD_ENTER_EVDEV_CODE => {
            if let Some(choice) = choices.get(lock.keyboard_selected) {
                return Some(choose_lock_keyboard(state, choice.clone()));
            }
        }
        UP_EVDEV_CODE | DOWN_EVDEV_CODE => update_generation_state(state, |generation| {
            let lock = generation.lock.as_mut().unwrap();
            lock.keyboard_selected = if key.evdev_code == UP_EVDEV_CODE {
                lock.keyboard_selected
                    .checked_sub(1)
                    .unwrap_or(choices.len().saturating_sub(1))
            } else {
                (lock.keyboard_selected + 1) % choices.len().max(1)
            };
        }),
        _ => {}
    }
    Some(DesktopAction::None)
}

pub(super) fn push_lock_keyboard(
    elements: &mut Vec<SolidSceneElement>,
    grid: OutputGrid,
    state: &DesktopState,
    output: Rect,
    lock: Lock,
) {
    let Some(layout) = lock_layout(output) else {
        return;
    };
    let ready = lock.keyboard_settle_micros == 0;
    let theme = shell_theme();
    skin::button(
        &mut ScenePainter::solids(elements, grid)
            .claiming(Claim::Ground)
            .edge_under_face(),
        &theme,
        area(layout.keyboard),
        &switch_user_look(),
        skin::State::REST.disabled(!ready),
    );
    let text = fitted_text(
        body_font(),
        &format!("{} (F9)", active_keyboard_label(state)),
        layout.keyboard.width - 16,
    );
    push_button_label(
        elements,
        grid,
        &text,
        layout.keyboard,
        if ready {
            text_rgba()
        } else {
            lock_dim_text_rgba()
        },
    );
    if lock.keyboard_open {
        for (index, (row, choice)) in lock_keyboard_rows(state).into_iter().enumerate() {
            skin::button(
                &mut ScenePainter::solids(elements, grid)
                    .claiming(Claim::Ground)
                    .edge_under_face(),
                &theme,
                area(row),
                &lock_choice_look(),
                skin::State::REST.selected(index == lock.keyboard_selected),
            );
            let text = fitted_text(
                body_font(),
                &format!("Use {} keyboard", choice_label(&choice)),
                row.width - 16,
            );
            push_button_label(elements, grid, &text, row, text_rgba());
        }
    }
}
