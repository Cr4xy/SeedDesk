use super::*;
use seeddesk_ui::appearance::skin;

pub(super) const POLKIT_PROMPT_DRAW: WidgetSite = widget_site!(Draw);

thread_local! {
    static POLKIT_BUTTONS: RefCell<ButtonInteraction<PolkitButtonTarget>> = const { RefCell::new(ButtonInteraction::new()) };
    static POLKIT_POINTER_CLAIMED: Cell<bool> = const { Cell::new(false) };
    static POLKIT_SHIELD_KEYS: RefCell<Vec<u32>> = const { RefCell::new(Vec::new()) };
    static POLKIT_PASTE_READS: RefCell<BTreeSet<u64>> = const { RefCell::new(BTreeSet::new()) };
    static POLKIT_PASTE: Cell<Option<PolkitPasteReceipt>> = const { Cell::new(None) };
    static POLKIT_PHYSICAL_KEYS: RefCell<BTreeSet<u32>> = const { RefCell::new(BTreeSet::new()) };
    static POLKIT_ARRIVAL: Cell<Option<(u64, u64, Instant)>> = const { Cell::new(None) };
}

pub(super) fn polkit_settle_wait(prompt: &PolkitPrompt) -> Option<Duration> {
    POLKIT_ARRIVAL.with(|arrival| {
        let mut current = arrival.get();
        if current.is_none_or(|(request, conversation, _)| {
            request != prompt.broker_request || conversation != prompt.conversation
        }) {
            current = Some((prompt.broker_request, prompt.conversation, keyboard_now()));
            arrival.set(current);
        }
        current
            .and_then(|(_, _, at)| (at + BAR_SETTLE).checked_duration_since(keyboard_now()))
            .filter(|wait| !wait.is_zero())
    })
}

const PANEL_WIDTH: i32 = 700;
/// Tall enough for the request's statements, a few of the authentication
/// method's own messages, the credential row and the status line under it.
const PANEL_HEIGHT: i32 = 480;
const PANEL_MARGIN: i32 = 20;
const PANEL_PADDING: i32 = 28;
const FIELD_HEIGHT: i32 = 48;
const BUTTON_HEIGHT: i32 = 42;
const BUTTON_WIDTH: i32 = 170;
const BUTTON_GAP: i32 = 14;
const PASTE_WIDTH: i32 = 120;
/// Between the credential row and the status line under it, and between
/// that line and the buttons.
const STATUS_GAP: i32 = 6;
const LINE_GAP: i32 = 7;

fn relay_answer(request: u64, answer: crate::polkit::RelayAnswer) -> DesktopAction {
    json_service_reply(request, answer)
}

fn relay_cancel(request: u64) -> DesktopAction {
    relay_answer(
        request,
        crate::polkit::RelayAnswer::Cancel {
            version: crate::polkit::RELAY_VERSION,
        },
    )
}

/// Handles a service-relay packet the broker proved came from this exact
/// active generation. Ordinary application packets never reach this decoder.
pub(super) fn handle_polkit_service_request(
    state: &mut DesktopState,
    request: u64,
    application_id: String,
    application_instance: DesktopApplicationInstance,
    origin: DesktopServiceOrigin,
    body: Vec<u8>,
    descriptor: bool,
) -> DesktopAction {
    let Ok(call) = serde_json::from_slice::<crate::polkit::RelayCall>(&body) else {
        return relay_cancel(request);
    };
    match call {
        crate::polkit::RelayCall::AgentProbe { version }
            if version == crate::polkit::RELAY_VERSION && !descriptor =>
        {
            relay_answer(
                request,
                crate::polkit::RelayAnswer::Ready {
                    version: crate::polkit::RELAY_VERSION,
                },
            )
        }
        crate::polkit::RelayCall::Authentication {
            version,
            conversation,
            process_pid,
            process_start_ticks,
            action,
            account,
            prompt,
            notes,
            info_only,
            factor_error,
        } if version == crate::polkit::RELAY_VERSION
            && !descriptor
            && origin.delegated.as_ref().is_some_and(|process| {
                process.pid == process_pid
                    && process.start_ticks == process_start_ticks
                    && process_start_ticks != 0
            })
            && valid_polkit_prompt_parts(
                conversation,
                &application_id,
                application_instance,
                &origin,
                (&action, &account, &prompt, &notes),
            ) =>
        {
            let generation = generation_state(state);
            if generation.authentication.is_some() || polkit_conflicting_modal(&generation) {
                crate::polkit::clear_secret(Some(conversation));
                return relay_cancel(request);
            }
            let output = state
                .outputs
                .iter()
                .position(|output| {
                    output.contains(state.pointer) && output_supports_polkit_prompt(*output)
                })
                .or_else(|| {
                    state
                        .outputs
                        .iter()
                        .position(|output| output_supports_polkit_prompt(*output))
                });
            let Some(output) = output else {
                crate::polkit::clear_secret(Some(conversation));
                return relay_cancel(request);
            };
            let restore_focus = state.focused_window;
            install_authentication_prompt(
                state,
                PolkitPrompt {
                    retired_recipient: RetiredRecipient,
                    broker_request: request,
                    conversation,
                    credential_revision: 0,
                    info_only,
                    factor_error,
                    paste_error: None,
                    application_id,
                    application_instance,
                    origin,
                    action,
                    account,
                    prompt,
                    notes,
                    output,
                    restore_focus,
                },
            );
            DesktopAction::None
        }
        crate::polkit::RelayCall::AuthenticationUpdate {
            version,
            conversation,
            process_pid,
            process_start_ticks,
            prompt: caption,
            notes,
            info_only,
            factor_error,
        } if version == crate::polkit::RELAY_VERSION && !descriptor => {
            let generation = generation_state(state);
            let Some(current) = generation.authentication.as_ref().filter(|current| {
                !generation.locked()
                    && current.conversation == conversation
                    && current.broker_request != request
                    && current.application_id == application_id
                    && current.application_instance == application_instance
                    && current.origin == origin
                    && origin.delegated.as_ref().is_some_and(|subject| {
                        subject.pid == process_pid && subject.start_ticks == process_start_ticks
                    })
                    && valid_polkit_prompt_parts(
                        conversation,
                        &application_id,
                        application_instance,
                        &origin,
                        (&current.action, &current.account, &caption, &notes),
                    )
            }) else {
                return relay_cancel(request);
            };
            let changed = current.info_only != info_only || current.prompt != caption;
            let broker_request = current.broker_request;
            invalidate_polkit_paste(state);
            if changed {
                crate::polkit::clear_secret(Some(conversation));
                if !info_only {
                    crate::polkit::begin_secret(conversation);
                }
                set_held_key(None);
                cancel_pending_slow_key();
                POLKIT_BUTTONS.with(|buttons| buttons.borrow_mut().cancel());
                POLKIT_ARRIVAL.with(|arrival| {
                    arrival.set(Some((broker_request, conversation, keyboard_now())))
                });
            }
            update_generation_state(state, |generation| {
                let current = generation.authentication.as_mut().unwrap();
                current.prompt = caption;
                current.notes = notes;
                current.info_only = info_only;
                current.factor_error = factor_error;
            });
            relay_answer(
                request,
                crate::polkit::RelayAnswer::Ready {
                    version: crate::polkit::RELAY_VERSION,
                },
            )
        }
        _ => relay_cancel(request),
    }
}

