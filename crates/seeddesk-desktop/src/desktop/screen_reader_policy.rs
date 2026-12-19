//! The screen reader: whether it runs, and which keys it hears.
//!
//! The person turns it on and off with Super+Alt+S, as on GNOME, and the
//! choice stands across sessions. While it is on, one supervisor launch —
//! the session-bus holder run as `--seeddesk-screen-reader` — runs the host's
//! Orca and keeps a standing watch on this desktop; the desktop starts it
//! when it is wanted and not connected, at most once every few seconds, and
//! tells it to stop when the person turns the reader off. A reader that the
//! person quit through its own command turns the choice off with it.
//!
//! Keys reach the accessibility registry only while the reader is on and its
//! supervisor runs, and never while a protective curtain or a permission
//! question has the keyboard: a key the person types at the lock screen, at a
//! password prompt or at such a question is told to nobody. Every program of
//! the account can read the other keys on that bus.

use super::*;

pub(super) const SCREEN_READER_APPLICATION_ID: &str = "desktop-screen-reader";
const SCREEN_READER_SERVICE: &str = "screen_reader";
const SCREEN_READER_SERVICE_VERSION: u32 = 1;
/// Clock ticks — seconds — before a screen reader that ended without being
/// asked is started again, so a reader that cannot start does not restart in
/// a loop.
const RESTART_TICKS: u32 = 10;
/// The S of Super+Alt+S.
pub(super) const SCREEN_READER_EVDEV_CODE: u32 = 31;

pub(super) fn screen_reader_application() -> ApplicationSpec {
    ApplicationSpec {
        launcher: None,
        id: SCREEN_READER_APPLICATION_ID.into(),
        source: ApplicationSource::Bundled {
            artifact: SESSION_BUS_HOLDER_ARTIFACT.into(),
        },
        arguments: session_bus_arguments(None)
            .into_iter()
            .chain([
                ApplicationValue::Literal {
                    text: PROCESS_SELF_EXECUTABLE.into(),
                },
                ApplicationValue::Literal {
                    text: crate::screen_reader::SUPERVISOR_ARGUMENT.into(),
                },
            ])
            .collect(),
        working_directory: ApplicationWorkingDirectory::SessionHome,
        environment: program_environment([]),
        // Orca's own preferences open as an ordinary toolkit window.
        display_server: ApplicationDisplayServer::XWayland,
        background: None,
    }
}

/// Whether the host has the screen reader to run. A test's desktop runs on
/// whatever builder it is given, so it takes the reader as installed.
fn reader_installed() -> bool {
    cfg!(test) || crate::screen_reader::screen_reader_program().is_some()
}

pub(super) fn screen_reader_on(state: &DesktopState) -> bool {
    persistent_state(state).screen_reader
}

pub(super) fn is_screen_reader_switch(key: &KeyPress) -> bool {
    fixed_shortcut(key.modifiers, key.evdev_code) == Some(FixedShortcut::ScreenReader)
}

pub(super) fn toggle_screen_reader(state: &mut DesktopState) -> DesktopAction {
    let on = !screen_reader_on(state);
    update_persistent_state(state, |persistent| persistent.screen_reader = on);
    if on {
        update_generation_state(state, |generation| generation.screen_reader_wait = 0);
        settle_screen_reader(state)
    } else {
        stop_screen_reader(state)
    }
}

/// Bring the running reader into agreement with newly recovered preferences.
pub(super) fn reconcile_screen_reader(state: &mut DesktopState) -> DesktopAction {
    if screen_reader_on(state) {
        settle_screen_reader(state)
    } else {
        stop_screen_reader(state)
    }
}

fn stop_screen_reader(state: &mut DesktopState) -> DesktopAction {
    let watch = generation_state(state).screen_reader_watch;
    update_generation_state(state, |generation| generation.screen_reader_watch = None);
    match watch {
        Some(request) => DesktopAction::AnswerDesktopServiceRequest {
            request,
            body: run_message(false),
        },
        None => DesktopAction::None,
    }
}

