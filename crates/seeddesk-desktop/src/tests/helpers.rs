pub(super) const fn rect(x: i32, y: i32, width: i32, height: i32) -> Rect {
    Rect {
        x,
        y,
        width,
        height,
    }
}

pub(super) const fn pt(x: f64, y: f64) -> Point {
    Point { x, y }
}

pub(super) const MOD_NONE: ShortcutModifiers = ShortcutModifiers {
    ctrl: false,
    alt: false,
    shift: false,
    logo: false,
};
pub(super) const MOD_CTRL: ShortcutModifiers = ShortcutModifiers {
    ctrl: true,
    ..MOD_NONE
};
pub(super) const MOD_ALT: ShortcutModifiers = ShortcutModifiers {
    alt: true,
    ..MOD_NONE
};
pub(super) const MOD_SHIFT: ShortcutModifiers = ShortcutModifiers {
    shift: true,
    ..MOD_NONE
};
pub(super) const MOD_SUPER: ShortcutModifiers = ShortcutModifiers {
    logo: true,
    ..MOD_NONE
};
pub(super) const MOD_SUPER_SHIFT: ShortcutModifiers = ShortcutModifiers {
    logo: true,
    shift: true,
    ..MOD_NONE
};
pub(super) const MOD_SUPER_ALT: ShortcutModifiers = ShortcutModifiers {
    logo: true,
    alt: true,
    ..MOD_NONE
};
pub(super) const MOD_SUPER_CTRL: ShortcutModifiers = ShortcutModifiers {
    logo: true,
    ctrl: true,
    ..MOD_NONE
};
pub(super) const MOD_CTRL_SHIFT: ShortcutModifiers = ShortcutModifiers {
    ctrl: true,
    shift: true,
    ..MOD_NONE
};
pub(super) const MOD_CTRL_ALT: ShortcutModifiers = ShortcutModifiers {
    ctrl: true,
    alt: true,
    ..MOD_NONE
};
pub(super) const MOD_ALT_SHIFT: ShortcutModifiers = ShortcutModifiers {
    alt: true,
    shift: true,
    ..MOD_NONE
};

pub(super) fn key_press(evdev_code: u32) -> KeyPress {
    KeyPress {
        press_serial: 0,
        other_modifiers: false,
        keysym: 0,
        modifiers: MOD_NONE,
        evdev_code,
        state: ShortcutKeyState::Pressed,
        physical_modifiers: None,
        broker_owned: false,
        remote: false,
        text: None,
    }
}

pub(super) trait KeyPressTestExt {
    fn released(self) -> Self;
    fn key_state(self, state: ShortcutKeyState) -> Self;
    fn mods(self, modifiers: ShortcutModifiers) -> Self;
    fn with_text(self, character: char) -> Self;
    fn with_serial(self, press_serial: u64) -> Self;
    fn with_physical_modifiers(self, modifiers: ShortcutModifiers) -> Self;
    fn with_other_modifiers(self) -> Self;
    fn broker_owned(self) -> Self;
    fn remote(self) -> Self;
}

impl KeyPressTestExt for KeyPress {
    fn released(mut self) -> Self {
        self.state = ShortcutKeyState::Released;
        self
    }

    fn key_state(mut self, state: ShortcutKeyState) -> Self {
        self.state = state;
        self
    }

    fn mods(mut self, modifiers: ShortcutModifiers) -> Self {
        self.modifiers = modifiers;
        self
    }

    fn with_text(mut self, character: char) -> Self {
        self.text = Some(character);
        self
    }

    fn with_serial(mut self, press_serial: u64) -> Self {
        self.press_serial = press_serial;
        self
    }

    fn with_physical_modifiers(mut self, modifiers: ShortcutModifiers) -> Self {
        self.physical_modifiers = Some(modifiers);
        self
    }

    fn with_other_modifiers(mut self) -> Self {
        self.other_modifiers = true;
        self
    }

    fn broker_owned(mut self) -> Self {
        self.broker_owned = true;
        self
    }

    fn remote(mut self) -> Self {
        self.remote = true;
        self
    }
}