pub(super) fn install_authentication_prompt(state: &mut DesktopState, prompt: PolkitPrompt) {
    if prompt.info_only {
        crate::polkit::clear_secret(None);
    } else {
        crate::polkit::begin_private_secret(secret_owner(&prompt));
    }
    reset_authentication_input(&prompt);
    set_tray_menu(None);
    end_desktop_rename(RenameEnd::LeftBehind);
    let conversation = prompt.conversation;
    update_generation_state(state, |generation| {
        generation.authentication = Some(prompt);
        generation.menu_output = None;
        generation.settings = None;
        generation.calendar = None;
        generation.time_settings = None;
        generation.notification_center = None;
        generation.warning_window = None;
        generation.desktop_menu = None;
        generation.bar_menu = None;
        generation.window_menu = None;
        generation.notifications.popups.clear();
    });
    state.focused_window = None;
    crate::polkit::admit_prompt(conversation);
}

/// Where the typed credential of `prompt` waits until it is submitted.
pub(super) fn secret_owner(prompt: &PolkitPrompt) -> crate::polkit::SecretOwner {
    crate::polkit::SecretOwner::Polkit(prompt.conversation)
}

/// Revoke held presses, repeats, delayed keys, pastes and pointer targets at
/// every question and step transition, before a new action can appear.
pub(super) fn reset_authentication_input(prompt: &PolkitPrompt) {
    set_held_key(None);
    cancel_pending_slow_key();
    POLKIT_PASTE.with(|pending| pending.set(None));
    POLKIT_BUTTONS.with(|buttons| buttons.borrow_mut().cancel());
    POLKIT_PHYSICAL_KEYS.with(|physical| {
        POLKIT_SHIELD_KEYS.with(|shield| {
            let mut shield = shield.borrow_mut();
            for code in physical.borrow().iter() {
                if !shield.contains(code) {
                    shield.push(*code);
                }
            }
        })
    });
    POLKIT_ARRIVAL.with(|arrival| {
        arrival.set(Some((
            prompt.broker_request,
            prompt.conversation,
            keyboard_now(),
        )))
    });
}

fn valid_polkit_prompt_parts(
    conversation: u64,
    application_id: &str,
    application_instance: DesktopApplicationInstance,
    origin: &DesktopServiceOrigin,
    text: (&str, &str, &str, &[String]),
) -> bool {
    let (action, account, prompt, notes) = text;
    let valid_text = |text: &str, maximum: usize| {
        !text.is_empty()
            && text.len() <= maximum
            && !text.chars().any(char::is_control)
            && text.trim() == text
    };
    let valid_instance = match application_instance {
        DesktopApplicationInstance::Launch { serial } => serial != 0,
        DesktopApplicationInstance::Process { pid, start_ticks } => pid != 0 && start_ticks != 0,
    };
    conversation != 0
        && request_application_id_is_bounded(application_id)
        && valid_instance
        && origin.is_bounded()
        && valid_text(action, crate::polkit::MAX_DISPLAY_TEXT_BYTES)
        && valid_text(account, crate::polkit::MAX_ACCOUNT_BYTES)
        && valid_text(prompt, crate::polkit::MAX_DISPLAY_TEXT_BYTES)
        && notes.len() <= crate::polkit::MAX_PAM_NOTES
        && notes
            .iter()
            .all(|note| valid_text(note, crate::polkit::MAX_DISPLAY_TEXT_BYTES))
}

fn request_application_id_is_bounded(application_id: &str) -> bool {
    !application_id.is_empty()
        && application_id.len() <= 256
        && !application_id.chars().any(char::is_control)
}

/// Hands keyboard focus back after authentication, falling back to the front-most window rather
/// than none if the prior window closed (e.g. a retired file prompt) while the dialog stood.
fn restore_authentication_focus(state: &mut DesktopState, restore: Option<u64>) {
    state.focused_window = restore
        .filter(|window| {
            state.windows.iter().any(|candidate| {
                candidate.id == *window && candidate.mapped && candidate.presentation.shown
            })
        })
        .or_else(|| topmost_shown_window(state));
}

