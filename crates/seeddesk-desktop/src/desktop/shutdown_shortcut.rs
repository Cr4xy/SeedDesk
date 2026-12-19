use super::*;

// Super+Escape is always consumed by the desktop (even when `Off`) and never forwarded to apps.
// Settings configures `PersistentState::shutdown_shortcut` via the application-service relay; the
// broker authenticates the app while this generation enforces allowed requests and persistence.

pub(super) const SHUTDOWN_SHORTCUT_SERVICE: &str = "shutdown_shortcut";

pub(super) const SHUTDOWN_SHORTCUT_SERVICE_VERSION: u32 = 1;

/// Action for Super+Escape. Defaults to `Ask` for legacy profiles and unknown future variants
/// (instead of rejecting the profile on downgrade) so accidental presses cannot lose work;
/// re-saving persists `Ask`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum ShutdownShortcut {
    /// Power off at the press: no application is asked to close or save, no
    /// recording is finished, and no inhibitor is waited for.
    Immediate,
    /// Open the ordinary shutdown question, which starts on Cancel; only its
    /// explicit acceptance begins the courteous shutdown.
    #[default]
    Ask,
    /// Take the chord and do nothing with it.
    Off,
}

impl ShutdownShortcut {
    pub(super) const fn key(self) -> &'static str {
        match self {
            Self::Immediate => "immediate",
            Self::Ask => "ask",
            Self::Off => "off",
        }
    }

    pub(super) fn from_key(key: &str) -> Option<Self> {
        match key {
            "immediate" => Some(Self::Immediate),
            "ask" => Some(Self::Ask),
            "off" => Some(Self::Off),
            _ => None,
        }
    }
}

