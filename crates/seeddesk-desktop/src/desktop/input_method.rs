use super::*;

// Session input method (Fcitx5 via Wayland input-method): the broker exposes the protocol only to
// the named registry app and routes text fields only while active.
// Desktop owns enablement and Super+Space toggle; the engine owns its sub-methods via its tray
// menu.

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum InputMethodEngine {
    Fcitx5,
}

impl InputMethodEngine {
    pub(super) fn service_name(self) -> &'static str {
        match self {
            Self::Fcitx5 => "fcitx5",
        }
    }

    pub(super) fn from_service_name(name: &str) -> Option<Self> {
        match name {
            "fcitx5" => Some(Self::Fcitx5),
            _ => None,
        }
    }

    fn display_name(self) -> &'static str {
        match self {
            Self::Fcitx5 => "Fcitx5",
        }
    }

    /// Must run in the foreground so the broker tracks the launched process's Wayland connection.
    fn command(self) -> &'static str {
        match self {
            Self::Fcitx5 => "exec fcitx5",
        }
    }

    /// Required for Qt5, pre-6.7 Qt6, and X11 Qt apps that lack the broker's Wayland text-input
    /// protocol.
    pub(super) fn launch_environment(self) -> BTreeMap<String, String> {
        match self {
            Self::Fcitx5 => [
                ("QT_IM_MODULE", "fcitx"),
                ("QT_IM_MODULES", "wayland;fcitx"),
            ]
            .into_iter()
            .map(|(name, value)| (name.to_owned(), value.to_owned()))
            .collect(),
        }
    }
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct InputMethodChoice {
    pub(super) engine: InputMethodEngine,
    /// Whether text fields route to the engine now (toggled by Super+Space); persisted in the
    /// durable document so sessions remember the active mode.
    pub(super) active: bool,
}

/// Bar label while active; kept to two characters to fit the keyboard button (the engine's tray
/// icon shows the active sub-method).
pub(super) const INPUT_METHOD_LABEL: &str = "IM";

thread_local! {
    /// Process-local guard so uninstalled or exited engines are only restarted on explicit choice
    /// or Super+Space, never on every request; successor generations start one once if
    /// disconnected.
    static ENGINE_STARTED: Cell<bool> = const { Cell::new(false) };
}

pub(super) fn chosen_input_method(state: &DesktopState) -> Option<InputMethodChoice> {
    persistent_state(state).input_method
}

/// Registry entry giving the engine a bundled session D-Bus (for its tray icon) and Wayland
/// connection (exposed to input-method by the broker).
/// Launched via a shell so missing installs still have a valid entry whose launch simply exits.
pub(super) fn input_method_application() -> ApplicationSpec {
    ApplicationSpec {
        launcher: None,
        id: INPUT_METHOD_APPLICATION_ID.to_owned(),
        source: ApplicationSource::Bundled {
            artifact: SESSION_BUS_HOLDER_ARTIFACT.to_owned(),
        },
        arguments: session_bus_arguments(None)
            .into_iter()
            .chain([
                ApplicationValue::Literal {
                    text: SHELL_PATH.to_owned(),
                },
                ApplicationValue::Literal {
                    text: "-c".to_owned(),
                },
                ApplicationValue::Literal {
                    text: InputMethodEngine::Fcitx5.command().to_owned(),
                },
            ])
            .collect(),
        working_directory: ApplicationWorkingDirectory::SessionHome,
        environment: program_environment([]),
        display_server: ApplicationDisplayServer::Wayland,
        background: None,
    }
}

fn wanted_policy(choice: Option<InputMethodChoice>) -> InputMethodPolicy {
    InputMethodPolicy {
        application_id: choice.map(|_| INPUT_METHOD_APPLICATION_ID.to_owned()),
        enabled: choice.is_some_and(|choice| choice.active),
        launch_environment: choice
            .map(|choice| choice.engine.launch_environment())
            .unwrap_or_default(),
    }
}

fn indicator(choice: Option<InputMethodChoice>, connected: bool) -> Option<InputMethodState> {
    let choice = choice.filter(|choice| choice.active)?;
    let name = choice.engine.display_name();
    Some(InputMethodState {
        label: INPUT_METHOD_LABEL.to_owned(),
        detail: if connected {
            format!("Input method: {name}")
        } else {
            format!("Input method: {name} is not running")
        },
    })
}

/// Reconcile broker, engine, and bar with the chosen input method; compares against the broker's
/// accepted declaration rather than a local memo so reloads remain idempotent.
pub(super) fn settle_input_method(state: &mut DesktopState) -> DesktopAction {
    let choice = chosen_input_method(state);
    let facts = state.keyboard.input_method.clone();
    let wanted = wanted_policy(choice);
    let configure = if facts.policy == wanted {
        DesktopAction::None
    } else {
        DesktopAction::ConfigureInputMethod {
            input_method: wanted,
        }
    };
    let start = match choice {
        Some(_) if !facts.connected && !ENGINE_STARTED.with(Cell::get) => {
            ENGINE_STARTED.with(|started| started.set(true));
            start_engine(state)
        }
        _ => DesktopAction::None,
    };
    let shown = indicator(choice, facts.connected);
    if generation_state(state).input_method != shown {
        update_generation_state(state, |generation| generation.input_method = shown);
    }
    desktop_actions([configure, start])
}

/// Starts the engine as a background launch: it opens no window, so it is
/// owed no placeholder and no focus.
fn start_engine(state: &DesktopState) -> DesktopAction {
    let Some(output) = state.outputs.first().copied() else {
        return DesktopAction::None;
    };
    let mut action = launch_application(
        INPUT_METHOD_APPLICATION_ID,
        Rect {
            x: output.x,
            y: output.y,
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

fn ask_for_engine() {
    ENGINE_STARTED.with(|started| started.set(false));
}

#[cfg(test)]
pub(super) fn forget_input_method_engine_started() {
    ask_for_engine();
}

pub(super) fn toggle_input_method(state: &mut DesktopState) {
    let Some(mut choice) = chosen_input_method(state) else {
        return;
    };
    choice.active = !choice.active;
    if choice.active {
        ask_for_engine();
    }
    update_persistent_state(state, |persistent| persistent.input_method = Some(choice));
}

pub(super) fn choose_input_method(state: &mut DesktopState, engine: Option<InputMethodEngine>) {
    let choice = engine.map(|engine| InputMethodChoice {
        engine,
        active: true,
    });
    if choice.is_some() {
        ask_for_engine();
    }
    update_persistent_state(state, |persistent| persistent.input_method = choice);
}

pub(super) fn engine_checkpoint() -> bool {
    ENGINE_STARTED.with(Cell::get)
}
pub(super) fn restore_engine_checkpoint(started: bool) {
    ENGINE_STARTED.with(|slot| slot.set(started));
}