pub(super) fn take_polkit_prompt(state: &mut DesktopState) -> Option<PolkitPrompt> {
    let mut generation = owned_generation_state(state);
    let prompt = generation.authentication.take();
    POLKIT_PASTE.with(|pending| pending.set(None));
    if prompt.is_some() {
        cancel_pending_slow_key();
    }
    POLKIT_BUTTONS.with(|buttons| buttons.borrow_mut().cancel());
    POLKIT_ARRIVAL.with(|arrival| arrival.set(None));
    write_generation_state(state, generation);
    if let Some(prompt) = prompt.as_ref() {
        restore_authentication_focus(state, prompt.restore_focus);
    }
    prompt
}

pub(super) fn cancel_polkit_prompt(state: &mut DesktopState) -> DesktopAction {
    let Some(prompt) = take_polkit_prompt(state) else {
        crate::polkit::clear_secret(None);
        return DesktopAction::None;
    };
    set_held_key(None);
    crate::polkit::clear_private_secret(Some(secret_owner(&prompt)));
    relay_cancel(prompt.broker_request)
}

pub(super) fn submit_polkit_prompt(state: &mut DesktopState) -> DesktopAction {
    if generation_state(state)
        .authentication
        .as_ref()
        .is_none_or(|prompt| {
            prompt.info_only
                || !polkit_prompt_input_ready(state, prompt)
                || polkit_settle_wait(prompt).is_some()
        })
    {
        return DesktopAction::None;
    }
    let Some(prompt) = take_polkit_prompt(state) else {
        return DesktopAction::None;
    };
    set_held_key(None);
    relay_answer(
        prompt.broker_request,
        crate::polkit::RelayAnswer::Submit {
            version: crate::polkit::RELAY_VERSION,
        },
    )
}

pub(super) fn polkit_service_request_closed(
    state: &mut DesktopState,
    request: u64,
) -> DesktopAction {
    if generation_state(state)
        .authentication
        .as_ref()
        .is_some_and(|prompt| prompt.broker_request == request)
    {
        let _ = take_polkit_prompt(state).map(|prompt| {
            crate::polkit::clear_private_secret(Some(secret_owner(&prompt)));
        });
        set_held_key(None);
    }
    DesktopAction::None
}

/// Replacements never revive a prior process's auth conversation; drop state before starting the
/// new agent.
pub(super) fn discard_restored_polkit_prompt(state: &mut DesktopState) {
    crate::polkit::clear_secret(None);
    let _ = take_polkit_prompt(state);
}

pub(super) fn settle_polkit_prompt(state: &mut DesktopState) {
    let Some(prompt) = generation_state(state).authentication.clone() else {
        return;
    };
    if !polkit_prompt_input_ready(state, &prompt) && polkit_prompt_paste_pending(&prompt) {
        invalidate_polkit_paste(state);
    }
    if !state
        .outputs
        .get(prompt.output)
        .is_some_and(|output| output_supports_polkit_prompt(*output))
    {
        let replacement = state
            .outputs
            .iter()
            .position(|output| {
                output.contains(state.pointer) && output_supports_polkit_prompt(*output)
            })
            .or_else(|| {
                state
                    .outputs
                    .iter()
                    .position(|output| output_supports_polkit_prompt(*output))
            });
        if let Some(replacement) = replacement {
            update_generation_state(state, |generation| {
                if let Some(prompt) = generation.authentication.as_mut() {
                    prompt.output = replacement;
                }
            });
        }
    }
}

#[derive(Clone, Copy)]
struct PolkitPasteReceipt {
    request: u64,
    broker_request: u64,
    conversation: u64,
    revision: u64,
}

pub(super) fn invalidate_polkit_paste(state: &mut DesktopState) {
    POLKIT_PASTE.with(|pending| pending.set(None));
    update_generation_state(state, |generation| {
        if let Some(prompt) = generation.authentication.as_mut() {
            prompt.credential_revision = prompt.credential_revision.wrapping_add(1);
            prompt.paste_error = None;
        }
    });
}

/// Includes invalidated reads: their contents must still reach the wiping
/// recipient when the broker eventually delivers them.
pub(super) fn polkit_paste_read_owned(request: u64) -> bool {
    POLKIT_PASTE_READS.with(|reads| reads.borrow().contains(&request))
}

#[cfg(test)]
pub(super) fn polkit_paste_pending(request: u64) -> bool {
    POLKIT_PASTE.with(|pending| {
        pending
            .get()
            .is_some_and(|receipt| receipt.request == request)
    })
}

pub(super) fn polkit_prompt_paste_pending(prompt: &PolkitPrompt) -> bool {
    POLKIT_PASTE.with(|pending| {
        pending.get().is_some_and(|receipt| {
            receipt.broker_request == prompt.broker_request
                && receipt.conversation == prompt.conversation
                && receipt.revision == prompt.credential_revision
        })
    })
}

/// Shared by the explicit Paste control and the two ordinary paste chords.
/// Only an already settled, currently routed credential field may request it.
pub(super) fn paste_into_polkit_prompt(state: &mut DesktopState) -> DesktopAction {
    let Some(prompt) = generation_state(state).authentication.clone() else {
        return DesktopAction::None;
    };
    if prompt.info_only
        || !polkit_prompt_input_ready(state, &prompt)
        || polkit_settle_wait(&prompt).is_some()
    {
        return DesktopAction::None;
    }
    invalidate_polkit_paste(state);
    let revision = generation_state(state)
        .authentication
        .as_ref()
        .unwrap()
        .credential_revision;
    let request = NEXT_CLIPBOARD_REQUEST.with(|next| {
        let request = next.get().max(1);
        next.set(request.wrapping_add(1).max(1));
        request
    });
    POLKIT_PASTE_READS.with(|reads| {
        reads.borrow_mut().insert(request);
    });
    POLKIT_PASTE.with(|pending| {
        pending.set(Some(PolkitPasteReceipt {
            request,
            broker_request: prompt.broker_request,
            conversation: prompt.conversation,
            revision,
        }))
    });
    DesktopAction::ReadClipboard {
        request,
        mime_types: PLAIN_TEXT_MIME_TYPES
            .iter()
            .map(|mime| (*mime).to_owned())
            .collect(),
    }
}