pub(super) fn pointer_button_on(
    button: u32,
    position: Point,
    state: DesktopPointerButtonState,
    target_window: Option<u64>,
) -> DesktopEvent {
    DesktopEvent::PointerButton {
        origin: seeddesk_core::desktop_protocol::PointerButtonOrigin::Native,
        source_time: test_input_time(),
        press_sequence: test_pointer_sequence(state),
        position,
        button,
        state,
        target_window,
    }
}

pub(super) fn pointer_button_event(
    button: u32,
    position: Point,
    state: DesktopPointerButtonState,
) -> DesktopEvent {
    pointer_button_on(button, position, state, None)
}

pub(super) fn pointer_down_event(button: u32, position: Point) -> DesktopEvent {
    pointer_button_event(button, position, DesktopPointerButtonState::Pressed)
}

pub(super) fn pointer_up_event(button: u32, position: Point) -> DesktopEvent {
    pointer_button_event(button, position, DesktopPointerButtonState::Released)
}

pub(super) fn pointer_motion(x: f64, y: f64) -> DesktopEvent {
    DesktopEvent::PointerMotion { position: pt(x, y) }
}

pub(super) fn window_move_request(window: u64) -> DesktopEvent {
    DesktopEvent::WindowMoveRequested {
        drag_id: None,
        move_origin: None,
        window,
        button: PRIMARY_POINTER_BUTTON,
        grab_offset: None,
    }
}

pub(super) fn capture_ended_event(
    capture: u64,
    frames: u64,
    outcome: DesktopCaptureOutcome,
) -> DesktopEvent {
    DesktopEvent::DesktopCaptureEnded {
        audio_lost: Vec::new(),
        capture,
        frames,
        outcome,
    }
}

pub(super) fn background_job_ended(job: u64, outcome: BackgroundJobOutcome) -> DesktopEvent {
    DesktopEvent::BackgroundJobEnded { job, outcome }
}

pub(super) fn test_installed_app(
    name: &str,
    desktop_id: &str,
    command: &[&str],
) -> program::Application {
    program::Application {
        name: name.to_owned(),
        detail: String::new(),
        icon: String::new(),
        categories: Vec::new(),
        search: name.to_lowercase(),
        command: command.iter().map(|arg| (*arg).to_owned()).collect(),
        desktop_id: desktop_id.to_owned(),
        dbus_name: None,
        terminal: false,
        directory: None,
        actions: Vec::new(),
        exec: String::new(),
        mime_types: Vec::new(),
        takes_file: false,
        desktop_file: None,
        exec_arg: None,
        flatpak: None,
    }
}

pub(super) fn test_window(id: u64, rectangle: Rect) -> DesktopWindow {
    DesktopWindow {
        launch_context: 0,
        client_connection: 0,
        id,
        rectangle,
        mapped: true,
        application_id: None,
        application_instance: None,
        external_parent_handles: Vec::new(),
        client_modal: false,
        client_app_id: String::new(),
        menu_entries: Vec::new(),
        title: String::new(),
        decoration: WindowDecoration::Client,
        parent: None,
        arrival: WindowArrival::Launched,
        client_size: None,
        size_limits: WindowSizeLimits::default(),
        presentation: WindowPresentation::default(),
    }
}

pub(super) trait DesktopWindowTestExt {
    fn with_app(self, application_id: &str) -> Self;
    fn with_instance(self, instance: DesktopApplicationInstance) -> Self;
    fn with_decoration(self, decoration: WindowDecoration) -> Self;
    fn unmapped(self) -> Self;
}

impl DesktopWindowTestExt for DesktopWindow {
    fn with_app(mut self, application_id: &str) -> Self {
        self.application_id = Some(application_id.to_owned());
        self
    }

    fn with_instance(mut self, instance: DesktopApplicationInstance) -> Self {
        self.application_instance = Some(instance);
        self
    }

    fn with_decoration(mut self, decoration: WindowDecoration) -> Self {
        self.decoration = decoration;
        self
    }

    fn unmapped(mut self) -> Self {
        self.mapped = false;
        self
    }
}

