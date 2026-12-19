use super::*;

// Broker owns the seat and compiled keymap; this generation declares the policy
// (`manifest::desktop_policy` default overridden by `PersistentState::keyboard`). Restore applies
// it before input arrives; Settings' keyboard page updates it via the authenticated app-service
// relay using `DesktopAction::ConfigureKeyboard`.

pub(super) const KEYBOARD_SERVICE_VERSION: u32 = 1;

/// XKB silently drops groups beyond 4; rejecting early lets Settings report the limit.
pub(super) const MAX_KEYBOARD_LAYOUTS: usize = 4;

/// Allowed repeat delay range (ms): below 150 ms repeats during a normal tap; above 1000 ms is
/// effectively disabled (offered separately).
pub(super) const KEY_REPEAT_DELAY_MILLIS: std::ops::RangeInclusive<u32> = 150..=1000;

pub(super) const KEY_REPEAT_RATE_HZ: std::ops::RangeInclusive<u32> = 5..=50;

/// Max byte length per keyboard request field: comfortably fits 4 layouts/variants/options while
/// bounding input sent to the broker.
pub(super) const MAX_KEYBOARD_FIELD_BYTES: usize = 192;

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(tag = "operation", rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum KeyboardServiceRequest {
    Query {
        service: String,
        version: u32,
    },
    Set {
        service: String,
        version: u32,
        layout: String,
        variant: String,
        options: String,
    },
    /// Updates the keyboard only if it still matches `expected`, preventing Settings from
    /// overwriting concurrent changes made by another window since its last read.
    SetIfCurrent {
        service: String,
        version: u32,
        expected: KeyboardLayoutDeclaration,
        layout: String,
        variant: String,
        options: String,
    },
    Reset {
        service: String,
        version: u32,
    },
    /// Type through this input method from now on, or through none. An engine
    /// this desktop does not know how to start is refused.
    SetInputMethod {
        service: String,
        version: u32,
        engine: Option<String>,
    },
    QueryLayoutMemory {
        service: String,
        version: u32,
    },
    SetLayoutMemory {
        service: String,
        version: u32,
        mode: KeyboardLayoutMode,
    },
    QueryKeyRepeat {
        service: String,
        version: u32,
    },
    /// Repeat held keys like this from now on, or, with nothing, the way this
    /// desktop does by itself.
    SetKeyRepeat {
        service: String,
        version: u32,
        repeat: Option<KeyRepeatPolicy>,
    },
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(tag = "result", rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum KeyboardServiceReply {
    LayoutMemory {
        version: u32,
        mode: KeyboardLayoutMode,
        status: KeyboardLayoutMemoryStatus,
    },
    Keyboard {
        version: u32,
        /// The layout, variant, and option lists in force, exactly as XKB
        /// states them.
        layout: String,
        variant: String,
        options: String,
        chosen: bool,
        default_layout: String,
        default_variant: String,
        default_options: String,
        /// The input method chosen, by its service name, if one was.
        input_method: Option<String>,
        /// Whether text goes through it now rather than straight to the
        /// layout.
        input_method_active: bool,
    },
    /// A `set_if_current` that changed nothing, because the keyboard was no
    /// longer the one it was built on. These are the keyboard's fields now,
    /// for the window to build its change on again.
    ChangedElsewhere {
        version: u32,
        layout: String,
        variant: String,
        options: String,
        chosen: bool,
        default_layout: String,
        default_variant: String,
        default_options: String,
        input_method: Option<String>,
        input_method_active: bool,
    },
    KeyRepeat {
        version: u32,
        repeat: KeyRepeatPolicy,
        chosen: bool,
        default: KeyRepeatPolicy,
        /// The delays and rates a choice may name, inclusive.
        delay_millis: (u32, u32),
        rate_hz: (u32, u32),
    },
    Unavailable {
        version: u32,
        reason: String,
    },
}

/// Snapshot of chosen layout/variant/options used as the compare-and-swap precondition for
/// `set_if_current`. Deliberately excludes input method and active group since those change
/// independently.
#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct KeyboardLayoutDeclaration {
    pub(super) layout: String,
    pub(super) variant: String,
    pub(super) options: String,
    pub(super) chosen: bool,
    pub(super) default_layout: String,
    pub(super) default_variant: String,
    pub(super) default_options: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct KeyboardDeclaration {
    choice: Option<KeyboardChoice>,
    repeat: Option<KeyRepeatPolicy>,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq, Eq, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct KeyboardChoice {
    pub(super) layout: String,
    #[serde(default)]
    pub(super) variant: String,
    #[serde(default)]
    pub(super) options: String,
}

thread_local! {
    /// Process-local because it tracks what this process sent the broker's seat; reload restores
    /// re-declare and reset it.
    static ASKED_FOR: RefCell<Option<KeyboardDeclaration>> = const { RefCell::new(None) };
}

/// Returns the user's chosen keyboard (or `None`); called on every event including pointer motion,
/// so it reads directly from typed durable settings.
pub(super) fn chosen_keyboard(state: &DesktopState) -> Option<KeyboardChoice> {
    persistent_state(state).keyboard.clone()
}

pub(super) fn chosen_key_repeat(state: &DesktopState) -> Option<KeyRepeatPolicy> {
    persistent_state(state).key_repeat
}

/// How held keys repeat in this session: the person's choice, or this
/// desktop's own schedule. Clients and the shell's own fields both follow it.
pub(super) fn effective_key_repeat(state: &DesktopState) -> KeyRepeatPolicy {
    chosen_key_repeat(state).unwrap_or(DESKTOP_KEY_REPEAT_POLICY)
}

/// Only new choices are held to UI bounds; older persisted values are still honoured if the broker
/// accepts them.
pub(super) fn key_repeat_choice_offered(repeat: KeyRepeatPolicy) -> bool {
    match repeat {
        KeyRepeatPolicy::Disabled => true,
        KeyRepeatPolicy::Enabled {
            delay_millis,
            rate_hz,
        } => {
            KEY_REPEAT_DELAY_MILLIS.contains(&delay_millis) && KEY_REPEAT_RATE_HZ.contains(&rate_hz)
        }
    }
}

pub(super) fn default_keyboard() -> KeyboardChoice {
    let keyboard = desktop_policy().keyboard;
    KeyboardChoice {
        layout: keyboard.layout,
        variant: keyboard.variant,
        options: keyboard.options,
    }
}

/// Builds the broker `KeyboardPolicy` from manifest defaults, overlaying only the three chosen
/// layout fields and repeat so manifest model/rules updates apply automatically.
pub(super) fn keyboard_policy_for(
    choice: Option<&KeyboardChoice>,
    repeat: Option<KeyRepeatPolicy>,
) -> KeyboardPolicy {
    let mut declared = desktop_policy().keyboard;
    if let Some(repeat) = repeat {
        declared.repeat = repeat;
    }
    let Some(choice) = choice else {
        return declared;
    };
    KeyboardPolicy {
        layout: choice.layout.clone(),
        variant: choice.variant.clone(),
        options: choice.options.clone(),
        ..declared
    }
}

fn effective_declaration(state: &DesktopState) -> KeyboardDeclaration {
    KeyboardDeclaration {
        choice: effective_keyboard_choice(state),
        repeat: chosen_key_repeat(state),
    }
}

/// Emits a broker keyboard update only when the effective declaration changed from what this
/// process last requested; Restore handles initial setup, while ordinary paths handle Settings
/// changes and lock-screen recovery end.
pub(super) fn settle_keyboard(state: &DesktopState) -> DesktopAction {
    let chosen = effective_declaration(state);
    ASKED_FOR.with(|asked| {
        let mut asked = asked.borrow_mut();
        if asked.as_ref() == Some(&chosen) {
            return DesktopAction::None;
        }
        let asked_for_nothing_yet = asked.is_none();
        *asked = Some(chosen.clone());
        if asked_for_nothing_yet && chosen == KeyboardDeclaration::default() {
            // Broker adopts the worker with manifest defaults so skip the initial round-trip, but
            // record it so a later reset still reaches the broker.
            return DesktopAction::None;
        }
        DesktopAction::ConfigureKeyboard {
            keyboard: keyboard_policy_for(chosen.choice.as_ref(), chosen.repeat),
        }
    })
}

#[cfg(test)]
pub(super) fn forget_keyboard_asked_for() {
    ASKED_FOR.with(|asked| *asked.borrow_mut() = None);
}

/// Restrict to safe XKB registry characters because layout names reach libxkbcommon include paths.
fn keyboard_field_is_spellable(value: &str) -> bool {
    value.len() <= MAX_KEYBOARD_FIELD_BYTES
        && value
            .chars()
            .all(|character| character.is_ascii_alphanumeric() || "_-+:,().".contains(character))
}

/// Validates request shape only; actual keymap compilation is done by libxkbcommon in the broker,
/// which keeps the previous active keyboard if compilation fails.
pub(super) fn validated_keyboard_choice(
    layout: &str,
    variant: &str,
    options: &str,
) -> Result<KeyboardChoice, String> {
    if layout.is_empty() {
        return Err("No layout was chosen. Pick a layout, then try again.".to_owned());
    }
    for value in [layout, variant, options] {
        if !keyboard_field_is_spellable(value) {
            return Err(
                "That layout name is not one this machine could look up. Pick a layout from the \
                 list, then try again."
                    .to_owned(),
            );
        }
    }
    let layouts = layout.split(',').count();
    if layouts > MAX_KEYBOARD_LAYOUTS {
        return Err(format!(
            "A keyboard can hold {MAX_KEYBOARD_LAYOUTS} layouts at once. Remove one, then try \
             again."
        ));
    }
    if !variant.is_empty() && variant.split(',').count() > layouts {
        return Err(
            "There are more variants than layouts. Choose the layouts again, then try again."
                .to_owned(),
        );
    }
    Ok(KeyboardChoice {
        layout: layout.to_owned(),
        variant: variant.to_owned(),
        options: options.to_owned(),
    })
}

fn keyboard_reply(request: u64, reply: KeyboardServiceReply) -> DesktopAction {
    json_service_reply(request, reply)
}

fn keyboard_unavailable(request: u64, reason: impl Into<String>) -> DesktopAction {
    keyboard_reply(
        request,
        KeyboardServiceReply::Unavailable {
            version: KEYBOARD_SERVICE_VERSION,
            reason: reason.into(),
        },
    )
}

fn current_keyboard_declaration(state: &DesktopState) -> KeyboardLayoutDeclaration {
    let chosen = chosen_keyboard(state);
    let default = default_keyboard();
    let keyboard = chosen.clone().unwrap_or_else(|| default.clone());
    KeyboardLayoutDeclaration {
        layout: keyboard.layout,
        variant: keyboard.variant,
        options: keyboard.options,
        chosen: chosen.is_some(),
        default_layout: default.layout,
        default_variant: default.variant,
        default_options: default.options,
    }
}

fn keyboard_state_reply(request: u64, state: &DesktopState) -> DesktopAction {
    keyboard_reply(request, keyboard_state(state, false))
}

/// The keyboard the desktop now wants, as an ordinary answer or as the
/// answer to a change built on a keyboard it no longer has.
fn keyboard_state(state: &DesktopState, changed_elsewhere: bool) -> KeyboardServiceReply {
    let KeyboardLayoutDeclaration {
        layout,
        variant,
        options,
        chosen,
        default_layout,
        default_variant,
        default_options,
    } = current_keyboard_declaration(state);
    let input_method = chosen_input_method(state);
    let version = KEYBOARD_SERVICE_VERSION;
    let input_method_active = input_method.is_some_and(|choice| choice.active);
    let input_method = input_method.map(|choice| choice.engine.service_name().to_owned());
    if changed_elsewhere {
        KeyboardServiceReply::ChangedElsewhere {
            version,
            layout,
            variant,
            options,
            chosen,
            default_layout,
            default_variant,
            default_options,
            input_method,
            input_method_active,
        }
    } else {
        KeyboardServiceReply::Keyboard {
            version,
            layout,
            variant,
            options,
            chosen,
            default_layout,
            default_variant,
            default_options,
            input_method,
            input_method_active,
        }
    }
}

fn install_keyboard_choice(
    state: &mut DesktopState,
    request: u64,
    layout: &str,
    variant: &str,
    options: &str,
) -> DesktopAction {
    match validated_keyboard_choice(layout, variant, options) {
        Ok(choice) => {
            update_persistent_state(state, |persistent| {
                persistent.keyboard = Some(choice.clone());
            });
            desktop_actions([settle_keyboard(state), keyboard_state_reply(request, state)])
        }
        Err(reason) => keyboard_unavailable(request, reason),
    }
}

/// Handles requests arriving only from an authenticated Settings launch; policy here decides
/// authorization and persistence, then emits the generic broker keyboard declaration.
pub(super) fn handle_keyboard_service_request(
    state: &mut DesktopState,
    request: u64,
    body: Vec<u8>,
    descriptor: bool,
) -> DesktopAction {
    let Ok(call) = serde_json::from_slice::<KeyboardServiceRequest>(&body) else {
        return keyboard_unavailable(
            request,
            "Settings sent a request this desktop does not understand. Close and reopen \
             Settings, then try again.",
        );
    };
    let (service, version) = match &call {
        KeyboardServiceRequest::Query { service, version }
        | KeyboardServiceRequest::Reset { service, version }
        | KeyboardServiceRequest::Set {
            service, version, ..
        }
        | KeyboardServiceRequest::SetIfCurrent {
            service, version, ..
        }
        | KeyboardServiceRequest::SetInputMethod {
            service, version, ..
        }
        | KeyboardServiceRequest::QueryLayoutMemory { service, version }
        | KeyboardServiceRequest::SetLayoutMemory {
            service, version, ..
        }
        | KeyboardServiceRequest::QueryKeyRepeat { service, version }
        | KeyboardServiceRequest::SetKeyRepeat {
            service, version, ..
        } => (service.as_str(), *version),
    };
    if descriptor || service != KEYBOARD_SERVICE || version != KEYBOARD_SERVICE_VERSION {
        return keyboard_unavailable(
            request,
            "Settings and this desktop do not agree about changing the keyboard. Close \
             and reopen Settings, then try again.",
        );
    }
    match call {
        KeyboardServiceRequest::QueryLayoutMemory { .. } => {
            keyboard_layout_memory_reply(request, state)
        }
        KeyboardServiceRequest::SetLayoutMemory { mode, .. } => {
            if keyboard_layout_mode(state) != mode {
                update_persistent_state(state, |persistent| persistent.keyboard_layout_mode = mode);
            }
            let observation = KeyboardLayoutObservation::of(state);
            let action = settle_keyboard_layout_memory(state, observation, false);
            desktop_actions([action, keyboard_layout_memory_reply(request, state)])
        }
        KeyboardServiceRequest::QueryKeyRepeat { .. } => key_repeat_reply(request, state),
        KeyboardServiceRequest::SetKeyRepeat { repeat, .. } => {
            if repeat.is_some_and(|repeat| !key_repeat_choice_offered(repeat)) {
                return keyboard_unavailable(
                    request,
                    "That repeat delay or speed is outside what this desktop offers. Move the \
                     sliders back into range, then try again.",
                );
            }
            update_persistent_state(state, |persistent| persistent.key_repeat = repeat);
            desktop_actions([settle_keyboard(state), key_repeat_reply(request, state)])
        }
        KeyboardServiceRequest::Query { .. } => keyboard_state_reply(request, state),
        KeyboardServiceRequest::Reset { .. } => {
            update_persistent_state(state, |persistent| persistent.keyboard = None);
            desktop_actions([settle_keyboard(state), keyboard_state_reply(request, state)])
        }
        KeyboardServiceRequest::Set {
            layout,
            variant,
            options,
            ..
        } => install_keyboard_choice(state, request, &layout, &variant, &options),
        // The comparison and the write are one turn of this handler, so no
        // other window's change can land between them.
        KeyboardServiceRequest::SetIfCurrent {
            expected,
            layout,
            variant,
            options,
            ..
        } => {
            if expected != current_keyboard_declaration(state) {
                return keyboard_reply(request, keyboard_state(state, true));
            }
            install_keyboard_choice(state, request, &layout, &variant, &options)
        }
        KeyboardServiceRequest::SetInputMethod { engine, .. } => {
            let engine = match engine.as_deref().map(InputMethodEngine::from_service_name) {
                None => None,
                Some(Some(engine)) => Some(engine),
                Some(None) => {
                    return keyboard_unavailable(
                        request,
                        "This desktop cannot start that input method. Choose one Keyboard \
                         Control offers, then try again.",
                    )
                }
            };
            choose_input_method(state, engine);
            desktop_actions([
                settle_input_method(state),
                keyboard_state_reply(request, state),
            ])
        }
    }
}

fn key_repeat_reply(request: u64, state: &DesktopState) -> DesktopAction {
    keyboard_reply(
        request,
        KeyboardServiceReply::KeyRepeat {
            version: KEYBOARD_SERVICE_VERSION,
            repeat: effective_key_repeat(state),
            chosen: chosen_key_repeat(state).is_some(),
            default: DESKTOP_KEY_REPEAT_POLICY,
            delay_millis: (
                *KEY_REPEAT_DELAY_MILLIS.start(),
                *KEY_REPEAT_DELAY_MILLIS.end(),
            ),
            rate_hz: (*KEY_REPEAT_RATE_HZ.start(), *KEY_REPEAT_RATE_HZ.end()),
        },
    )
}

fn keyboard_layout_memory_reply(request: u64, state: &DesktopState) -> DesktopAction {
    let mode = keyboard_layout_mode(state);
    let status = if mode == KeyboardLayoutMode::Global {
        KeyboardLayoutMemoryStatus::Global
    } else {
        let status = generation_state(state).keyboard_layout_memory.status;
        if status == KeyboardLayoutMemoryStatus::Global {
            KeyboardLayoutMemoryStatus::NoKeyboard
        } else {
            status
        }
    };
    keyboard_reply(
        request,
        KeyboardServiceReply::LayoutMemory {
            version: KEYBOARD_SERVICE_VERSION,
            mode,
            status,
        },
    )
}

/// A lock-screen recovery choice lasts only until the curtain is lifted.
pub(super) fn effective_keyboard_choice(state: &DesktopState) -> Option<KeyboardChoice> {
    let generation = generation_state(state);
    if generation.locked() {
        if let Some(choice) = &generation.lock_keyboard {
            return Some(choice.clone());
        }
    }
    chosen_keyboard(state)
}

pub(super) fn restored_keyboard(state: &DesktopState) -> KeyboardPolicy {
    let chosen = effective_declaration(state);
    ASKED_FOR.with(|asked| *asked.borrow_mut() = Some(chosen.clone()));
    keyboard_policy_for(chosen.choice.as_ref(), chosen.repeat)
}

pub(super) fn declaration_checkpoint() -> Option<KeyboardDeclaration> {
    ASKED_FOR.with(|asked| asked.borrow().clone())
}
pub(super) fn restore_declaration(checkpoint: Option<KeyboardDeclaration>) {
    ASKED_FOR.with(|asked| *asked.borrow_mut() = checkpoint);
}