impl<'de> Deserialize<'de> for ShutdownShortcut {
    fn deserialize<D: serde::Deserializer<'de>>(
        deserializer: D,
    ) -> std::result::Result<Self, D::Error> {
        let stored = serde_json::Value::deserialize(deserializer)?;
        Ok(stored.as_str().and_then(Self::from_key).unwrap_or_default())
    }
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(tag = "operation", rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum ShutdownShortcutRequest {
    Query {
        service: String,
        version: u32,
    },
    Set {
        service: String,
        version: u32,
        choice: String,
    },
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(tag = "result", rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum ShutdownShortcutReply {
    ShutdownShortcut { version: u32, choice: String },
    Unavailable { version: u32, reason: String },
}

pub(super) fn shutdown_shortcut(state: &DesktopState) -> ShutdownShortcut {
    persistent_state(state).shutdown_shortcut
}

fn shutdown_shortcut_reply(request: u64, reply: &ShutdownShortcutReply) -> DesktopAction {
    DesktopAction::AnswerDesktopServiceRequest {
        request,
        body: serde_json::to_vec(reply).expect("serialize bounded shutdown shortcut reply"),
    }
}

fn shutdown_shortcut_unavailable(request: u64, reason: &str) -> DesktopAction {
    shutdown_shortcut_reply(
        request,
        &ShutdownShortcutReply::Unavailable {
            version: SHUTDOWN_SHORTCUT_SERVICE_VERSION,
            reason: reason.to_owned(),
        },
    )
}

/// Handles Super+Escape service requests; only authenticated Settings launches are routed here.
/// Changes take effect immediately on the next chord press without restarting.
pub(super) fn handle_shutdown_shortcut_service_request(
    state: &mut DesktopState,
    request: u64,
    body: &[u8],
    descriptor: bool,
) -> DesktopAction {
    let Ok(call) = serde_json::from_slice::<ShutdownShortcutRequest>(body) else {
        return shutdown_shortcut_unavailable(
            request,
            "Settings sent a request this desktop does not understand. Close and reopen \
             Settings, then try again.",
        );
    };
    let (service, version) = match &call {
        ShutdownShortcutRequest::Query { service, version }
        | ShutdownShortcutRequest::Set {
            service, version, ..
        } => (service.as_str(), *version),
    };
    if descriptor
        || service != SHUTDOWN_SHORTCUT_SERVICE
        || version != SHUTDOWN_SHORTCUT_SERVICE_VERSION
    {
        return shutdown_shortcut_unavailable(
            request,
            "Settings and this desktop do not agree about Super+Escape. Close and reopen \
             Settings, then try again.",
        );
    }
    if let ShutdownShortcutRequest::Set { choice, .. } = call {
        let Some(choice) = ShutdownShortcut::from_key(&choice) else {
            return shutdown_shortcut_unavailable(
                request,
                "This desktop does not offer that choice for Super+Escape. Choose one Settings \
                 shows, then try again.",
            );
        };
        update_persistent_state(state, |persistent| persistent.shutdown_shortcut = choice);
    }
    shutdown_shortcut_reply(
        request,
        &ShutdownShortcutReply::ShutdownShortcut {
            version: SHUTDOWN_SHORTCUT_SERVICE_VERSION,
            choice: shutdown_shortcut(state).key().to_owned(),
        },
    )
}

/// Always consumes Super+Escape (even when Off); Ask is ignored if another prompt or shutdown is
/// active.
pub(super) fn answer_shutdown_shortcut(
    state: &mut DesktopState,
    keyboard: InteractionOwner,
) -> DesktopAction {
    match shutdown_shortcut(state) {
        ShutdownShortcut::Immediate => DesktopAction::SessionDirective {
            directive: SessionDirective::PowerOff,
        },
        ShutdownShortcut::Off => DesktopAction::None,
        ShutdownShortcut::Ask => match keyboard {
            InteractionOwner::Shell => {
                // On the screen the pointer is on, where the person is looking.
                let output = shutdown_output_index(state, usize::MAX);
                open_shutdown_confirmation(state, output, SessionDirective::PowerOff);
                DesktopAction::None
            }
            InteractionOwner::Lock => begin_shutdown_confirmation_at_lock(state),
            _ => DesktopAction::None,
        },
    }
}

/// Hardware power button always uses courteous Ask (via logind inhibitor), ignoring Super+Escape
/// config.
pub(super) fn answer_power_button(
    state: &mut DesktopState,
    key: KeyPress,
) -> Option<(DesktopAction, bool)> {
    if key.evdev_code != 116
        || key.remote
        || key.broker_owned
        || !state.power.connected
        || !state.power.session_active
        || !state.power.power_key_owned
        || state.power.other_power_key_owner
    {
        return None;
    }
    if key.state != ShortcutKeyState::Pressed {
        return Some((DesktopAction::None, true));
    }
    let action = match InteractionRoute::of(state).keyboard() {
        InteractionOwner::Lock => begin_shutdown_confirmation_at_lock(state),
        InteractionOwner::Shell => {
            let output = shutdown_output_index(state, usize::MAX);
            open_shutdown_confirmation(state, output, SessionDirective::PowerOff);
            DesktopAction::None
        }
        _ => DesktopAction::None,
    };
    Some((action, true))
}

/// Drops any active auth session first so a background conversation cannot unlock while the
/// shutdown prompt holds focus.
fn begin_shutdown_confirmation_at_lock(state: &mut DesktopState) -> DesktopAction {
    let generation = generation_state(state);
    if !generation.locked() || generation.authentication.is_some() || generation.shutdown.is_some()
    {
        return DesktopAction::None;
    }
    let unlock = cancel_lock_attempt(state);
    let output = lock_text_output(state).unwrap_or(0);
    update_generation_state(state, |generation| {
        generation.session_end_directive = Some(SessionDirective::PowerOff);
        generation.shutdown = Some(ShutdownState::Confirmation(ShutdownConfirmation {
            owner: *GENERATION_PROCESS_IDENTITY,
            output,
            restore_focus: None,
            choice: ShutdownConfirmationChoice::Cancel,
        }));
    });
    unlock
}