fn run_message(run: bool) -> Vec<u8> {
    serde_json::to_vec(&serde_json::json!({ "run": run })).expect("a fixed message")
}

/// Start the screen reader when it is wanted and nothing runs it. Called on
/// every clock tick, which is also what counts down a restart.
pub(super) fn settle_screen_reader(state: &mut DesktopState) -> DesktopAction {
    let generation = generation_state(state);
    if !screen_reader_on(state) || generation.screen_reader_watch.is_some() || !reader_installed() {
        return DesktopAction::None;
    }
    if generation.screen_reader_wait > 0 {
        update_generation_state(state, |generation| generation.screen_reader_wait -= 1);
        return DesktopAction::None;
    }
    update_generation_state(state, |generation| {
        generation.screen_reader_wait = RESTART_TICKS;
    });
    let mut action = launch_application(
        SCREEN_READER_APPLICATION_ID,
        Rect {
            x: 0,
            y: 0,
            width: 1,
            height: 1,
        },
        LaunchSize::Program,
        BTreeMap::new(),
    );
    if let DesktopAction::LaunchApplication {
        activation_source, ..
    } = &mut action
    {
        *activation_source = LaunchActivationSource::Background;
    }
    action
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ScreenReaderCall {
    service: String,
    version: u32,
    operation: ScreenReaderOperation,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum ScreenReaderOperation {
    /// The supervisor's standing watch: told to run or to stop.
    Watch,
    /// The reader ended because the person quit it.
    Ended,
}

pub(super) fn handle_screen_reader_service(
    state: &mut DesktopState,
    request: u64,
    body: &[u8],
    descriptor: bool,
) -> DesktopAction {
    let call = serde_json::from_slice::<ScreenReaderCall>(body)
        .ok()
        .filter(|call| {
            !descriptor
                && call.service == SCREEN_READER_SERVICE
                && call.version == SCREEN_READER_SERVICE_VERSION
        });
    match call.map(|call| call.operation) {
        Some(ScreenReaderOperation::Watch) if screen_reader_on(state) => {
            let replaced = generation_state(state).screen_reader_watch;
            update_generation_state(state, |generation| {
                generation.screen_reader_watch = Some(request);
            });
            desktop_actions([
                // A second supervisor's watch replaces the first, which stops.
                replaced
                    .filter(|old| *old != request)
                    .map_or(DesktopAction::None, |old| {
                        DesktopAction::AnswerDesktopServiceRequest {
                            request: old,
                            body: run_message(false),
                        }
                    }),
                DesktopAction::EstablishDesktopServiceSubscription {
                    request,
                    body: run_message(true),
                },
            ])
        }
        Some(ScreenReaderOperation::Watch) => DesktopAction::AnswerDesktopServiceRequest {
            request,
            body: run_message(false),
        },
        Some(ScreenReaderOperation::Ended) => {
            update_persistent_state(state, |persistent| persistent.screen_reader = false);
            DesktopAction::AnswerDesktopServiceRequest {
                request,
                body: b"{}".to_vec(),
            }
        }
        None => DesktopAction::AnswerDesktopServiceRequest {
            request,
            body: br#"{"error":"The screen reader request was refused."}"#.to_vec(),
        },
    }
}

/// Rejoin only the supervisor watch the restored policy still recognizes.
pub(super) fn screen_reader_subscription_restored(
    state: &DesktopState,
    request: u64,
) -> DesktopAction {
    if generation_state(state).screen_reader_watch != Some(request) || !screen_reader_on(state) {
        return DesktopAction::None;
    }
    DesktopAction::EstablishDesktopServiceSubscription {
        request,
        body: run_message(true),
    }
}

/// A supervisor's watch went away: it ended, or the reader did.
pub(super) fn screen_reader_request_closed(
    state: &mut DesktopState,
    request: u64,
) -> DesktopAction {
    if generation_state(state).screen_reader_watch == Some(request) {
        update_generation_state(state, |generation| generation.screen_reader_watch = None);
    }
    DesktopAction::None
}

pub(super) fn screen_reader_takes_key(state: &DesktopState, key: &KeyPress) -> bool {
    if !screen_reader_on(state) {
        crate::screen_reader::stop_reporting();
        return false;
    }
    if generation_state(state).screen_reader_watch.is_none() {
        crate::screen_reader::stop_reporting();
        return false;
    }
    let route = InteractionRoute::of(state);
    if key.broker_owned
        || matches!(
            route.keyboard(),
            InteractionOwner::Lock
                | InteractionOwner::Authentication
                | InteractionOwner::PortalConsent
                | InteractionOwner::ShortcutPrompt
        )
        || generation_state(state).locked()
    {
        // A curtain's and a permission question's keys are the person's alone.
        return false;
    }
    reported_key(state, key).is_some_and(|reported| crate::screen_reader::report_key(&reported))
}

/// One key as the registry's listeners read it: the symbol the seat's own
/// keymap gives it at the shift level it was typed at, its X11 keycode, and
/// the X11 modifier mask.
pub(super) fn reported_key(
    state: &DesktopState,
    key: &KeyPress,
) -> Option<crate::screen_reader::ReportedKey> {
    use xkbcommon::xkb;
    thread_local! {
        static COMPILED: RefCell<Option<(seeddesk_core::desktop_protocol::KeyboardPolicy, xkb::Keymap)>> = const { RefCell::new(None) };
    }
    let keyboard = &state.keyboard;
    let policy = keyboard.policy.as_ref()?;
    let keymap = COMPILED.with(|compiled| {
        let mut compiled = compiled.borrow_mut();
        if let Some((_, keymap)) = compiled.as_ref().filter(|(held, _)| held == policy) {
            return Some(keymap.clone());
        }
        let keymap = xkb::Keymap::new_from_names(
            &xkb::Context::new(xkb::CONTEXT_NO_FLAGS),
            &policy.rules,
            &policy.model,
            &policy.layout,
            &policy.variant,
            Some(policy.options.clone()),
            xkb::KEYMAP_COMPILE_NO_FLAGS,
        )?;
        *compiled = Some((policy.clone(), keymap.clone()));
        Some(keymap)
    })?;
    let index = |name: &str| {
        let index = keymap.mod_get_index(name);
        (index != xkb::MOD_INVALID).then(|| 1_u32 << index)
    };
    let mut depressed = 0;
    if key.modifiers.shift {
        depressed |= index(xkb::MOD_NAME_SHIFT).unwrap_or(0);
    }
    let mut locked = 0;
    if keyboard.caps_lock {
        locked |= index(xkb::MOD_NAME_CAPS).unwrap_or(0);
    }
    if keyboard.num_lock {
        locked |= index(xkb::MOD_NAME_NUM).unwrap_or(0);
    }
    let mut seat = xkb::State::new(&keymap);
    seat.update_mask(depressed, 0, locked, 0, 0, keyboard.group);
    let keycode = key.evdev_code + 8;
    let keysym = seat.key_get_one_sym(xkb::Keycode::new(keycode));
    let mut modifiers = 0;
    for (held, bit) in [
        (key.modifiers.shift, 1 << 0),
        (keyboard.caps_lock, 1 << 1),
        (key.modifiers.ctrl, 1 << 2),
        (key.modifiers.alt, 1 << 3),
        (keyboard.num_lock, 1 << 4),
        (key.modifiers.logo, 1 << 6),
    ] {
        if held {
            modifiers |= bit;
        }
    }
    let typed = key
        .text
        .filter(|_| !key.modifiers.ctrl && !key.modifiers.alt && !key.modifiers.logo);
    let (text, is_text) = match typed {
        Some(character) => (character.to_string(), true),
        None => (xkb::keysym_get_name(keysym), false),
    };
    Some(crate::screen_reader::ReportedKey {
        pressed: key.state == ShortcutKeyState::Pressed,
        keysym: keysym.raw(),
        keycode,
        modifiers,
        timestamp_millis: keyboard.timestamp_millis as u32,
        text,
        is_text,
    })
}