pub(super) fn expected_launch(application_id: &str, rectangle: Rect) -> DesktopAction {
    DesktopAction::LaunchApplication {
        image_declaration: Some(expected_registered_launch_image(application_id)),
        required_executable: None,
        service_context: expected_registered_launch_context(application_id),
        launch_context: 0,
        application_id: application_id.to_owned(),
        rectangle,
        size: LaunchSize::Desktop,
        parameters: expected_launch_parameters(BTreeMap::new()),
        kept_open_paths: Vec::new(),
        activation_target: LaunchActivationTarget::RegisteredApplication,
        activation_source: LaunchActivationSource::Desktop,
        clipboard_without_focus: false,
        desktop_tools: false,
    }
}

pub(super) trait LaunchActionTestExt {
    fn with_launch_context(self, launch_context: u64) -> Self;
    fn with_parameters(self, parameters: BTreeMap<String, Vec<u8>>) -> Self;
    fn with_size(self, size: LaunchSize) -> Self;
    fn with_activation_target(self, target: LaunchActivationTarget) -> Self;
    fn without_image(self) -> Self;
    fn with_image_declaration(
        self,
        declaration: Option<seeddesk_core::launch_image::LaunchImageDeclaration>,
    ) -> Self;
}

impl LaunchActionTestExt for DesktopAction {
    #[track_caller]
    fn with_launch_context(mut self, value: u64) -> Self {
        let DesktopAction::LaunchApplication { launch_context, .. } = &mut self else {
            panic!("expected LaunchApplication action, got {self:?}");
        };
        *launch_context = value;
        self
    }

    #[track_caller]
    fn with_parameters(mut self, extra: BTreeMap<String, Vec<u8>>) -> Self {
        let DesktopAction::LaunchApplication { parameters, .. } = &mut self else {
            panic!("expected LaunchApplication action, got {self:?}");
        };
        *parameters = expected_launch_parameters(extra);
        self
    }

    #[track_caller]
    fn with_size(mut self, value: LaunchSize) -> Self {
        let DesktopAction::LaunchApplication { size, .. } = &mut self else {
            panic!("expected LaunchApplication action, got {self:?}");
        };
        *size = value;
        self
    }

    #[track_caller]
    fn with_activation_target(mut self, target: LaunchActivationTarget) -> Self {
        let DesktopAction::LaunchApplication {
            activation_target, ..
        } = &mut self
        else {
            panic!("expected LaunchApplication action, got {self:?}");
        };
        *activation_target = target;
        self
    }

    #[track_caller]
    fn without_image(mut self) -> Self {
        let DesktopAction::LaunchApplication {
            image_declaration, ..
        } = &mut self
        else {
            panic!("expected LaunchApplication action, got {self:?}");
        };
        *image_declaration = None;
        self
    }

    #[track_caller]
    fn with_image_declaration(
        mut self,
        declaration: Option<seeddesk_core::launch_image::LaunchImageDeclaration>,
    ) -> Self {
        let DesktopAction::LaunchApplication {
            image_declaration, ..
        } = &mut self
        else {
            panic!("expected LaunchApplication action, got {self:?}");
        };
        *image_declaration = declaration;
        self
    }
}

#[track_caller]
pub(super) fn expect_updated(response: DesktopResponse) -> (DesktopState, DesktopAction) {
    let DesktopResponse::Updated { state, action, .. } = response else {
        panic!("expected updated desktop response, got {response:?}");
    };
    (state, action)
}

#[track_caller]
pub(super) fn expect_restored(response: DesktopResponse) -> DesktopState {
    let DesktopResponse::Restored { state } = response else {
        panic!("expected restored desktop response, got {response:?}");
    };
    state
}

#[track_caller]
pub(super) fn restore_state(state: DesktopState) -> DesktopState {
    expect_restored(restore(state))
}

#[track_caller]
pub(super) fn expect_key(response: DesktopResponse) -> (DesktopState, DesktopAction, bool) {
    let DesktopResponse::Key {
        state,
        action,
        consumed,
        ..
    } = response
    else {
        panic!("expected key desktop response, got {response:?}");
    };
    (state, action, consumed)
}

#[track_caller]
pub(super) fn send_event(
    state: DesktopState,
    event: DesktopEvent,
) -> (DesktopState, DesktopAction) {
    expect_updated(handle_request(
        BrokerRequest::Event { state, event },
        &DesktopPolicy::default(),
    ))
}