/// Always wipe content even if no longer targeted; paste must never auto-submit.
pub(super) fn accept_polkit_paste(
    state: &mut DesktopState,
    request: u64,
    mut content: Option<ClipboardText>,
) {
    POLKIT_PASTE_READS.with(|reads| {
        reads.borrow_mut().remove(&request);
    });
    let receipt = POLKIT_PASTE.with(|pending| {
        if pending
            .get()
            .is_some_and(|receipt| receipt.request == request)
        {
            pending.take()
        } else {
            None
        }
    });
    let prompt = generation_state(state).authentication.clone();
    if let (Some(receipt), Some(prompt)) = (receipt, prompt) {
        if receipt.broker_request == prompt.broker_request
            && receipt.conversation == prompt.conversation
            && receipt.revision == prompt.credential_revision
            && !prompt.info_only
            && polkit_prompt_input_ready(state, &prompt)
            && polkit_settle_wait(&prompt).is_none()
        {
            let inserted = content.as_ref().is_some_and(|content| {
                PLAIN_TEXT_MIME_TYPES.contains(&content.mime_type.as_str())
                    && crate::polkit::paste_private_secret(secret_owner(&prompt), &content.text)
            });
            invalidate_polkit_paste(state);
            if !inserted {
                update_generation_state(state, |generation| {
                    generation.authentication.as_mut().unwrap().paste_error = Some(
                        "The clipboard could not be pasted into this password field. Type the password or copy it again.".to_owned());
                });
            }
        }
    }
    if let Some(content) = content.as_mut() {
        seeddesk_core::authentication::wipe(&mut content.text);
    }
}

// Linux KEY_INSERT, alongside Ctrl+V as a deliberate incoming paste.
const POLKIT_INSERT_EVDEV_CODE: u32 = 110;

enum PolkitCredentialKey {
    Paste,
    Submit,
    Backspace,
    Clear,
    Character(char),
}

fn polkit_credential_key(key: &KeyPress) -> Option<PolkitCredentialKey> {
    if key.broker_owned {
        return None;
    }
    if !key.modifiers.logo
        && !key.modifiers.alt
        && ((key.modifiers.ctrl && !key.modifiers.shift && key.evdev_code == PASTE_EVDEV_CODE)
            || (key.modifiers.shift
                && !key.modifiers.ctrl
                && key.evdev_code == POLKIT_INSERT_EVDEV_CODE))
    {
        return Some(PolkitCredentialKey::Paste);
    }
    Some(match key.evdev_code {
        RETURN_EVDEV_CODE | KEYPAD_ENTER_EVDEV_CODE => PolkitCredentialKey::Submit,
        BACKSPACE_EVDEV_CODE => PolkitCredentialKey::Backspace,
        CLEAR_LINE_EVDEV_CODE if key.modifiers.ctrl => PolkitCredentialKey::Clear,
        _ if !key.modifiers.logo && !key.modifiers.ctrl && !key.modifiers.alt => {
            PolkitCredentialKey::Character(key.text.filter(|character| !character.is_control())?)
        }
        _ => return None,
    })
}

/// Judge physical credential presses before Slow Keys can defer them beyond
/// the arrival guard. Keep the matching release even after the prompt closes.
pub(super) fn polkit_shield_key(state: &DesktopState, key: &KeyPress) -> bool {
    POLKIT_PHYSICAL_KEYS.with(|keys| {
        let mut keys = keys.borrow_mut();
        if key.state == ShortcutKeyState::Released {
            keys.remove(&key.evdev_code);
        } else {
            keys.insert(key.evdev_code);
        }
    });
    POLKIT_SHIELD_KEYS.with(|keys| {
        let mut keys = keys.borrow_mut();
        if let Some(index) = keys.iter().position(|code| *code == key.evdev_code) {
            if key.state == ShortcutKeyState::Released {
                keys.remove(index);
            }
            return true;
        }
        if key.state == ShortcutKeyState::Pressed
            && InteractionRoute::of(state).keyboard() == InteractionOwner::Authentication
            && polkit_credential_key(key).is_some()
            && generation_state(state)
                .authentication
                .as_ref()
                .is_some_and(|prompt| prompt.info_only || polkit_settle_wait(prompt).is_some())
        {
            keys.push(key.evdev_code);
            return true;
        }
        false
    })
}