#[track_caller]
pub(super) fn send_key(state: DesktopState, key: KeyPress) -> (DesktopState, DesktopAction, bool) {
    expect_key(handle_request(
        BrokerRequest::Key {
            state,
            key,
            source: seeddesk_core::desktop_protocol::KeyInputSource::Physical,
        },
        &DesktopPolicy::default(),
    ))
}

#[track_caller]
pub(super) fn send_answered_event(
    state: DesktopState,
    event: DesktopEvent,
) -> (DesktopState, DesktopAction) {
    expect_updated(answered_event(state, event))
}

#[track_caller]
pub(super) fn validated_event_action(
    state: DesktopState,
    event: DesktopEvent,
) -> (DesktopState, DesktopAction) {
    let before = state.clone();
    let (state, action) = expect_updated(answered_event(state, event));
    validate_migration(&before, &state).expect("every answer is one the broker adopts");
    (state, action)
}

#[track_caller]
pub(super) fn validated_event(state: DesktopState, event: DesktopEvent) -> DesktopState {
    validated_event_action(state, event).0
}

#[track_caller]
pub(super) fn validated_wake(state: DesktopState, elapsed_micros: u64) -> DesktopState {
    validated_event(state, DesktopEvent::Wake { elapsed_micros })
}

#[track_caller]
pub(super) fn validated_wake_action(
    state: DesktopState,
    elapsed_micros: u64,
) -> (DesktopState, DesktopAction) {
    validated_event_action(state, DesktopEvent::Wake { elapsed_micros })
}

pub(super) fn flatten_actions(action: DesktopAction) -> Vec<DesktopAction> {
    match action {
        DesktopAction::Batch { actions } => actions.into_iter().flat_map(flatten_actions).collect(),
        other => vec![other],
    }
}

#[track_caller]
pub(super) fn expect_batch(action: DesktopAction) -> Vec<DesktopAction> {
    let DesktopAction::Batch { actions } = action else {
        panic!("expected batch action, got {action:?}");
    };
    actions
}

#[track_caller]
pub(super) fn expect_batch_ref(action: &DesktopAction) -> &[DesktopAction] {
    let DesktopAction::Batch { actions } = action else {
        panic!("expected batch action, got {action:?}");
    };
    actions
}

#[track_caller]
pub(super) fn expect_service_reply(action: &DesktopAction) -> (u64, &[u8]) {
    let DesktopAction::AnswerDesktopServiceRequest { request, body } = action else {
        panic!("expected desktop service reply, got {action:?}");
    };
    (*request, body.as_slice())
}

#[track_caller]
pub(super) fn decode_service_reply<T: serde::de::DeserializeOwned>(action: &DesktopAction) -> T {
    let (_, body) = expect_service_reply(action);
    serde_json::from_slice(body).expect("service reply should decode as JSON")
}

#[track_caller]
pub(super) fn find_service_reply_bytes(action: &DesktopAction, expected_request: u64) -> &[u8] {
    fn walk(action: &DesktopAction, expected_request: u64) -> Option<&[u8]> {
        match action {
            DesktopAction::AnswerDesktopServiceRequest { request, body }
                if *request == expected_request =>
            {
                Some(body.as_slice())
            }
            DesktopAction::Batch { actions } => {
                actions.iter().find_map(|item| walk(item, expected_request))
            }
            _ => None,
        }
    }
    walk(action, expected_request)
        .unwrap_or_else(|| panic!("no reply to request {expected_request} in {action:?}"))
}

#[track_caller]
pub(super) fn decode_service_reply_for<T: serde::de::DeserializeOwned>(
    action: &DesktopAction,
    expected_request: u64,
) -> T {
    serde_json::from_slice(find_service_reply_bytes(action, expected_request))
        .expect("service reply should decode as JSON")
}

pub(super) struct LaunchActionView<'a> {
    pub(super) application_id: &'a str,
    pub(super) rectangle: Rect,
    pub(super) size: LaunchSize,
    pub(super) parameters: &'a BTreeMap<String, Vec<u8>>,
    pub(super) activation_target: LaunchActivationTarget,
    pub(super) activation_source: LaunchActivationSource,
    pub(super) launch_context: u64,
    pub(super) image_declaration: Option<&'a seeddesk_core::launch_image::LaunchImageDeclaration>,
    pub(super) required_executable: Option<&'a seeddesk_core::desktop_protocol::ExecutableLeaseRef>,
    pub(super) service_context: &'a BTreeMap<String, String>,
    pub(super) clipboard_without_focus: bool,
    pub(super) desktop_tools: bool,
}

#[track_caller]
pub(super) fn expect_launch(action: &DesktopAction) -> LaunchActionView<'_> {
    let DesktopAction::LaunchApplication {
        application_id,
        rectangle,
        size,
        parameters,
        kept_open_paths: _,
        activation_target,
        activation_source,
        launch_context,
        image_declaration,
        required_executable,
        service_context,
        clipboard_without_focus,
        desktop_tools,
    } = action
    else {
        panic!("expected LaunchApplication action, got {action:?}");
    };
    LaunchActionView {
        application_id,
        rectangle: *rectangle,
        size: *size,
        parameters,
        activation_target: activation_target.clone(),
        activation_source: activation_source.clone(),
        launch_context: *launch_context,
        image_declaration: image_declaration.as_ref(),
        required_executable: required_executable.as_ref(),
        service_context,
        clipboard_without_focus: *clipboard_without_focus,
        desktop_tools: *desktop_tools,
    }
}

/// Restores the thread-local appearance snapshot (and optional caches) on drop,
/// even when a test unwinds.
pub(super) struct AppearanceGuard {
    previous: seeddesk_ui::appearance::Snapshot,
    previous_available:
        Option<std::sync::Arc<seeddesk_ui::appearance::theme::repository::AvailableThemes>>,
    clear_fonts: bool,
    on_drop: Option<fn()>,
}

impl AppearanceGuard {
    pub(super) fn capture() -> Self {
        Self {
            previous: seeddesk_ui::appearance::current(),
            previous_available: None,
            clear_fonts: false,
            on_drop: None,
        }
    }

    pub(super) fn default_with_fonts() -> Self {
        let previous = seeddesk_ui::appearance::current();
        seeddesk_ui::appearance::adopt(seeddesk_ui::appearance::Snapshot::default());
        GLYPHS.with(|cache| cache.borrow_mut().clear());
        TEXT_WIDTHS.with(|cache| cache.borrow_mut().clear());
        Self {
            previous,
            previous_available: None,
            clear_fonts: true,
            on_drop: None,
        }
    }

    #[track_caller]
    pub(super) fn theme(
        theme: &str,
        adjust: impl FnOnce(&mut seeddesk_ui::appearance::Snapshot),
    ) -> Self {
        let guard = Self::capture();
        let mut snapshot = guard.previous.clone();
        snapshot.preferences.theme = seeddesk_ui::appearance::theme::ThemeName::new(theme)
            .expect("a name a preference holds");
        snapshot.theme = None;
        adjust(&mut snapshot);
        seeddesk_ui::appearance::adopt(snapshot);
        forget_processor_art();
        guard
    }

    #[track_caller]
    pub(super) fn shipped_theme(theme: &str, reduced_motion: bool, particles: bool) -> Self {
        let guard = Self::capture();
        let mut snapshot = guard.previous.clone();
        snapshot.preferences.theme = seeddesk_ui::appearance::theme::ThemeName::new(theme)
            .expect("a name a preference holds");
        snapshot.preferences.reduced_motion = reduced_motion;
        let mut chosen = seeddesk_ui::appearance::theme::named(theme).expect("a shipped theme");
        if !particles {
            chosen.particles = Default::default();
        }
        snapshot.theme = Some(std::sync::Arc::new(
            seeddesk_ui::appearance::theme::Published {
                accent: snapshot.preferences.accent,
                theme: chosen,
            },
        ));
        seeddesk_ui::appearance::adopt(snapshot);
        forget_processor_art();
        guard
    }

    #[track_caller]
    pub(super) fn published(
        theme: seeddesk_ui::appearance::theme::Theme,
        adjust: impl FnOnce(&mut seeddesk_ui::appearance::Snapshot),
    ) -> Self {
        let guard = Self::capture();
        let mut snapshot = guard.previous.clone();
        snapshot.preferences.theme = seeddesk_ui::appearance::theme::ThemeName::new(&theme.name)
            .expect("a name a preference holds");
        adjust(&mut snapshot);
        snapshot.theme = Some(std::sync::Arc::new(
            seeddesk_ui::appearance::theme::Published {
                accent: snapshot.preferences.accent,
                theme,
            },
        ));
        seeddesk_ui::appearance::adopt(snapshot);
        forget_processor_art();
        guard
    }