pub(super) fn handle_polkit_key(
    state: &mut DesktopState,
    key: KeyPress,
) -> Option<(DesktopAction, bool)> {
    let prompt = generation_state(state).authentication.clone()?;
    if key.broker_owned {
        let action = if key.state == ShortcutKeyState::Pressed {
            cancel_polkit_prompt(state)
        } else {
            DesktopAction::None
        };
        return Some((action, false));
    }
    if key.state != ShortcutKeyState::Pressed {
        return Some((DesktopAction::None, false));
    }
    if polkit_prompt_layout(state, &prompt).is_none() {
        // A hotplug can remove the last output large enough to state the
        // decision faithfully. Never accept a credential against an invisible
        // or truncated question; the next key safely dismisses it.
        return Some((cancel_polkit_prompt(state), true));
    }
    if key.modifiers.logo
        && !key.modifiers.ctrl
        && !key.modifiers.alt
        && !key.modifiers.shift
        && key.evdev_code == LOCK_EVDEV_CODE
    {
        return Some((lock_desktop(state), true));
    }
    if key.evdev_code == ESCAPE_EVDEV_CODE {
        return Some((cancel_polkit_prompt(state), true));
    }
    if prompt.info_only || polkit_settle_wait(&prompt).is_some() {
        return Some((DesktopAction::None, true));
    }
    let action = match polkit_credential_key(&key) {
        Some(PolkitCredentialKey::Paste) => paste_into_polkit_prompt(state),
        Some(PolkitCredentialKey::Submit) => {
            // A fresh Enter invokes the visible Authenticate action. Raw
            // repeats and pre-arrival presses were absorbed by the shield.
            submit_polkit_prompt(state)
        }
        Some(PolkitCredentialKey::Backspace) => {
            invalidate_polkit_paste(state);
            crate::polkit::pop_private_secret(secret_owner(&prompt));
            DesktopAction::None
        }
        Some(PolkitCredentialKey::Clear) => {
            invalidate_polkit_paste(state);
            crate::polkit::begin_private_secret(secret_owner(&prompt));
            DesktopAction::None
        }
        Some(PolkitCredentialKey::Character(character)) => {
            invalidate_polkit_paste(state);
            crate::polkit::append_private_secret(secret_owner(&prompt), character);
            DesktopAction::None
        }
        None => DesktopAction::None,
    };
    Some((action, true))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PolkitButtonAction {
    Cancel,
    Authenticate,
    Paste,
}

pub(super) const POLKIT_AUTHENTICATE_LABEL: &str = "Authenticate";

pub(super) const POLKIT_PROMPT_TITLE: &str = "Authentication required";

#[derive(Clone, Debug, PartialEq, Eq)]
struct PolkitButtonTarget {
    identity: String,
    action: PolkitButtonAction,
    connector: String,
    outputs: Vec<(String, Rect)>,
}

pub(super) fn cancel_polkit_pointer_gesture() {
    POLKIT_BUTTONS.with(|buttons| buttons.borrow_mut().cancel());
    POLKIT_POINTER_CLAIMED.with(|claimed| claimed.set(false));
}

pub(super) fn polkit_pointer_claimed() -> bool {
    POLKIT_POINTER_CLAIMED.with(Cell::get)
}

fn polkit_button_target(state: &DesktopState) -> Option<PolkitButtonTarget> {
    if InteractionRoute::of(state).pointer() != InteractionOwner::Authentication {
        return None;
    }
    let generation = generation_state(state);
    let prompt = generation.authentication.as_ref()?;
    if polkit_settle_wait(prompt).is_some() {
        return None;
    }
    let layout = polkit_prompt_layout(state, prompt)?;
    let action = if layout.cancel.contains(state.pointer) {
        PolkitButtonAction::Cancel
    } else if !prompt.info_only && layout.authenticate.contains(state.pointer) {
        PolkitButtonAction::Authenticate
    } else if !prompt.info_only
        && !polkit_prompt_paste_pending(prompt)
        && layout.paste.contains(state.pointer)
    {
        PolkitButtonAction::Paste
    } else {
        return None;
    };
    Some(PolkitButtonTarget {
        identity: polkit_prompt_identity(prompt)?,
        action,
        connector: state.displays.get(prompt.output)?.name.clone(),
        outputs: prompt_output_layout(state),
    })
}

pub(super) fn polkit_pointer_gesture_armed() -> bool {
    POLKIT_BUTTONS.with(|buttons| buttons.borrow().armed().is_some())
}

pub(super) fn settle_polkit_pointer_gesture(state: &DesktopState) {
    POLKIT_BUTTONS.with(|buttons| {
        let mut buttons = buttons.borrow_mut();
        if buttons.armed().is_some_and(|target| {
            InteractionRoute::of(state).pointer() != InteractionOwner::Authentication
                || generation_state(state)
                    .authentication
                    .as_ref()
                    .and_then(polkit_prompt_identity)
                    .as_ref()
                    != Some(&target.identity)
                || target.outputs != prompt_output_layout(state)
        }) {
            buttons.cancel();
        }
    });
}

pub(super) fn handle_polkit_pointer_button(
    state: &mut DesktopState,
    button: u32,
    button_state: DesktopPointerButtonState,
) -> Option<DesktopAction> {
    if generation_state(state).authentication.is_none() && !polkit_pointer_claimed() {
        return None;
    }
    if button != PRIMARY_POINTER_BUTTON {
        return Some(DesktopAction::None);
    }
    let target = polkit_button_target(state);
    if button_state == DesktopPointerButtonState::Pressed {
        POLKIT_POINTER_CLAIMED.with(|claimed| claimed.set(true));
        POLKIT_BUTTONS.with(|buttons| buttons.borrow_mut().press(target));
        return Some(DesktopAction::None);
    }
    let claimed = POLKIT_POINTER_CLAIMED.with(|claimed| claimed.replace(false));
    let activated = POLKIT_BUTTONS.with(|buttons| {
        buttons
            .borrow_mut()
            .release(if claimed { target.as_ref() } else { None })
    });
    Some(
        activated.map_or(DesktopAction::None, |target| match target.action {
            PolkitButtonAction::Cancel => cancel_polkit_prompt(state),
            PolkitButtonAction::Authenticate => submit_polkit_prompt(state),
            PolkitButtonAction::Paste => paste_into_polkit_prompt(state),
        }),
    )
}

pub(super) fn polkit_prompt_layout(
    state: &DesktopState,
    prompt: &PolkitPrompt,
) -> Option<PolkitPromptLayout> {
    let _trusted = seeddesk_ui::appearance::TrustedSurface::enter();
    let output = state.outputs.get(prompt.output).copied()?;
    let width = PANEL_WIDTH.min((output.width - PANEL_MARGIN * 2).max(1));
    let height = PANEL_HEIGHT.min((output.height - PANEL_MARGIN * 2).max(1));
    if width < 360 || height < 300 {
        return None;
    }
    let panel = Rect {
        x: output.x + (output.width - width) / 2,
        y: output.y + (output.height - height) / 2,
        width,
        height,
    };
    // Anchor controls to the panel bottom so growing messages above never shift them and
    // touch-sensor steps share typed-step geometry.
    let inside = panel.width - PANEL_PADDING * 2;
    let button_width = BUTTON_WIDTH.min((inside - BUTTON_GAP) / 2);
    let button_y = panel.bottom() - PANEL_PADDING - BUTTON_HEIGHT;
    let authenticate = Rect {
        x: panel.right() - PANEL_PADDING - button_width,
        y: button_y,
        width: button_width,
        height: BUTTON_HEIGHT,
    };
    let cancel = Rect {
        x: authenticate.x - BUTTON_GAP - button_width,
        y: button_y,
        width: button_width,
        height: BUTTON_HEIGHT,
    };
    let status = Rect {
        x: panel.x + PANEL_PADDING,
        y: button_y - STATUS_GAP * 2 - detail_font().line_height,
        width: inside,
        height: detail_font().line_height,
    };
    let row_y = status.y - STATUS_GAP - FIELD_HEIGHT;
    let paste = Rect {
        x: panel.right() - PANEL_PADDING - PASTE_WIDTH,
        y: row_y,
        width: PASTE_WIDTH,
        height: FIELD_HEIGHT,
    };
    let field = Rect {
        x: panel.x + PANEL_PADDING,
        y: row_y,
        width: (paste.x - BUTTON_GAP - panel.x - PANEL_PADDING).max(1),
        height: FIELD_HEIGHT,
    };
    Some(PolkitPromptLayout {
        panel,
        field,
        paste,
        status,
        cancel,
        authenticate,
    })
}

pub(super) fn output_supports_polkit_prompt(output: Rect) -> bool {
    output.width >= 360 + PANEL_MARGIN * 2 && output.height >= 300 + PANEL_MARGIN * 2
}

pub(super) fn polkit_application_name(prompt: &PolkitPrompt) -> String {
    let label = declared_program(&prompt.application_id)
        .map(|program| program.label.to_string())
        .filter(|_| prompt.application_id != "Unknown application");
    let process = prompt.origin.delegated.as_ref();
    match (label, process) {
        (Some(label), Some(process)) => format!("{label} — {}", process.program),
        (Some(label), None) => label,
        (None, Some(process)) => ui_format(
            "An unrecognized program — {program}",
            &[("program", &process.program)],
        ),
        (None, None) => ui_static("An unrecognized program").to_owned(),
    }
}

/// One admitted question, not its caption or credential contents. Broker
/// request identity changes even when a replacement generation reuses a local
/// conversation number, and the delegated birth identifies the actual subject.
pub(super) fn polkit_prompt_identity(prompt: &PolkitPrompt) -> Option<String> {
    let subject = prompt.origin.delegated.as_ref()?;
    let instance = match prompt.application_instance {
        DesktopApplicationInstance::Launch { serial } => format!("l:{serial:x}"),
        DesktopApplicationInstance::Process { pid, start_ticks } => {
            format!("p:{pid:x}:{start_ticks:x}")
        }
    };
    Some(format!(
        "polkit:{instance}:{:x}:{:x}:{:x}:{:x}",
        subject.pid, subject.start_ticks, prompt.broker_request, prompt.conversation
    ))
}

pub(super) fn polkit_prompt_input_ready(state: &DesktopState, prompt: &PolkitPrompt) -> bool {
    InteractionRoute::of(state).keyboard() == InteractionOwner::Authentication
        && state.focused_window.is_none()
        && polkit_prompt_layout(state, prompt).is_some()
}

pub(super) fn polkit_prompt_scope(state: &DesktopState, output: usize) -> Option<WidgetValue> {
    let generation = generation_state(state);
    let prompt = generation.authentication.as_ref()?;
    if prompt.output != output || !polkit_prompt_input_ready(state, prompt) {
        return None;
    }
    Some(WidgetValue::Scope {
        complete: true,
        modal: Some(seeddesk_core::widget_inspection::WidgetModalState {
            identity: polkit_prompt_identity(prompt)?,
            title: POLKIT_PROMPT_TITLE.to_owned(),
        }),
        work: None,
    })
}

pub(super) fn polkit_prompt_control_id(state: &DesktopState, node: &WidgetNode) -> Option<String> {
    if node.sources.first() != Some(&POLKIT_PROMPT_DRAW.source()) {
        return None;
    }
    let generation = generation_state(state);
    let prompt = generation.authentication.as_ref()?;
    let layout = polkit_prompt_layout(state, prompt)?;
    let identity = polkit_prompt_identity(prompt)?;
    if node.role == "dialog"
        && node.region == WidgetRegion::logical(*state.outputs.get(prompt.output)?)
    {
        Some(identity)
    } else if !prompt.info_only
        && node.role == "text_field"
        && node.region == WidgetRegion::logical(layout.field)
    {
        Some(format!("{identity}:credential"))
    } else if node.role == "button" {
        let action = if node.region == WidgetRegion::logical(layout.cancel) {
            "cancel"
        } else if !prompt.info_only && node.region == WidgetRegion::logical(layout.authenticate) {
            "authenticate"
        } else if !prompt.info_only && node.region == WidgetRegion::logical(layout.paste) {
            "paste"
        } else {
            return None;
        };
        Some(format!("{identity}:{action}"))
    } else {
        None
    }
}

pub(super) fn polkit_prompt_control_focus(state: &DesktopState, node: &WidgetNode) -> Option<bool> {
    let identity = polkit_prompt_control_id(state, node)?;
    if !identity.ends_with(":credential") {
        return None;
    }
    let generation = generation_state(state);
    let prompt = generation.authentication.as_ref()?;
    Some(
        !prompt.info_only
            && polkit_prompt_input_ready(state, prompt)
            && polkit_settle_wait(prompt).is_none(),
    )
}

/// The row a step's credential stands in: the field and Paste beside it. An
/// instruction-only step draws its cue across the whole row instead.
pub(super) fn polkit_credential_row(layout: &PolkitPromptLayout) -> Rect {
    Rect {
        width: layout.paste.right() - layout.field.x,
        ..layout.field
    }
}

/// Returns the newest method message (e.g. sensor prompt) as the cue drawn across the credential
/// row for instruction-only steps, or None for typed steps.
pub(super) fn polkit_factor_cue(prompt: &PolkitPrompt) -> Option<&str> {
    if !prompt.info_only {
        return None;
    }
    prompt.notes.last().map(String::as_str)
}

/// The method's messages listed above the credential row, oldest first: all
/// of them for a typed step, and all but the newest, which is the cue, for an
/// instruction-only one.
fn polkit_listed_messages(prompt: &PolkitPrompt) -> &[String] {
    if prompt.info_only {
        &prompt.notes[..prompt.notes.len().saturating_sub(1)]
    } else {
        &prompt.notes
    }
}

/// What the status line under the credential row says, and in which colour:
/// that Paste is reading the clipboard, or why the last paste failed. A
/// paste that worked shows only as more dots in the field.
pub(super) fn polkit_status_line(prompt: &PolkitPrompt) -> Option<(String, [u8; 4])> {
    if prompt.info_only {
        return None;
    }
    if polkit_prompt_paste_pending(prompt) {
        return Some((
            ui_static("Reading the clipboard…").to_owned(),
            lock_dim_text_rgba(),
        ));
    }
    prompt
        .paste_error
        .as_ref()
        .map(|error| (error.clone(), lock_refused_rgba()))
}

pub(super) fn push_polkit_prompt(
    elements: &mut Vec<SolidSceneElement>,
    state: &DesktopState,
    prompt: &PolkitPrompt,
    detail: SceneDetail,
) {
    if generation_state(state).locked() {
        return;
    }
    for output in state.outputs.iter().copied() {
        push_curtain(elements, grid_over(state, output), output);
    }
    let Some(layout) = polkit_prompt_layout(state, prompt) else {
        return;
    };
    let grid = OutputGrid::of(state, prompt.output);
    let theme = shell_theme();
    skin::dialog(
        &mut ScenePainter::solids(elements, grid)
            .claiming(Claim::Ground)
            .edge_under_face(),
        &theme,
        area(layout.panel),
        &prompt_look(),
    );
    let settling = polkit_settle_wait(prompt).is_some();
    let can_edit = !prompt.info_only;
    let pasting = can_edit && polkit_prompt_paste_pending(prompt);
    let row = polkit_credential_row(&layout);
    if prompt.info_only {
        // Instruction-only steps advance automatically without typing or submit while keeping
        // Cancel fixed; factor_error highlights the cue border.
        let edge = if prompt.factor_error {
            lock_refused_rgba()
        } else {
            panel_edge_rgba()
        };
        skin::lock_field(
            &mut ScenePainter::solids(elements, grid)
                .claiming(Claim::Ground)
                .edge_under_face(),
            &theme,
            area(row),
            &lock_field_look(edge),
            skin::State::REST,
        );
    } else {
        skin::lock_field(
            &mut ScenePainter::solids(elements, grid)
                .claiming(Claim::Ground)
                .edge_under_face(),
            &theme,
            area(layout.field),
            &lock_field_look(panel_edge_rgba()),
            skin::State::REST,
        );
        push_masked_polkit_field(
            elements,
            grid,
            layout.field,
            crate::polkit::secret_len(prompt.conversation),
        );
        push_shutdown_button(
            elements,
            grid,
            layout.paste,
            ui_static("Paste"),
            can_edit && !pasting && layout.paste.contains(state.pointer),
            detail.draws_controls(),
        );
        push_shutdown_button(
            elements,
            grid,
            layout.authenticate,
            ui_static(POLKIT_AUTHENTICATE_LABEL),
            can_edit && layout.authenticate.contains(state.pointer),
            detail.draws_controls(),
        );
    }
    push_shutdown_button(
        elements,
        grid,
        layout.cancel,
        ui_static("Cancel"),
        layout.cancel.contains(state.pointer),
        detail.draws_controls(),
    );
    // Every control a press could reach while the step settles is veiled,
    // and Paste alone while it is reading: the field stays open to typing
    // meanwhile.
    let mut veiled = Vec::new();
    if !prompt.info_only {
        if settling || !can_edit {
            veiled.extend([layout.field, layout.paste]);
        } else if pasting {
            veiled.push(layout.paste);
        }
        if settling || !can_edit {
            veiled.push(layout.authenticate);
        }
    }
    if settling {
        veiled.push(layout.cancel);
    }
    for rectangle in veiled {
        push_veil(elements, grid, rectangle, settling_veil_rgba(), true);
    }
    if !detail.draws_controls() {
        return;
    }
    let left = layout.panel.x + PANEL_PADDING;
    let width = layout.panel.width - PANEL_PADDING * 2;
    let label_y = row.y - body_font().line_height - 5;
    // The statements stop short of the row's label, so no wording the
    // request supplied can run under it.
    let text_bottom = label_y - LINE_GAP;
    let mut y = layout.panel.y + PANEL_PADDING;
    push_text(
        elements,
        grid,
        heading_font(),
        ui_static(POLKIT_PROMPT_TITLE),
        left,
        y,
        text_rgba(),
    );
    y += heading_font().line_height + 12;
    let statements = [
        ui_format("Approval will apply to {application}.", &[("application", &polkit_application_name(prompt))]),
        ui_format("Requested action: {action}", &[("action", &prompt.action)]),
        ui_format("Authenticate as {account}.", &[("account", &prompt.account)]),
        ui_static("SeedDesk read this name from the running program. It cannot prove which program is asking.")
            .to_owned(),
    ];
    for statement in statements {
        for line in wrapped_words(detail_font(), &statement, width, 2) {
            if y + detail_font().line_height > text_bottom {
                break;
            }
            push_text(
                elements,
                grid,
                detail_font(),
                &line,
                left,
                y,
                lock_dim_text_rgba(),
            );
            y += detail_font().line_height + LINE_GAP;
        }
        y += 2;
    }
    push_polkit_messages(
        elements,
        grid,
        polkit_listed_messages(prompt),
        Rect {
            x: left,
            y: y + 4,
            width,
            height: text_bottom - y - 4,
        },
        if prompt.info_only {
            lock_dim_text_rgba()
        } else {
            text_rgba()
        },
    );
    let row_label = fitted_text(body_font(), &prompt.prompt, row.width - 16);
    push_text(
        elements,
        grid,
        body_font(),
        &row_label,
        row.x + 8,
        label_y,
        text_rgba(),
    );
    if let Some(cue) = polkit_factor_cue(prompt) {
        let padding = shell_metric(|s| s.lock_field_padding);
        let inside = Rect {
            x: row.x + padding,
            width: row.width - padding * 2,
            ..row
        };
        let cue = fitted_text(body_font(), cue, inside.width);
        let rgba = if prompt.factor_error {
            lock_refused_rgba()
        } else {
            text_rgba()
        };
        push_centered_text(
            elements,
            grid,
            body_font(),
            &cue,
            inside,
            row.y + (row.height - body_font().line_height) / 2,
            rgba,
        );
    }
    if let Some((status, rgba)) = polkit_status_line(prompt) {
        let status = fitted_text(detail_font(), &status, layout.status.width);
        push_text(
            elements,
            grid,
            detail_font(),
            &status,
            layout.status.x,
            layout.status.y,
            rgba,
        );
    }
}

/// Renders method messages oldest-first (up to two lines each), keeping the newest under a
/// hidden-count line; bounded above controls so new messages never shift targets.
fn push_polkit_messages(
    elements: &mut Vec<SolidSceneElement>,
    grid: OutputGrid,
    messages: &[String],
    area: Rect,
    rgba: [u8; 4],
) {
    let font = detail_font();
    let step = font.line_height + LINE_GAP;
    if messages.is_empty() || area.height < font.line_height {
        return;
    }
    let rows = usize::try_from((area.height + LINE_GAP) / step).unwrap_or(0);
    let mut kept: Vec<Vec<String>> = Vec::new();
    let mut used = 0;
    let mut hidden = 0;
    for (index, message) in messages.iter().enumerate().rev() {
        let lines = wrapped_words(font, message, area.width, 2);
        if used + lines.len() > rows {
            hidden = index + 1;
            break;
        }
        used += lines.len();
        kept.push(lines);
    }
    if hidden > 0 {
        while used + 1 > rows {
            let Some(oldest) = kept.pop() else {
                break;
            };
            used -= oldest.len();
        }
    }
    let mut y = area.y;
    if hidden > 0 && used < rows {
        push_text(
            elements,
            grid,
            font,
            &fitted_text(
                font,
                ui_static("Earlier messages are not shown."),
                area.width,
            ),
            area.x,
            y,
            lock_dim_text_rgba(),
        );
        y += step;
    }
    for line in kept.iter().rev().flatten() {
        push_text(elements, grid, font, line, area.x, y, rgba);
        y += step;
    }
}

fn push_masked_polkit_field(
    elements: &mut Vec<SolidSceneElement>,
    grid: OutputGrid,
    field: Rect,
    typed: usize,
) {
    let s = shell_spacing();
    let padding = shell_px(s.lock_field_padding);
    let caret_width = shell_px(s.lock_caret_width);
    let caret_inset = shell_px(s.lock_caret_inset);
    let inside = field.width - padding * 2;
    let step = LOCK_DOT_SIZE + shell_px(s.lock_dot_gap);
    let room = usize::try_from(((inside - caret_width).max(0) / step).max(0)).unwrap_or(0);
    let drawn = typed.min(room);
    let top = field.y + (field.height - LOCK_DOT_SIZE) / 2;
    for index in 0..drawn {
        let offset = i32::try_from(index).unwrap_or(i32::MAX / step) * step;
        push_solid(
            elements,
            Rect {
                x: field.x + padding + offset,
                y: top,
                width: LOCK_DOT_SIZE,
                height: LOCK_DOT_SIZE,
            },
            text_rgba(),
            false,
        );
    }
    let caret = i32::try_from(drawn).unwrap_or(i32::MAX / step) * step;
    skin::field::caret(
        &mut ScenePainter::solids(elements, grid),
        &shell_theme(),
        area(Rect {
            x: field.x + padding + caret,
            y: field.y + caret_inset,
            width: caret_width,
            height: field.height - caret_inset * 2,
        }),
        &lock_text_look(),
    );
}

pub(super) fn validate_polkit_state(generation: &GenerationState) -> Result<()> {
    let Some(prompt) = generation.authentication.as_ref() else {
        return Ok(());
    };
    if polkit_conflicting_modal(generation)
        || prompt.broker_request == 0
        || prompt.paste_error.as_ref().is_some_and(|error| {
            error.len() > crate::polkit::MAX_DISPLAY_TEXT_BYTES
                || error.chars().any(char::is_control)
        })
        || !valid_polkit_prompt_parts(
            prompt.conversation,
            &prompt.application_id,
            prompt.application_instance,
            &prompt.origin,
            (
                &prompt.action,
                &prompt.account,
                &prompt.prompt,
                &prompt.notes,
            ),
        )
    {
        bail!("generation authentication prompt is invalid or unsafe");
    }
    Ok(())
}