    #[track_caller]
    pub(super) fn adopting(
        theme: seeddesk_ui::appearance::theme::Theme,
        adjust: impl FnOnce(&mut seeddesk_ui::appearance::Snapshot),
    ) -> Self {
        let guard = Self::capture();
        let mut snapshot = guard.previous.clone();
        snapshot.preferences.theme = seeddesk_ui::appearance::theme::ThemeName::new(&theme.name)
            .expect("a name a preference holds");
        adjust(&mut snapshot);
        snapshot.theme = Some(std::sync::Arc::new(
            seeddesk_ui::appearance::theme::Published {
                accent: snapshot.preferences.accent,
                theme: theme.resolved(snapshot.preferences.accent),
            },
        ));
        seeddesk_ui::appearance::adopt(snapshot);
        forget_processor_art();
        guard
    }

    /// Adopts a copy of a shipped theme installed as an external Asset
    /// Repository theme (`repository:demo:<theme>`) so tests can exercise the
    /// untrusted-theme protection boundary alongside the built-in one.
    #[track_caller]
    pub(super) fn repository_theme(
        theme: &str,
        adjust: impl FnOnce(&mut seeddesk_ui::appearance::Snapshot),
    ) -> Self {
        use seeddesk_ui::appearance::theme::repository::{
            self, AvailableThemes, RepositoryTheme, RepositoryThemes, RequestedAccess,
        };
        let mut guard = Self::capture();
        guard.previous_available = Some(repository::available());
        let base = seeddesk_ui::appearance::theme::named(theme).expect("a shipped theme");
        let entries = RepositoryThemes {
            schema: repository::CATALOGUE_SCHEMA,
            themes: vec![RepositoryTheme {
                repository: "demo".into(),
                id: theme.into(),
                commit: "a".repeat(40),
                request: Some(RequestedAccess {
                    source_sha256: "b".repeat(64),
                    run_module: true,
                    draw_overlay: true,
                    read_screen: true,
                    read_pointer: true,
                    react_to_windows: true,
                    deform_windows: true,
                    link_controls: true,
                }),
                theme: base,
            }],
        };
        repository::adopt_available(std::sync::Arc::new(AvailableThemes::of(&entries, None)));
        let reference = format!("repository:demo:{theme}");
        let mut snapshot = guard.previous.clone();
        snapshot.preferences.theme = seeddesk_ui::appearance::theme::ThemeName::new(&reference)
            .expect("a repository theme reference");
        snapshot.theme = None;
        adjust(&mut snapshot);
        seeddesk_ui::appearance::adopt(snapshot);
        forget_processor_art();
        guard
    }

    pub(super) fn with_cleanup(mut self, cleanup: fn()) -> Self {
        self.on_drop = Some(cleanup);
        self
    }
}

pub(super) fn app_service_call(
    state: &mut DesktopState,
    request: u64,
    application_id: &str,
    launch_serial: u64,
    origin: DesktopServiceOrigin,
    body: Vec<u8>,
) -> DesktopAction {
    handle_desktop_service_request(
        state,
        request,
        DesktopServiceRequestSource::Application,
        application_id.to_owned(),
        DesktopApplicationInstance::Launch {
            serial: launch_serial,
        },
        origin,
        body,
        false,
    )
}

pub(super) fn registered_service_call(
    state: &mut DesktopState,
    request: u64,
    application_id: &str,
    launch_serial: u64,
    origin: DesktopServiceOrigin,
    body: Vec<u8>,
) -> DesktopAction {
    as_registered_program(
        state,
        request,
        DesktopServiceRequestSource::Application,
        application_id.to_owned(),
        DesktopApplicationInstance::Launch {
            serial: launch_serial,
        },
        origin,
        body,
        false,
    )
}

pub(super) fn portal_service_call(
    state: &mut DesktopState,
    request: u64,
    application_id: &str,
    instance: DesktopApplicationInstance,
    origin: DesktopServiceOrigin,
    body: Vec<u8>,
) -> DesktopAction {
    handle_portal_service_request(
        state,
        request,
        application_id.to_owned(),
        instance,
        origin,
        body,
        false,
    )
}

#[track_caller]
pub(super) fn expect_launch_and_reply(
    action: &DesktopAction,
) -> (LaunchActionView<'_>, &DesktopAction) {
    let actions = expect_batch_ref(action);
    assert_eq!(
        actions.len(),
        2,
        "expected [launch, reply] batch, got {actions:?}"
    );
    (expect_launch(&actions[0]), &actions[1])
}

pub(super) struct StartCaptureView<'a> {
    pub(super) capture: u64,
    pub(super) application_id: &'a str,
    pub(super) parameters: &'a BTreeMap<String, Vec<u8>>,
    pub(super) source: &'a DesktopCaptureSource,
    pub(super) scale_percent: u32,
    pub(super) frames_per_second: u32,
}

#[track_caller]
pub(super) fn expect_start_capture(action: &DesktopAction) -> StartCaptureView<'_> {
    let DesktopAction::StartDesktopCapture {
        capture,
        application_id,
        parameters,
        source,
        scale_percent,
        frames_per_second,
    } = action
    else {
        panic!("expected StartDesktopCapture action, got {action:?}");
    };
    StartCaptureView {
        capture: *capture,
        application_id: application_id.as_str(),
        parameters,
        source,
        scale_percent: *scale_percent,
        frames_per_second: *frames_per_second,
    }
}

#[track_caller]
pub(super) fn expect_start_capture_id(action: &DesktopAction) -> u64 {
    expect_start_capture(action).capture
}

pub(super) struct BackgroundJobView<'a> {
    pub(super) job: u64,
    pub(super) application_id: &'a str,
    pub(super) parameters: &'a BTreeMap<String, Vec<u8>>,
    pub(super) timeout_millis: u64,
}

#[track_caller]
pub(super) fn expect_background_job(action: &DesktopAction) -> BackgroundJobView<'_> {
    let DesktopAction::StartBackgroundJob {
        job,
        application_id,
        parameters,
        timeout_millis,
    } = action
    else {
        panic!("expected StartBackgroundJob action, got {action:?}");
    };
    BackgroundJobView {
        job: *job,
        application_id: application_id.as_str(),
        parameters,
        timeout_millis: *timeout_millis,
    }
}

pub(super) struct ConfigureDisplaysView<'a> {
    pub(super) displays: &'a [DisplayConfiguration],
    pub(super) timeout_seconds: u32,
    pub(super) persistent_state: &'a serde_json::Value,
}

#[track_caller]
pub(super) fn expect_configure_displays(action: &DesktopAction) -> ConfigureDisplaysView<'_> {
    let DesktopAction::ConfigureDisplays {
        displays,
        timeout_seconds,
        persistent_state,
        ..
    } = action
    else {
        panic!("expected ConfigureDisplays action, got {action:?}");
    };
    ConfigureDisplaysView {
        displays: displays.as_slice(),
        timeout_seconds: *timeout_seconds,
        persistent_state,
    }
}

#[track_caller]
pub(super) fn expect_read_clipboard(action: &DesktopAction) -> (u64, &[String]) {
    let DesktopAction::ReadClipboard {
        request,
        mime_types,
    } = action
    else {
        panic!("expected ReadClipboard action, got {action:?}");
    };
    (*request, mime_types.as_slice())
}

#[track_caller]
pub(super) fn expect_set_clipboard(action: &DesktopAction) -> (&[ClipboardContent], bool) {
    let DesktopAction::SetClipboard { contents, remember } = action else {
        panic!("expected SetClipboard action, got {action:?}");
    };
    (contents.as_slice(), *remember)
}

impl Drop for AppearanceGuard {
    fn drop(&mut self) {
        if let Some(available) = self.previous_available.take() {
            seeddesk_ui::appearance::theme::repository::adopt_available(available);
        }
        seeddesk_ui::appearance::adopt(self.previous.clone());
        forget_processor_art();
        if self.clear_fonts {
            GLYPHS.with(|cache| cache.borrow_mut().clear());
            TEXT_WIDTHS.with(|cache| cache.borrow_mut().clear());
        }
        if let Some(cleanup) = self.on_drop {
            cleanup();
        }
    }
}
