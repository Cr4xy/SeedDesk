use super::*;
use seeddesk_core::desktop_protocol::{
    DesktopServiceProcess, PointerHold, WindowMenuEntry, WindowSize, WindowSizeLimits,
    MAX_CURSOR_SPANS, MAX_DESKTOP_SERVICE_PROGRAM_BYTES, MAX_DESKTOP_WAKE_MICROS,
    MIN_DESKTOP_WAKE_MICROS,
};
use std::sync::{PoisonError, RwLock, RwLockReadGuard, RwLockWriteGuard};
/// The generation itself never names a span of time — it only ever asks how
/// far apart two readings of the clock were — but a test that steps the
/// clock by hand has to say by how much.
use std::time::Duration;

/// Every launch carries the known regional snapshot, even for the default
/// profile. Keep action comparisons exact, including their unrelated parameters.
fn expected_launch_parameters(
    mut parameters: BTreeMap<String, Vec<u8>>,
) -> BTreeMap<String, Vec<u8>> {
    parameters.insert(
        "locale-preferences".into(),
        serde_json::to_vec(&seeddesk_locale::Reply::Preferences {
            version: 1,
            preferences: seeddesk_locale::Preferences::default(),
        })
        .unwrap(),
    );
    parameters
}

/// An initial catalog declaration pins no historical revision and grants no
/// authority. Keep exact launch comparisons independent of the selector.
fn expected_registered_launch_image(
    application_id: &str,
) -> seeddesk_core::launch_image::LaunchImageDeclaration {
    seeddesk_core::launch_image::LaunchImageDeclaration {
        source_key: format!("catalog:{application_id}"),
        expected: seeddesk_core::launch_image::ExpectedImage::Registered {
            application_id: application_id.to_owned(),
            revision: None,
        },
    }
}

/// Additive source-slot metadata accompanies a real current catalog entry;
/// helper identities outside that catalog retain their existing empty context.
fn expected_registered_launch_context(application_id: &str) -> BTreeMap<String, String> {
    if matches!(
        application_id,
        DESKTOP_ENTRY_APPLICATION_ID
            | DESKTOP_ENTRY_DBUS_APPLICATION_ID
            | DESKTOP_ENTRY_DBUS_PAYLOAD_APPLICATION_ID
            | AUTOSTART_APPLICATION_ID
            | FILE_OPENER_APPLICATION_ID
            | SEEDTERM_APPLICATION_ID
    ) {
        return BTreeMap::new();
    }
    let applications = catalog_applications();
    let Some(application) = applications.iter().find(|entry| entry.id == application_id) else {
        return BTreeMap::new();
    };
    let key = crate::dynamic_launcher::admission::registered_installation_key(
        &repository_program_spec(application),
        application.repository.as_deref(),
    )
    .unwrap();
    BTreeMap::from([(
        crate::dynamic_launcher::admission::SOURCE_CONTEXT.into(),
        key,
    )])
}

/// Tests in this process share one session-home draft directory where opening the snipping tool
/// claims any abandoned draft.
/// Serialize abandoned-draft tests (write) against tool-opening tests (read) so parallel runs do
/// not race and misreport sweeps.
fn shared_draft_directory() -> &'static RwLock<()> {
    static DRAFTS: OnceLock<RwLock<()>> = OnceLock::new();
    DRAFTS.get_or_init(|| RwLock::new(()))
}

/// Held while a test opens the snipping tool on an empty draft directory.
/// A panic elsewhere poisons nothing worth refusing: the guard protects an
/// ordering, not a value.
fn no_abandoned_draft() -> RwLockReadGuard<'static, ()> {
    shared_draft_directory()
        .read()
        .unwrap_or_else(PoisonError::into_inner)
}

/// Held while a test states an abandoned draft of its own. A test holding
/// this must not reach for the tool-opening helpers, which take the other
/// side of the same lock.
fn one_abandoned_draft() -> RwLockWriteGuard<'static, ()> {
    shared_draft_directory()
        .write()
        .unwrap_or_else(PoisonError::into_inner)
}

/// Reloads refuse any state this generation cannot read, so transient fields added after an older
/// generation must remain optional.
/// Omitted fields must deserialize to nothing waiting, open, or inspected.
#[test]
fn older_transient_shell_state_restores_with_nothing_waiting_or_open() {
    let mut encoded = serde_json::to_value(GenerationState::default()).unwrap();
    for field in [
        "pending_drag",
        "bar_open",
        "peek",
        "warning_window",
        "session_end_directive",
        "display_surface",
    ] {
        assert!(encoded.get(field).is_some_and(serde_json::Value::is_null));
        encoded.as_object_mut().unwrap().remove(field);
    }
    assert_eq!(
        encoded.get("attention_windows"),
        Some(&serde_json::json!([]))
    );
    encoded.as_object_mut().unwrap().remove("attention_windows");
    assert_eq!(
        encoded.get("pending_terminal_command"),
        Some(&serde_json::Value::Null)
    );
    encoded
        .as_object_mut()
        .unwrap()
        .remove("pending_terminal_command");
    assert_eq!(
        serde_json::from_value::<GenerationState>(encoded)
            .expect("a generation must read the state the one it replaces wrote"),
        GenerationState::default()
    );
}

#[test]
fn private_state_requires_every_field_the_current_generation_writes() {
    let mut encoded = serde_json::to_value(GenerationState::default()).unwrap();
    assert!(encoded.get("drag").is_some_and(serde_json::Value::is_null));
    encoded.as_object_mut().unwrap().remove("drag");
    assert!(serde_json::from_value::<GenerationState>(encoded).is_err());

    let persistent = serde_json::to_value(PersistentState::default()).unwrap();
    assert_eq!(
        persistent,
        serde_json::json!({
            "autostart": {},
            "camera": {"entries": []},
            "clipboard_history": {"remember": true, "keep": 100, "never_remember": []},
            "background_portal": {"revision": 0, "records": []},
            "launch_memory": { "sizes": {}, "windowless": [] },
            "lock_after_seconds": 600,
            "shutdown_shortcut": "ask",
            "hidden_bars": [],
            // A desktop that has never mirrored explicitly writes an empty extend_positions map
            // rather than omitting it.
            // Older generations then read back no remembered positions instead of guessing their
            // way out of a mirror.
            "extend_positions": {},
            "pinned": [],
            "full_window_buttons": false,
            "desktop_arrangements": ["free", "free", "free", "free"],
            "do_not_disturb": false,
            "screen_reader": false,
            "zoom": {"on": false, "percent": 200, "follow": "pointer"},
            "bounce_keys": {"on": false, "delay_ms": 500, "behavior": "last_released"},
            "slow_keys": {"on": false, "delay_ms": 300},
            "sticky_keys": false,
            "mouse_keys": false,
            "dwell": {"on": false, "delay_ms": 1000, "tolerance_px": 8},
            "deleted_warnings": [],
            "recording_quality": "balanced",
            "application_shortcuts": [],
            "desktop_shortcuts": {},
            // Explicitly writes keyboard as null when unset so an older generation reads an empty
            // setting rather than inventing a layout.
            "keyboard": null,
            "key_repeat": null,
            "keyboard_layout_mode": "global",
            "input_method": null,
            "dictation": {"enabled": false, "model": "balanced", "language": "auto"},
            "locale": serde_json::to_value(seeddesk_locale::Preferences::default()).unwrap(),
            "mouse_devices": {},
            "tablet_devices": {},
            "mouse_identity_conflicts": [],
            "mouse_identity_history_exhausted": false,
            "power": serde_json::to_value(PowerPreferences::default()).unwrap(),
            "automatic_display": serde_json::to_value(AutomaticDisplayPreferences::default()).unwrap(),
            "display_color": serde_json::to_value(DisplayColorPreferences::default()).unwrap(),
        })
    );
    assert!(
        serde_json::from_value::<PersistentState>(serde_json::json!({})).is_err(),
        "a stored state missing a setting this generation writes is not its own"
    );
    // Only fields with safe takeover defaults for older profiles may be omitted: automatic lock,
    // Super+Escape prompt, empty pins, and resting strip.
    assert_eq!(
        serde_json::from_value::<PersistentState>(serde_json::json!({ "hidden_bars": ["DP-1"] }))
            .expect("a stored desktop written before pinning still reads"),
        PersistentState {
            screen_sharing: Default::default(),
            camera: Default::default(),
            background_portal: Default::default(),
            own_files_allowed: Vec::new(),
            locale: seeddesk_locale::Preferences::default(),
            launch_memory: LaunchMemory::default(),
            application_shortcuts: Vec::new(),
            desktop_shortcuts: DesktopShortcutPreferences::default(),
            custom_commands: Vec::new(),
            window_rules: Vec::new(),
            startup_arrangements: Vec::new(),
            autostart: BTreeMap::new(),
            autostart_tools: BTreeMap::new(),
            power: PowerPreferences::default(),
            automatic_display: AutomaticDisplayPreferences::default(),
            display_color: DisplayColorPreferences::default(),
            lock_after_seconds: LockAfterSeconds::default(),
            shutdown_shortcut: ShutdownShortcut::Ask,
            clipboard_history: ClipboardHistoryPreferences::default(),
            touchpad_gestures: TouchpadGesturePreferences::default(),
            fingerprint_invitation_done: false,
            hidden_bars: BTreeSet::from(["DP-1".to_owned()]),
            bar_edges: BTreeMap::new(),
            extend_positions: BTreeMap::new(),
            pinned: Vec::new(),
            full_window_buttons: false,
            desktop_arrangements: Default::default(),
            more_desktop_arrangements: Vec::new(),
            desktop_count: None,
            desktop_switching: DesktopSwitching::Separately,
            dropdown_terminal_height: None,
            camera_inset_size: None,
            camera_inset_corner: None,
            do_not_disturb: false,
            notification_preferences: BTreeMap::new(),
            screen_reader: false,
            zoom: ZoomChoice::default(),
            bounce_keys: BounceKeys::default(),
            slow_keys: SlowKeys::default(),
            sticky_keys: false,
            mouse_keys: false,
            dwell: seeddesk_ui::accessibility::dwell::DwellSettings::default(),
            deleted_warnings: BTreeSet::new(),
            recording_quality: RecordingQuality::Balanced,
            keyboard: None,
            key_repeat: None,
            keyboard_layout_mode: KeyboardLayoutMode::default(),
            input_method: None,
            dictation: DictationChoice::default(),
            mouse_devices: BTreeMap::new(),
            tablet_devices: BTreeMap::new(),
            mouse_identity_conflicts: Vec::new(),
            mouse_identity_history_exhausted: false,
            shortcut_repositories: BTreeMap::new(),
            startup_data_repositories: BTreeMap::new(),
            carried: BTreeMap::new(),
        },
        "and the keyboard, which a desktop that could not change one never wrote"
    );

    let mut state = desk_state();
    let mut persistent = serde_json::to_value(PersistentState::default()).unwrap();
    persistent["deleted_warnings"] = serde_json::json!(["not-a-warning-identity"]);
    state.persistent_state = persistent.into();
    assert!(
        validate_private_state(&state).is_err(),
        "a carried deletion cannot smuggle a malformed warning identity into the desktop"
    );

    let persistent = PersistentState {
        deleted_warnings: (0..warnings::MAX_WARNINGS)
            .map(|index| warnings::for_test(&format!("warning-{index}"), "Warning", "").identity())
            .collect(),
        ..PersistentState::default()
    };
    assert!(
        serde_json::to_vec(&persistent).unwrap().len()
            < seeddesk_core::desktop_protocol::MAX_PERSISTENT_STATE_BYTES,
        "every warning may be deleted without overflowing the broker's durable-state bound"
    );
}

#[test]
fn persistent_state_accepts_missing_and_unmatched_repository_choice_maps() {
    // A saved state written before the two repository maps existed loads with
    // both empty and validates.
    let without_maps = serde_json::to_value(PersistentState::default()).unwrap();
    assert!(without_maps.get("shortcut_repositories").is_none());
    assert!(without_maps.get("startup_data_repositories").is_none());
    let mut state = desk_state();
    state.persistent_state = without_maps.into();
    validate_private_state(&state).unwrap();

    // Entries whose app id currently has no saved shortcuts or window data are
    // harmless and never cause a state refusal.
    update_persistent_state(&mut state, |persistent| {
        persistent
            .shortcut_repositories
            .insert("absent-shortcut-app".to_owned(), "photos".to_owned());
        persistent
            .startup_data_repositories
            .insert("absent-window-app".to_owned(), "photos".to_owned());
    });
    validate_private_state(&state).unwrap();

    // Exceeding the entry count or text bounds is refused.
    let mut oversized = state.clone();
    update_persistent_state(&mut oversized, |persistent| {
        for index in 0..=MAX_STARTUP_WINDOWS {
            persistent
                .startup_data_repositories
                .insert(format!("app-{index}"), "photos".to_owned());
        }
    });
    assert!(validate_private_state(&oversized).is_err());

    let mut malformed = state;
    update_persistent_state(&mut malformed, |persistent| {
        persistent
            .shortcut_repositories
            .insert("bad\napp".to_owned(), "photos".to_owned());
    });
    assert!(validate_private_state(&malformed).is_err());

    // A first session's null persistent state stays null across restore when
    // there are no unnamed choices to record.
    let mut repo_app = catalog_app("viewer", 800, 600);
    repo_app.repository = Some("photos".to_owned());
    let catalog = hold_catalog(vec![repo_app]);
    let mut fresh = desk_state();
    fresh.persistent_state = Default::default();
    fresh.repository_catalog_id.clone_from(&catalog.identity);
    let DesktopResponse::Restored { state: fresh } = restore(fresh) else {
        panic!("expected restored response");
    };
    assert!(fresh.persistent_state.is_null());
}

/// A preview can remember something before canonical or another chat has
/// heard of it. Both opaque state objects must let that older generation
/// run and must return the unfamiliar value when it changes state of its
/// own; otherwise one preview becomes a one-way door for every other
/// generation, or an older generation silently destroys the newer state.
#[test]
fn private_state_carries_what_another_generation_wrote() {
    let mut state = desk_state();
    state.generation_state = serde_json::to_value(GenerationState::default())
        .expect("default generation state serializes")
        .into();
    state.persistent_state = serde_json::to_value(PersistentState::default())
        .expect("default persistent state serializes")
        .into();
    let future_session = serde_json::json!({ "button": 4, "phase": "open" });
    state.generation_state.edit_json(|wire| {
        wire.as_object_mut()
            .expect("generation state is an object")
            .insert("future_session_feature".to_owned(), future_session.clone());
    });
    let future_setting = serde_json::json!({ "corner": "top_left", "delay_micros": 400 });
    state.persistent_state.edit_json(|wire| {
        wire.as_object_mut()
            .expect("persistent state is an object")
            .insert("future_durable_setting".to_owned(), future_setting.clone());
    });

    validate_private_state(&state)
        .expect("another generation's top-level fields do not prevent activation");
    update_generation_state(&mut state, |generation| {
        generation.cursor_growth = generation.cursor_growth.saturating_add(1);
    });
    update_persistent_state(&mut state, |persistent| {
        persistent.hidden_bars.insert("card0-DP-2".to_owned());
    });

    assert_eq!(
        state
            .generation_state
            .encode()
            .get("future_session_feature"),
        Some(&future_session),
        "changing known session state must retain unfamiliar session state"
    );
    assert_eq!(
        state
            .persistent_state
            .encode()
            .get("future_durable_setting"),
        Some(&future_setting),
        "saving a known setting must retain a newer generation's setting"
    );
    assert_eq!(
        owned_persistent_state(&state).hidden_bars,
        BTreeSet::from(["card0-DP-2".to_owned()]),
        "the fields this generation knows remain ordinary typed state"
    );
}

/// Menus cap width and truncate labels past a bound, so neither PIN_LABEL nor UNPIN_LABEL may reach
/// that bound.
/// Users deciding whether to pin a program must always be able to distinguish the two entries.
#[test]
fn the_entries_about_the_bar_fit_the_widest_menu_a_panel_may_be() {
    for label in [PIN_LABEL, UNPIN_LABEL] {
        let width = text_width(body_font(), label);
        assert!(
            width + menu_row_padding() * 2 + menu_row_inset() * 2 <= WINDOW_MENU_MAX_WIDTH,
            "{label:?} is {width} wide and does not fit a window menu"
        );
    }
}

/// Pinned programs are durable across generations and must serialize by stable identity, never
/// table order or mutable display names.
#[test]
fn a_pinned_program_travels_as_the_identity_it_names() {
    assert_eq!(
        serde_json::to_value(PinnedProgram::Declared("org.gnome.Nautilus".to_owned())).unwrap(),
        serde_json::json!({ "declared": "org.gnome.Nautilus" })
    );
    assert_eq!(
        serde_json::to_value(PinnedProgram::Own(TERMINAL_APPLICATION_ID.to_owned())).unwrap(),
        serde_json::json!({ "own": "terminal" })
    );
    // A window still travels as the bare identifier it always was, so a
    // menu or a drag standing open across a reload means the same thing to
    // the desktop taking over as to the one handing it on.
    assert_eq!(
        serde_json::to_value(BarTarget::Window(7)).unwrap(),
        serde_json::json!(7)
    );
    assert_eq!(
        serde_json::from_value::<BarTarget>(serde_json::json!(7)).unwrap(),
        BarTarget::Window(7)
    );
    let pinned = BarTarget::Pinned(PinnedProgram::Declared("firefox".to_owned()));
    assert_eq!(
        serde_json::from_value::<BarTarget>(serde_json::to_value(&pinned).unwrap()).unwrap(),
        pinned
    );
}

/// Wire responses omit unchanged scene elements, which the broker fills back in before downstream
/// code sees the state.
/// Run tests through the same resolution so missing scenes do not pass assertions like 'no menu is
/// drawn' vacuously.
fn handle_request(request: BrokerRequest, policy: &DesktopPolicy) -> DesktopResponse {
    resolve_request_answer(request, |request| super::handle_request(request, policy))
}

/// The accessibility finalizers return the same wire state as ordinary input;
/// the broker reconstructs it before handing it to the next request as well.
fn answer_with_reader(request: BrokerRequest, policy: &DesktopPolicy) -> DesktopResponse {
    resolve_request_answer(request, |request| {
        super::answer_with_reader(request, policy)
    })
}

fn resolve_request_answer(
    request: BrokerRequest,
    answer: impl FnOnce(BrokerRequest) -> DesktopResponse,
) -> DesktopResponse {
    let held = match &request {
        BrokerRequest::Restore { state, .. }
        | BrokerRequest::Key { state, .. }
        | BrokerRequest::Event { state, .. } => Some(state.clone()),
        BrokerRequest::Hello { .. } => None,
    };
    let mut response = answer(request);
    if let Some(held) = held {
        match &mut response {
            DesktopResponse::Restored { state }
            | DesktopResponse::Key { state, .. }
            | DesktopResponse::Updated { state, .. } => {
                state.mutate_composition_outputs(|protocol| {
                    protocol
                        .resolve_composition_splices_from(&held)
                        .expect("the broker must be able to rebuild what the generation spliced");
                    protocol
                        .resolve_held_raster_images_from(&held)
                        .expect("the broker must be holding every image the generation named");
                    protocol.adopt_unchanged_scene_from(&held);
                });
            }
            DesktopResponse::Hello { .. } | DesktopResponse::Rejected { .. } => {}
        }
    }
    response
}

fn restore(state: DesktopState) -> DesktopResponse {
    handle_request(
        BrokerRequest::Restore {
            state,
            repository_catalog: None,
        },
        &DesktopPolicy::default(),
    )
}

#[test]
fn appearance_wire_refuses_the_broker_contract_without_x_settings() {
    let answer = handle_request(
        BrokerRequest::Hello {
            api_version: 47,
            session_home: "/unused-old-appearance-contract".into(),
            session_user: "fixture".into(),
            seeddesk_checkout: None,
        },
        &DesktopPolicy::default(),
    );
    assert!(matches!(answer, DesktopResponse::Rejected { reason }
        if reason.contains("Restart SeedDesk")));

    let mut old = click_focus_state();
    old.schema = 32;
    assert!(matches!(restore(old), DesktopResponse::Rejected { reason }
        if reason.contains("state schema 32 does not equal required schema")));
}

use seeddesk_core::desktop_protocol::{
    validate_migration, ApplicationIdleInhibitor, DesktopActivity, DesktopWindow, ShortcutKeyState,
    ShortcutModifiers, WindowPresentation,
};

fn mode(width: i32, height: i32, refresh_mhz: i32) -> DisplayMode {
    DisplayMode {
        width,
        height,
        refresh_mhz,
    }
}

/// Matches the broker guarantee and validate_migration rule of one display per output, with the
/// first display primary.
/// Each display advertises two refresh rates at its size so refresh-rate stepping tests have a
/// target.
fn displays_for(outputs: &[Rect]) -> Vec<DesktopDisplay> {
    outputs
        .iter()
        .copied()
        .enumerate()
        .map(|(index, output)| DesktopDisplay {
            adaptive_sync: Default::default(),
            adaptive_sync_state: Default::default(),
            physical: None,
            output_color: None,
            orientation: Default::default(),
            mirror_of: None,
            name: format!("card0-DP-{}", index + 1),
            modes: vec![
                mode(output.width, output.height, 144_000),
                mode(output.width, output.height, 60_000),
            ],
            mode: mode(output.width, output.height, 60_000),
            scale_percent: 100,
            primary: index == 0,
        })
        .collect()
}

pub(super) fn rehome_displays(state: &mut DesktopState) {
    state.displays = displays_for(&state.outputs);
}

/// Most pre-existing behavior tests are about a different wake source.
/// Keep automatic locking out of those fixtures; the dedicated idle tests
/// below exercise the protective new-profile default and every transition.
fn no_automatic_lock_preference() -> serde_json::Value {
    serde_json::to_value(PersistentState {
        lock_after_seconds: LockAfterSeconds(0),
        ..PersistentState::default()
    })
    .unwrap()
}

pub(crate) fn click_focus_state() -> DesktopState {
    program::ensure_completed_test_catalog();
    if !MENU_CATALOG_OPEN.with(Cell::get) && !program::catalog_refresh_pending() {
        let _ = menu_items();
    }
    let mut state = screen_state(pt(10.0, 10.0), &[rect(0, 0, 800, 600)]);
    state.revision = 3;
    state.windows = vec![
        test_window(1, rect(0, 0, 300, 300)).with_app("first"),
        test_window(2, rect(100, 100, 300, 300)).with_app("second"),
        test_window(3, rect(100, 100, 300, 300))
            .with_app("unmapped")
            .unmapped(),
    ];
    state.focused_window = Some(1);
    state
}

fn output() -> Rect {
    rect(0, 0, 800, 600)
}

/// One output judged by its geometry alone, which is what every output a
/// test does not deliberately hide the bar on carries.
fn shell(rectangle: Rect) -> ShellOutput {
    ShellOutput::sized(rectangle)
}

/// Apply the generic text endpoint as a broker fixture, leaving every other
/// action for the existing behavioral assertion. Context bytes and placement
/// are checked against the current editor, not merely ignored as extra actions.
fn apply_test_text_input(state: &DesktopState, action: DesktopAction) -> DesktopAction {
    match action {
        DesktopAction::SetTextInput { context } => {
            assert_eq!(context, shell_text_input_context());
            if let Some(context) = context {
                seeddesk_core::desktop_protocol::validate_desktop_text_input(
                    &context,
                    &state.outputs,
                )
                .unwrap();
                let editor = if context.context.purpose == seeddesk_ui::composition::Purpose::Search
                {
                    menu_session().editor
                } else {
                    desktop_rename()
                        .expect("normal shell context belongs to rename")
                        .editor
                };
                let expected = seeddesk_ui::composition::Window::new(
                    editor.text(),
                    editor.caret(),
                    editor.anchor(),
                )
                .ok()
                .map(|window| window.surrounding);
                assert_eq!(context.context.surrounding, expected);
            }
            DesktopAction::None
        }
        DesktopAction::Batch { actions } => desktop_actions(
            actions
                .into_iter()
                .map(|action| apply_test_text_input(state, action)),
        ),
        other => other,
    }
}

fn press_at(state: DesktopState, x: f64, y: f64) -> (DesktopState, DesktopAction) {
    press_button_at(state, x, y, RESIZE_BUTTON)
}

fn press_button_at(
    state: DesktopState,
    x: f64,
    y: f64,
    button: u32,
) -> (DesktopState, DesktopAction) {
    let _bar_button_clock = HeldBarButtonClock::at_now();
    let (state, pressed_action) = pointer_down_button_at(state, x, y, button);
    let (state, released_action) = send_event(state, pointer_up_event(button, Point { x, y }));
    let released_action = apply_test_text_input(&state, released_action);
    let action = if released_action == DesktopAction::None {
        pressed_action
    } else {
        released_action
    };
    (state, action)
}

fn pointer_down_at(state: DesktopState, x: f64, y: f64) -> (DesktopState, DesktopAction) {
    pointer_down_button_at(state, x, y, RESIZE_BUTTON)
}

fn pointer_down_button_at(
    state: DesktopState,
    x: f64,
    y: f64,
    button: u32,
) -> (DesktopState, DesktopAction) {
    let (state, action) = send_event(state, pointer_down_event(button, Point { x, y }));
    let action = apply_test_text_input(&state, action);
    (state, action)
}

fn open_menu(state: DesktopState) -> DesktopState {
    let button = menu_button_rect(shell(output()));
    let (state, action) = press_at(state, f64::from(button.x) + 2.0, f64::from(button.y) + 2.0);
    assert_eq!(action, DesktopAction::None);
    assert!(open_menu_output(&state).is_some(), "the menu must be open");
    state
}

fn units(logical: i32) -> i32 {
    logical * SCENE_UNITS_PER_PIXEL
}

fn is_sprout_run(rgba: [u8; 4]) -> bool {
    (1..=255).any(|coverage| premultiplied_rgba(seed_rgba(), coverage) == rgba)
}

fn center_of(rectangle: Rect) -> Point {
    pt(
        f64::from(rectangle.x) + f64::from(rectangle.width) / 2.0,
        f64::from(rectangle.y) + f64::from(rectangle.height) / 2.0,
    )
}

/// Narrows the menu to SeedDesk's own apps by name and returns that row's center.
/// Filtering to Own keeps coordinates deterministic across machines regardless of locally installed
/// apps.
fn menu_row_center_on(output: Rect, label: &str) -> Point {
    update_menu_session(|session| {
        session.editor = Editor::with_text(label.to_owned());
        session.filter = MenuFilter::Own;
        session.first = 0;
        session.selected = 0;
    });
    let layout = menu_layout(shell(output)).expect("the menu must lay out on this screen");
    let items = menu_items();
    let row = layout
        .rows
        .iter()
        .find(|row| {
            layout
                .matched
                .get(row.matched)
                .is_some_and(|index| &*items[*index].name == label)
        })
        .unwrap_or_else(|| panic!("the menu must list {label:?}"));
    center_of(row.rectangle)
}

fn menu_row_center(label: &str) -> Point {
    menu_row_center_on(output(), label)
}

fn menu_footer_center_on(output: Rect, label: &str) -> Point {
    let layout = menu_layout(shell(output)).expect("the menu must lay out on this screen");
    let (rectangle, _) = layout
        .footer_buttons
        .iter()
        .find(|(_, index)| SESSION_BUTTONS[*index].label == label)
        .unwrap_or_else(|| panic!("the footer must carry {label:?}"));
    center_of(*rectangle)
}

fn menu_footer_center(label: &str) -> Point {
    menu_footer_center_on(output(), label)
}

#[test]
fn one_answered_request_reports_this_generation_s_own_share_of_it() {
    // Samples belong to the request that produced them, so nothing may be
    // left over from earlier work on this thread.
    drop(take_samples());
    let response = {
        let _measured = measured(SAMPLE_REQUEST);
        handle_request(
            BrokerRequest::Event {
                state: click_focus_state(),
                event: pointer_motion(40.0, 40.0),
            },
            &DesktopPolicy::default(),
        )
    };
    let DesktopResponse::Updated { .. } = response else {
        panic!("pointer input must return updated desktop state");
    };
    let samples = take_samples();
    seeddesk_core::desktop_protocol::validate_generation_samples(&samples).unwrap();
    let named = |name: &str| samples.iter().find(|sample| sample.name == name);
    let request = named(SAMPLE_REQUEST).expect("the whole request is measured");
    let refresh = named(SAMPLE_SCENE_REFRESH).expect("composing the scene is measured");
    let compose = named(SAMPLE_SCENE_COMPOSE).expect("each composition pass is counted");
    assert_eq!(request.count, 1);
    // State migration must settle without composing the shell; only post-event refresh composes
    // once.
    // Composing during migration drew 25,000 runs and two content hashes inside the blocking broker
    // round-trip for an open Start menu, then discarded them.
    assert_eq!(refresh.count, 1);
    assert!(compose.count >= refresh.count);
    assert!(request.total_ns >= refresh.total_ns);
    assert_eq!(
        named(SAMPLE_STATE_MIGRATE).map(|sample| sample.count),
        Some(1)
    );

    assert!(take_samples().is_empty());
}

#[test]
fn desktop_default_policy_and_input_interest() {
    let policy = desktop_policy();
    assert_eq!(policy.keyboard.layout, "de");
    assert!(policy.keyboard.variant.is_empty());
    // Device defaults would hand each pointer libinput's adaptive profile,
    // so declaring nothing here enables acceleration by default.
    assert_eq!(
        policy.pointer,
        PointerPolicy::Configured {
            profile: PointerAccelerationProfile::Flat,
            speed: 0.0,
        }
    );
    validate_policy(&policy).expect("the pointer policy must stay declarable");

    let interest = generation_manifest(policy).input_interest;
    assert!(interest.pointer_buttons);
    assert!(interest.pointer_motion);
    assert!(
        interest.pointer_axis,
        "the widget picker walks its hierarchy with the wheel"
    );
    assert!(interest.wall_clock, "the clock half delivers civil time");
    assert!(
        interest.frame_statistics,
        "the frame half composes both readings after the clock deferred its scene"
    );
}

fn with_lock(mut state: DesktopState) -> DesktopState {
    update_generation_state(&mut state, |generation| {
        generation.lock = Some(Lock::default());
    });
    state
}

fn with_hidden_bar(mut state: DesktopState, display_index: usize) -> DesktopState {
    let hidden = state.displays[display_index].name.clone();
    update_persistent_state(&mut state, |persistent| {
        persistent.hidden_bars.insert(hidden);
    });
    state
}

fn remote_input_for(
    window: u64,
    paused: bool,
    pointer: Option<Point>,
    regions: Vec<Rect>,
    label: &str,
    tint: u8,
) -> seeddesk_core::window_access::RemoteWindowInput {
    seeddesk_core::window_access::RemoteWindowInput {
        window,
        paused,
        pointer,
        regions,
        label: label.to_owned(),
        tint,
    }
}

#[track_caller]
fn window_mut(state: &mut DesktopState, id: u64) -> &mut DesktopWindow {
    state
        .windows
        .iter_mut()
        .find(|window| window.id == id)
        .unwrap_or_else(|| panic!("window {id} must exist"))
}

fn top_window_id(state: &DesktopState) -> Option<u64> {
    state.windows.last().map(|window| window.id)
}

const fn window_drag(window: u64, button: u32, offset_x: f64, offset_y: f64) -> WindowDrag {
    WindowDrag {
        drag_id: None,
        window,
        button,
        offset_x,
        offset_y,
    }
}

fn window_size_limits(min: Option<(i32, i32)>, max: Option<(i32, i32)>) -> WindowSizeLimits {
    WindowSizeLimits {
        min: min.map(|(width, height)| WindowSize { width, height }),
        max: max.map(|(width, height)| WindowSize { width, height }),
    }
}

pub(super) struct PipeExchange {
    pub(super) held: Option<super::HeldDesktop>,
    /// The desktop as the broker holds it: JSON private fields and all.
    pub(super) broker_view: ProtocolDesktopState,
    pub(super) broker_composed: ComposedOutputs,
    pub(super) restored_wake: Option<u64>,
}

#[track_caller]
fn complete_wire_request(
    held: &mut Option<super::HeldDesktop>,
    request: WireRequest,
) -> super::CompletedRequest {
    let super::Completed::Request(completed) = super::complete_request(held, request).unwrap()
    else {
        panic!("expected a completed desktop request");
    };
    *completed
}

#[track_caller]
fn expect_wire_updated(response: WireResponse) -> DesktopChanges {
    let WireResponse::Updated { changes, .. } = response else {
        panic!("expected WireResponse::Updated, got {response:?}");
    };
    changes
}

#[track_caller]
fn expect_wire_rejected(response: WireResponse) -> String {
    let WireResponse::Rejected { reason } = response else {
        panic!("expected WireResponse::Rejected, got {response:?}");
    };
    reason
}

impl PipeExchange {
    pub(super) fn restored(state: DesktopState) -> Self {
        let mut held = None;
        let restore = WireRequest::Restore {
            state: state.for_generation().into_protocol(),
            repository_catalog: None,
        };
        let super::CompletedRequest { request, answering } =
            complete_wire_request(&mut held, restore);
        let response = super::handle_request(request, &DesktopPolicy::default());
        let WireResponse::Restored { state, .. } =
            super::wire_response(&mut held, response, answering, Vec::new()).unwrap()
        else {
            panic!("the desktop refused its restore")
        };
        assert!(
            state.generation_state.is_null(),
            "the generation's private state stays in the generation"
        );
        Self {
            held,
            broker_view: state.for_generation(),
            broker_composed: ComposedOutputs::of(&state),
            restored_wake: state.wake_after_micros,
        }
    }

    fn event(&mut self, current: &ProtocolDesktopState, event: DesktopEvent) -> (usize, usize) {
        let pointer = event_pointer(&event);
        let input = is_input_event(&event);
        let mut baseline = self.broker_view.clone();
        write_event_facts(&mut baseline, pointer, input);
        let mut current = current.clone();
        write_event_facts(&mut current, pointer, input);
        let current = &current;
        let request = WireRequest::event(
            event,
            Default::default(),
            DesktopChanges::request(&baseline, current),
        );
        let request_bytes = serde_json::to_vec(&request).unwrap().len();
        let decoded: WireRequest =
            serde_json::from_slice(&serde_json::to_vec(&request).unwrap()).unwrap();
        let super::CompletedRequest { request, answering } =
            complete_wire_request(&mut self.held, decoded);
        let response = super::handle_request(request, &DesktopPolicy::default());
        let response = super::wire_response(&mut self.held, response, answering, Vec::new())
            .expect("the desktop answers the event it was handed");
        let response_bytes = serde_json::to_vec(&response).unwrap().len();
        let changes = expect_wire_updated(response);
        let mut answer = current.clone();
        changes
            .write_answer_into(&mut answer, &self.broker_composed)
            .expect("the broker rebuilds every answer from the desktop it holds");
        self.broker_composed = ComposedOutputs::of(&answer);
        self.broker_view = answer.for_generation();
        (request_bytes, response_bytes)
    }

    /// A reader/ring key on the real delta path, with the broker retaining
    /// the painted compositions that never travel back in an input request.
    fn reader_key(
        &mut self,
        shown: &mut ProtocolDesktopState,
        key: KeyPress,
    ) -> (DesktopAction, bool) {
        let mut baseline = self.broker_view.clone();
        write_event_facts(&mut baseline, None, true);
        let mut current = shown.for_generation();
        write_event_facts(&mut current, None, true);
        let request = WireRequest::Key {
            source: seeddesk_core::desktop_protocol::KeyInputSource::Physical,
            key,
            press_sequence: None,
            previous: Default::default(),
            changes: DesktopChanges::request(&baseline, &current),
        };
        let decoded = serde_json::from_slice(&serde_json::to_vec(&request).unwrap()).unwrap();
        let super::CompletedRequest { request, answering } =
            complete_wire_request(&mut self.held, decoded);
        let BrokerRequest::Key { state, .. } = &request else {
            panic!("the wire key remains a key");
        };
        assert!(state.scene.is_empty() && state.scene_rasters.is_empty());
        assert!(state.background.is_empty() && state.background_rasters.is_empty());
        assert_eq!(state.scene_id, shown.scene_id);
        assert_eq!(state.background_id, shown.background_id);
        let response = super::answer_with_reader(request, &desktop_policy());
        let wire = super::wire_response(&mut self.held, response, answering, Vec::new()).unwrap();
        let wire = serde_json::from_slice(&serde_json::to_vec(&wire).unwrap()).unwrap();
        let WireResponse::Key {
            changes,
            action,
            consumed,
            ..
        } = wire
        else {
            panic!("the desktop answers its wire key");
        };
        changes
            .write_answer_into(&mut current, &self.broker_composed)
            .unwrap();
        current.resolve_composition_splices_from(shown).unwrap();
        current.resolve_held_raster_images_from(shown).unwrap();
        validate_migration(shown, &current).unwrap();
        current.adopt_unchanged_scene_from(shown);
        for (identity, solids, rasters) in [
            (current.scene_id, &current.scene, &current.scene_rasters),
            (
                current.background_id,
                &current.background,
                &current.background_rasters,
            ),
            (
                current.capture_scene_id,
                &current.capture_scene,
                &current.capture_scene_rasters,
            ),
        ] {
            assert_eq!(identity, composition_identity(solids, rasters));
        }
        self.broker_composed = ComposedOutputs::of(&current);
        self.broker_view = current.for_generation();
        *shown = current;
        (action, consumed)
    }
}

#[test]
fn the_named_ring_cancels_shutdown_through_id_only_wire_keys() {
    let _clock = StableTargetClock::new();
    let mut initial = click_focus_state();
    initial.windows.truncate(1);
    let (state, _) = confirm_shutdown_with_pointer(session_end_confirmation(
        initial,
        "Log out",
        SessionDirective::EndSession,
    ));
    let state = with_every_operation_sent(state);
    let running = running_shutdown(&state);
    assert_eq!(running.stage, ShutdownProgressStage::Grace);
    let transaction = running.transaction;
    let mut shown = state.clone().into_protocol();
    shown.generation_state = serde_json::Value::Null;
    let mut exchange = PipeExchange {
        held: Some(super::HeldDesktop::of(state.clone())),
        broker_view: shown.for_generation(),
        broker_composed: ComposedOutputs::of(&state),
        restored_wake: None,
    };
    for (code, modifiers) in [
        (FOCUS_BAR_EVDEV_CODE, super_b()),
        (RETURN_EVDEV_CODE, MOD_NONE),
    ] {
        let (action, consumed) = exchange.reader_key(&mut shown, key_press(code).mods(modifiers));
        assert!(consumed, "the named ring takes its own deliberate keys");
        assert_eq!(
            action,
            if code == FOCUS_BAR_EVDEV_CODE {
                DesktopAction::None
            } else {
                DesktopAction::SetEndSessionPhase {
                    transaction,
                    phase: EndSessionPhase::Cancel,
                }
            }
        );
        assert!(
            shown.generation_state.is_null(),
            "private state stays off the wire"
        );
    }
}

/// Full desktop crosses once at restore, then pointer motion over bare desktop sends only its event
/// and input counter with an empty reply.
/// Avoids transferring the whole desktop (~330 KB with full notification history) both ways on
/// every motion, which would throttle a 144 Hz display to a third of its rate.
#[test]
fn a_pointer_motion_crosses_the_pipe_in_a_few_dozen_bytes_each_way() {
    let desktop = desk_state();
    let mut exchange = PipeExchange::restored(desktop);
    let mut sizes = Vec::new();
    for (step, x) in [600.0, 1283.5703125, 1285.25].into_iter().enumerate() {
        let mut current = exchange.broker_view.clone();
        current.pointer = Point { x, y: 943.8125 };
        current.activity = DesktopActivity {
            serial: 1_234_567 + step as u64,
            idle_micros: 3_127,
        };
        sizes.push(exchange.event(
            &current,
            DesktopEvent::PointerMotion {
                position: current.pointer,
            },
        ));
    }
    let (request, response) = *sizes.last().unwrap();
    assert!(
        request <= 100,
        "a pointer motion took {request} bytes to the generation: {sizes:?}"
    );
    assert!(
        response <= 32,
        "a pointer motion that changed nothing took {response} bytes back: {sizes:?}"
    );
}

/// A broker changing a desktop this process has never been handed has lost
/// track of which desktop the two of them mean, and there is no honest answer
/// to give: the protocol loop ends and a restore starts both over.
#[test]
fn a_change_to_a_desktop_this_generation_never_held_is_refused() {
    let mut held = None;
    let request = WireRequest::Event {
        event: pointer_motion(41.0, 41.0),
        previous: Default::default(),
        changes: DesktopChanges::default(),
    };
    let Err(error) = super::complete_request(&mut held, request) else {
        panic!("a change to a desktop nobody handed over cannot be answered")
    };
    assert!(
        format!("{error:#}").contains("never handed"),
        "unexpected error: {error:#}"
    );
}

#[test]
fn the_private_state_travels_only_when_exported() {
    let mut exchange = PipeExchange::restored(desk_state());
    let current = exchange.broker_view.clone();
    exchange.event(&current, DesktopEvent::StateChanged);
    let generation_state = exported_media_private_state(&mut exchange);
    assert!(
        generation_state.is_object(),
        "the export carries the generation's own state: {generation_state}"
    );
    assert!(exchange.broker_view.generation_state.is_null());
}

pub(super) fn pipe_round(
    exchange: &mut PipeExchange,
    changes: DesktopChanges,
    answer: impl FnOnce(&mut DesktopState),
) -> WireResponse {
    let mut current = exchange.broker_view.clone();
    changes.clone().write_request_into(&mut current).unwrap();
    let super::CompletedRequest { request, answering } = complete_wire_request(
        &mut exchange.held,
        WireRequest::event(DesktopEvent::StateChanged, Default::default(), changes),
    );
    let response = match super::handle_request(request, &DesktopPolicy::default()) {
        DesktopResponse::Updated {
            mut state,
            action,
            samples,
        } => {
            answer(&mut state);
            DesktopResponse::Updated {
                state,
                action,
                samples,
            }
        }
        other => other,
    };
    let response = super::wire_response(&mut exchange.held, response, answering, Vec::new())
        .expect("the desktop answers what it was handed");
    if let WireResponse::Updated { changes, .. } = &response {
        changes
            .clone()
            .write_answer_into(&mut current, &exchange.broker_composed)
            .unwrap();
        exchange.broker_composed = ComposedOutputs::of(&current);
        exchange.broker_view = current.for_generation();
    }
    response
}

#[test]
fn ordinary_pipe_rounds_neither_encode_nor_decode_the_private_states() {
    let mut exchange = PipeExchange::restored(desk_state());
    // The first request a session answers settles what has never been
    // settled; the claim is about the steady desktop that follows it.
    let current = exchange.broker_view.clone();
    exchange.event(&current, DesktopEvent::StateChanged);
    let _ = take_private_transfers::<GenerationState>();
    let _ = take_private_transfers::<PersistentState>();
    for (step, x) in [600.0, 640.5, 702.25].into_iter().enumerate() {
        let mut current = exchange.broker_view.clone();
        current.pointer = Point { x, y: 300.0 };
        current.activity = DesktopActivity {
            serial: 1_000 + step as u64,
            idle_micros: 0,
        };
        exchange.event(
            &current,
            DesktopEvent::PointerMotion {
                position: current.pointer,
            },
        );
    }
    let current = exchange.broker_view.clone();
    exchange.event(&current, DesktopEvent::StateChanged);
    pipe_round(&mut exchange, DesktopChanges::default(), |state| {
        update_generation_state(state, |generation| {
            generation.super_tap = !generation.super_tap
        });
    });
    assert_eq!(
        take_private_transfers::<GenerationState>(),
        PrivateTransfers::default(),
        "ordinary rounds, a changed generation state included, never encode or decode it"
    );
    assert_eq!(
        take_private_transfers::<PersistentState>(),
        PrivateTransfers::default(),
        "rounds that leave the durable settings alone never encode or decode them"
    );
}

#[test]
fn a_hot_reload_carries_the_private_state_byte_for_byte() {
    let _drafts = no_abandoned_draft();
    let mut initial = migrate_state(desk_state());
    update_generation_state(&mut initial, |generation| {
        generation.cursor_growth = 7;
        generation.next_media_warning = 41;
    });
    initial
        .generation_state
        .edit_json(|wire| wire["future_session_feature"] = serde_json::json!({"phase": "open"}));
    let mut predecessor = PipeExchange::restored(initial);
    let exported = exported_media_private_state(&mut predecessor);
    assert_eq!(exported["future_session_feature"]["phase"], "open");
    let mut successor = predecessor.broker_view.clone();
    successor.generation_state = exported.clone();
    let _ = take_private_transfers::<GenerationState>();
    let mut replacement = PipeExchange::restored(successor.into());
    let reexported = exported_media_private_state(&mut replacement);
    assert_eq!(
        serde_json::to_vec(&reexported).unwrap(),
        serde_json::to_vec(&exported).unwrap(),
        "the successor exports exactly what it was restored from"
    );
    let transfers = take_private_transfers::<GenerationState>();
    assert!(
        transfers.decodes >= 1 && transfers.encodes >= 1,
        "the restore and the export are where the state crosses: {transfers:?}"
    );
}

#[test]
fn undecodable_private_payloads_are_refused_where_they_enter() {
    let restore = |state: ProtocolDesktopState| {
        let mut held = None;
        let super::CompletedRequest { request, answering } = complete_wire_request(
            &mut held,
            WireRequest::Restore {
                state,
                repository_catalog: None,
            },
        );
        let response = super::handle_request(request, &DesktopPolicy::default());
        let response = super::wire_response(&mut held, response, answering, Vec::new()).unwrap();
        (response, held.is_some())
    };
    let valid = migrate_state(desk_state()).into_protocol();

    let mut generation = valid.clone();
    generation.generation_state["cursor_growth"] = serde_json::json!("lots");
    let (response, held) = restore(generation);
    let reason = expect_wire_rejected(response);
    assert!(
        reason.contains("desktop private state is not in the current format")
            && reason.contains("decode generation state"),
        "{reason}"
    );
    assert!(!held, "a refused restore holds no desktop");

    let mut persistent = valid.clone();
    persistent.persistent_state = serde_json::json!({"hidden_bars": 5});
    let reason = expect_wire_rejected(restore(persistent).0);
    assert!(reason.contains("decode persistent state"), "{reason}");

    let mut oversized = valid.clone();
    oversized.persistent_state = serde_json::json!({
        "future": "f".repeat(seeddesk_core::desktop_protocol::MAX_PERSISTENT_STATE_BYTES)
    });
    let reason = expect_wire_rejected(restore(oversized).0);
    assert!(reason.contains("exceeds its protocol bound"), "{reason}");

    let mut exchange = PipeExchange::restored(desk_state());
    let response = pipe_round(
        &mut exchange,
        DesktopChanges {
            persistent_state: Some(serde_json::json!({"hidden_bars": 5})),
            ..DesktopChanges::default()
        },
        |_| {},
    );
    let reason = expect_wire_rejected(response);
    assert!(reason.contains("decode persistent state"), "{reason}");
}

#[test]
fn durable_settings_cross_the_pipe_only_when_they_change() {
    let mut exchange = PipeExchange::restored(desk_state());
    let current = exchange.broker_view.clone();
    exchange.event(&current, DesktopEvent::StateChanged);
    let mut stored = PersistentState::default();
    stored.hidden_bars.insert("card0-DP-9".to_owned());
    let stored = serde_json::to_value(&stored).unwrap();
    let _ = take_private_transfers::<PersistentState>();

    let mut read = None;
    let changes = expect_wire_updated(pipe_round(
        &mut exchange,
        DesktopChanges {
            persistent_state: Some(stored.clone()),
            ..DesktopChanges::default()
        },
        |state| read = Some(persistent_state(state).hidden_bars.clone()),
    ));
    assert!(read.unwrap().contains("card0-DP-9"));
    assert_eq!(
        changes.persistent_state, None,
        "unchanged settings do not travel back"
    );
    assert_eq!(
        take_private_transfers::<PersistentState>(),
        PrivateTransfers {
            encodes: 0,
            decodes: 1
        }
    );

    let changes = expect_wire_updated(pipe_round(
        &mut exchange,
        DesktopChanges::default(),
        |state| {
            let same = owned_persistent_state(state);
            write_persistent_state(state, same);
            update_persistent_state(state, |persistent| {
                persistent.hidden_bars.insert("card0-DP-9".to_owned());
            });
        },
    ));
    assert_eq!(changes.persistent_state, None);
    assert_eq!(
        take_private_transfers::<PersistentState>(),
        PrivateTransfers::default()
    );

    let changes = expect_wire_updated(pipe_round(
        &mut exchange,
        DesktopChanges::default(),
        |state| {
            update_persistent_state(state, |persistent| {
                persistent.hidden_bars.insert("card0-DP-10".to_owned());
            });
        },
    ));
    let mut expected = PersistentState::default();
    expected.hidden_bars.insert("card0-DP-9".to_owned());
    expected.hidden_bars.insert("card0-DP-10".to_owned());
    assert_eq!(
        changes.persistent_state,
        Some(serde_json::to_value(&expected).unwrap()),
        "changed settings travel whole, exactly as they encode"
    );
    assert_eq!(
        take_private_transfers::<PersistentState>(),
        PrivateTransfers {
            encodes: 1,
            decodes: 0
        }
    );
    assert_eq!(
        exchange.broker_view.persistent_state,
        serde_json::to_value(&expected).unwrap()
    );
}

#[track_caller]
fn exported_media_private_state(exchange: &mut PipeExchange) -> serde_json::Value {
    match super::complete_request(&mut exchange.held, WireRequest::Export).unwrap() {
        super::Completed::Exported(private) => private,
        _ => panic!("a completed media command permits export"),
    }
}

#[test]
fn media_export_restores_the_completed_selection_with_the_other_private_state() {
    media::stand_in();
    let mut initial = migrate_state(desk_state());
    update_generation_state(&mut initial, |generation| {
        generation.next_media_warning = 41
    });
    let mut exchange = PipeExchange::restored(initial);
    let film = recalled_media_player("film", ":1.10");
    let music = recalled_media_player("music", ":1.20");
    assert!(media::ask_for(media::Transport::Pause));
    media::complete_for_test(
        media::begin_for_test().unwrap(),
        &[
            (film.clone(), media::Status::Playing),
            (music.clone(), media::Status::Paused),
        ],
        |_| Ok(()),
    );
    let selected = media::snapshot().unwrap();
    let mut successor = exchange.broker_view.clone();
    successor.generation_state = exported_media_private_state(&mut exchange);
    assert_eq!(successor.generation_state["next_media_warning"], 41);
    media::stand_in();
    let mut replacement = PipeExchange::restored(successor.into());
    assert_eq!(media::snapshot().unwrap(), selected);
    assert_eq!(
        exported_media_private_state(&mut replacement)["next_media_warning"],
        41
    );
    assert!(media::ask_for(media::Transport::Play));
    let mut resumed = Vec::new();
    media::complete_for_test(
        media::begin_for_test().unwrap(),
        &[
            (film.clone(), media::Status::Paused),
            (music, media::Status::Paused),
        ],
        |order| {
            resumed.push(order.clone());
            Ok(())
        },
    );
    assert_eq!(
        resumed,
        vec![media::Order {
            player: film,
            method: "Play"
        }]
    );
}

#[test]
fn a_busy_media_export_keeps_all_private_state_and_native_keys_live() {
    for executing in [false, true] {
        media::stand_in();
        let mut initial = migrate_state(desk_state());
        update_generation_state(&mut initial, |generation| {
            generation.next_media_warning = 83
        });
        let mut exchange = PipeExchange::restored(initial);
        let before = exported_media_private_state(&mut exchange);
        let film = recalled_media_player("film", ":1.10");
        assert!(media::ask_for(media::Transport::Pause));
        let pending = executing.then(|| media::begin_for_test().unwrap());
        assert!(matches!(
            super::complete_request(&mut exchange.held, WireRequest::Export).unwrap(),
            super::Completed::ExportRefused(_)
        ));
        let mut receipts = Vec::new();
        media::complete_for_test(
            pending.unwrap_or_else(|| media::begin_for_test().unwrap()),
            &[(film.clone(), media::Status::Playing)],
            |order| {
                receipts.push(order.clone());
                Ok(())
            },
        );
        let mut expected = before.clone();
        expected["media_recall"] = serde_json::to_value(media::snapshot().unwrap()).unwrap();
        assert_eq!(exported_media_private_state(&mut exchange), expected);
        assert!(media::ask_for(media::Transport::Play));
        media::complete_for_test(
            media::begin_for_test().unwrap(),
            &[(film.clone(), media::Status::Paused)],
            |order| {
                receipts.push(order.clone());
                Ok(())
            },
        );
        assert_eq!(
            receipts,
            vec![
                media::Order {
                    player: film.clone(),
                    method: "Pause"
                },
                media::Order {
                    player: film,
                    method: "Play"
                },
            ]
        );
        assert_eq!(exported_media_private_state(&mut exchange), before);
    }
}

/// Shell components query private state dozens of times per event (bar, outputs, pointer, panels).
/// Sharing via Rc avoids cloning notification, portal, and window-order state on every read, which
/// would otherwise dominate keystroke cost.
#[test]
fn every_reading_of_the_private_states_shares_one_value() {
    let mut state = migrate_state(click_focus_state());
    let state = &mut state;
    let first = generation_state(state);
    let second = generation_state(state);
    assert!(
        Rc::ptr_eq(&first, &second),
        "two readings must be the same value, not two copies"
    );
    let persistent_first = persistent_state(state);
    let persistent_second = persistent_state(state);
    assert!(
        Rc::ptr_eq(&persistent_first, &persistent_second),
        "the durable settings are shared for the same reason"
    );
    // A copy of the desktop, as a nested request or a probe takes one,
    // shares the states too.
    let copy = state.clone();
    assert!(Rc::ptr_eq(&generation_state(&copy), &first));
    assert!(Rc::ptr_eq(&persistent_state(&copy), &persistent_first));
    update_generation_state(state, |generation| generation.cursor_growth = 3);
    assert_eq!(generation_state(state).cursor_growth, 3);
    assert!(!Rc::ptr_eq(&generation_state(state), &first));
    assert!(Rc::ptr_eq(&generation_state(&copy), &first));
    assert_ne!(generation_state(&copy).cursor_growth, 3);
}

/// Every request runs every settler and almost none mutate state, so leaving unchanged generation
/// state intact avoids cloning the whole shell state per request.
#[test]
fn a_request_that_changes_nothing_does_not_restate_the_generation_state() {
    let motion = |state, x: f64| send_event(state, pointer_motion(x, 41.0)).0;
    // The first request a session answers settles what has never been
    // settled — the power policy adopts the machine it found — so the claim
    // here is about the steady desktop that follows it.
    let state = motion(migrate_state(click_focus_state()), 41.0);
    let held = generation_state(&state);
    let _ = take_private_transfers::<GenerationState>();
    let _ = take_private_transfers::<PersistentState>();
    let state = motion(state, 42.0);
    assert!(
        Rc::ptr_eq(&generation_state(&state), &held),
        "an event that changed nothing about the shell must leave the stored state exactly as it was"
    );

    let (state, _, _) = send_key(state, key_press(LEFT_SUPER_EVDEV_CODE));
    assert!(generation_state(&state).super_tap);
    assert!(!Rc::ptr_eq(&generation_state(&state), &held));
    assert_eq!(
        take_private_transfers::<GenerationState>(),
        PrivateTransfers::default(),
        "neither request encoded or decoded the generation state"
    );
    assert_eq!(
        take_private_transfers::<PersistentState>(),
        PrivateTransfers::default(),
        "neither request encoded or decoded the durable settings"
    );
}

/// One label's width is measured once per face and size, not once per
/// character per frame.
#[test]
fn a_labels_width_is_measured_once_for_the_face_it_is_written_in() {
    use seeddesk_ui::appearance::{self, InterfaceFont, Snapshot};
    let _restore = AppearanceGuard::default_with_fonts();
    let label = "Notification Centre";

    let first_line = shell_line(body_font(), label);
    let measured_width = text_width(body_font(), label);
    assert!(measured_width > 0);
    assert!(
        GLYPHS.with(|cache| cache.borrow().is_empty()),
        "measurement indexes and shapes fonts without rasterizing glyphs"
    );
    // The line itself is cached and shared by measuring and painting.
    GLYPHS.with(|cache| cache.borrow_mut().clear());
    assert_eq!(text_width(body_font(), label), measured_width);
    assert!(Arc::ptr_eq(&first_line, &shell_line(body_font(), label)));
    assert!(
        GLYPHS.with(|cache| cache.borrow().is_empty()),
        "a label already measured at this face and size is not measured again"
    );

    let mut serif = Snapshot::default();
    serif.preferences.interface_font = InterfaceFont::Serif;
    appearance::adopt(serif);
    let serif_width = text_width(body_font(), label);
    assert_ne!(
        serif_width, measured_width,
        "DejaVu Serif does not write this label to the width DejaVu Sans does"
    );
    appearance::adopt(Snapshot::default());
    assert_eq!(text_width(body_font(), label), measured_width);
}

#[test]
fn a_theme_s_faces_set_the_shell_s_text_by_role() {
    use seeddesk_ui::appearance::theme::{Face, Faces, Published, Theme, ThemeName};
    use seeddesk_ui::appearance::{self, Accent, InterfaceFont, Snapshot};
    let _restore = AppearanceGuard::default_with_fonts();
    verify_shell_font().expect("the required test font is available");
    let roles = || {
        [
            body_font(),
            detail_font(),
            heading_font(),
            bar_clock_font(),
            lock_clock_font(),
            lock_forecast_reading_font(),
        ]
    };
    assert!(roles().iter().all(|font| font.face == Face::Original));
    let label = "Notifications 12:34";
    let original_width = text_width(body_font(), label);
    let clock = lock_clock_font();
    let original_numeral = shell_glyph(clock.face, clock.size, '7');

    let mut theme = Theme::original();
    theme.name = "faces".to_owned();
    theme.label = "Faces".to_owned();
    theme.typography.faces = Faces {
        interface: Face::SpaceGrotesk,
        heading: Face::Cabin,
        display: Face::Orbitron,
        monospace: Face::JetbrainsMono,
    };
    let mut snapshot = Snapshot::default();
    snapshot.preferences.theme = ThemeName::new("faces").expect("a name");
    snapshot.theme = Some(std::sync::Arc::new(Published {
        accent: Accent::ORIGINAL,
        theme,
    }));
    appearance::adopt(snapshot.clone());
    let [body, detail, heading, bar_clock, lock_clock, reading] = roles();
    assert_eq!(
        (body.face, detail.face),
        (Face::SpaceGrotesk, Face::SpaceGrotesk)
    );
    assert_eq!(heading.face, Face::Cabin);
    for numerals in [bar_clock, lock_clock, reading] {
        assert_eq!(numerals.face, Face::Orbitron);
    }
    assert_ne!(
        text_width(body, label),
        original_width,
        "Space Grotesk writes the label to a width of its own"
    );
    assert_ne!(
        shell_glyph(lock_clock.face, lock_clock.size, '7').coverage,
        original_numeral.coverage,
        "Orbitron draws the lock screen's numerals"
    );
    let shell_own = SHELL_FONT.as_ref().expect("the shell's own face");
    for face in Face::DRAWN.into_iter().filter(|face| !face.is_monospace()) {
        assert!(
            !std::ptr::eq(shell_font_for(face), shell_own),
            "{face:?} is parsed rather than replaced by the shell's own face"
        );
    }
    // Orbitron writes Latin only: a Cyrillic letter in a clock's date is
    // drawn from the shell's own face rather than as a box.
    assert_eq!(shell_font_for(Face::Orbitron).lookup_glyph_index('Ж'), 0);
    assert_eq!(
        shell_glyph(Face::Orbitron, 40.0, 'Ж').coverage,
        shell_glyph(Face::Original, 40.0, 'Ж').coverage
    );

    snapshot.preferences.interface_font = InterfaceFont::Serif;
    appearance::adopt(snapshot);
    for font in [body_font(), heading_font(), lock_clock_font()] {
        assert_eq!(font.face, Face::DejavuSerif, "the person's choice wins");
    }
}
thread_local! {
    static TEST_INPUT_MICROS: Cell<u64> = const { Cell::new(1_000_000) };
    static TEST_INPUT_SEQUENCE: Cell<u64> = const { Cell::new(0) };
    static TEST_LAST_POINTER_PRESS: Cell<Option<seeddesk_core::desktop_protocol::PointerPress>> = const { Cell::new(None) };
}

fn test_input_time() -> InputTime {
    TEST_INPUT_MICROS.with(|time| {
        let micros = time.get();
        time.set(micros + 1_000);
        InputTime { epoch: 1, micros }
    })
}

fn test_pointer_sequence(state: DesktopPointerButtonState) -> u64 {
    TEST_INPUT_SEQUENCE.with(|sequence| {
        if state == DesktopPointerButtonState::Pressed {
            sequence.set(sequence.get() + 1);
        }
        sequence.get()
    })
}

/// A discarded answer restores the private state its request began with, even
/// when the answer replaced the whole desktop with one a nested request
/// returned, as a dwell click or an accessibility press does.
#[test]
fn a_discarded_answer_restores_the_private_state_through_nested_requests() {
    let _drafts = no_abandoned_draft();
    let mut exchange = PipeExchange::restored(desk_state());
    let accepted = exported_media_private_state(&mut exchange);
    let super::CompletedRequest { request, answering } = complete_wire_request(
        &mut exchange.held,
        WireRequest::event(
            DesktopEvent::StateChanged,
            Default::default(),
            DesktopChanges::default(),
        ),
    );
    let BrokerRequest::Event { mut state, .. } = request else {
        panic!("event")
    };
    update_generation_state(&mut state, |generation| generation.cursor_growth = 40);
    let (next, _) = send_event(state.clone(), DesktopEvent::StateChanged);
    state = next;
    update_generation_state(&mut state, |generation| generation.cursor_growth = 41);
    assert_eq!(generation_state(&state).cursor_growth, 41);
    let response = DesktopResponse::Updated {
        state,
        action: DesktopAction::None,
        samples: Vec::new(),
    };
    super::wire_response(&mut exchange.held, response, answering, Vec::new()).unwrap();
    let proposed = exported_media_private_state(&mut exchange);
    assert_eq!(
        proposed["cursor_growth"], 41,
        "an adopted answer keeps its state"
    );

    let super::CompletedRequest { request, answering } = complete_wire_request(
        &mut exchange.held,
        WireRequest::event(
            DesktopEvent::StateChanged,
            Default::default(),
            DesktopChanges::default(),
        ),
    );
    let BrokerRequest::Event { mut state, .. } = request else {
        panic!("event")
    };
    let adopted = generation_state(&state);
    assert_eq!(adopted.cursor_growth, 41);
    let (next, _) = send_event(state.clone(), DesktopEvent::StateChanged);
    state = next;
    update_generation_state(&mut state, |generation| generation.cursor_growth = 42);
    let response = DesktopResponse::Updated {
        state,
        action: DesktopAction::None,
        samples: Vec::new(),
    };
    super::wire_response(&mut exchange.held, response, answering, Vec::new()).unwrap();
    assert!(matches!(
        super::complete_request(&mut exchange.held, WireRequest::DiscardAnswer).unwrap(),
        super::Completed::Discarded
    ));
    let restored = exported_media_private_state(&mut exchange);
    assert_eq!(
        restored, proposed,
        "the refused answer's state, nested replacement included, is gone"
    );
    assert_ne!(restored, accepted);
}

#[test]
fn keyboard_ring_probes_neither_decode_nor_encode_the_private_states() {
    let mut state = migrate_state(click_focus_state());
    refresh_scene(&mut state);
    let warmed = generation_state(&state);
    let _ = take_private_transfers::<GenerationState>();
    let _ = take_private_transfers::<PersistentState>();
    let stops = ring_stops(&state);
    assert!(!stops.is_empty());
    assert_eq!(
        take_private_transfers::<GenerationState>(),
        PrivateTransfers::default()
    );
    assert_eq!(
        take_private_transfers::<PersistentState>(),
        PrivateTransfers::default()
    );
    assert!(Rc::ptr_eq(&warmed, &generation_state(&state)));
}

/// Answer unrelated read-only device discovery with this fixture's empty
/// tablet inventory. Configuration and service actions stay visible to callers.
fn apply_test_tablet_discovery(state: &mut DesktopState, action: DesktopAction) -> DesktopAction {
    use seeddesk_core::desktop_protocol::{
        TabletDeviceInventory, TabletDevicesEvent, TabletInputAction,
    };
    match action {
        DesktopAction::TabletInput {
            input: TabletInputAction::Query { request },
        } => {
            assert_ne!(
                request, 0,
                "discovery needs the generation's request identity"
            );
            let preferences = state.persistent_state.encode();
            let event = TabletDevicesEvent {
                request: Some(request),
                inventory: TabletDeviceInventory {
                    serial: 1,
                    ..Default::default()
                },
                outcome: None,
                error: None,
            };
            event.validate().unwrap();
            let followup = receive_tablet_devices(state, event);
            assert_eq!(
                followup,
                DesktopAction::None,
                "an empty inventory configures no device"
            );
            assert_eq!(
                state.persistent_state, preferences,
                "discovery saves no preference"
            );
            DesktopAction::None
        }
        DesktopAction::Batch { actions } => desktop_actions(
            actions
                .into_iter()
                .map(|action| apply_test_tablet_discovery(state, action)),
        ),
        other => other,
    }
}

/// The client has already received a physical press before requesting its
/// interactive move. Deliver that press through the real generation path so
/// its source owns the later release; a move request alone invents no hold.
fn press_for_client_move(state: DesktopState, button: u32, window: u64) -> DesktopState {
    let position = state.pointer;
    drag_event(
        state,
        pointer_button_on(
            button,
            position,
            DesktopPointerButtonState::Pressed,
            Some(window),
        ),
    )
}

/// Reject both response shapes, and then export/continue without moving opaque
/// state into the broker. Public deltas remain based on the proposed view.
#[test]
fn discarded_key_and_event_proposals_restore_opaque_state_before_export_and_reconciliation() {
    let _drafts = no_abandoned_draft();
    for key in [true, false] {
        let mut exchange = PipeExchange::restored(desk_state());
        let accepted = exported_media_private_state(&mut exchange);
        let current = exchange.broker_view.clone();
        let wire = if key {
            WireRequest::Key {
                key: key_press(99),
                source: KeyInputSource::Physical,
                press_sequence: None,
                previous: Default::default(),
                changes: DesktopChanges::default(),
            }
        } else {
            WireRequest::event(
                DesktopEvent::StateChanged,
                Default::default(),
                DesktopChanges::default(),
            )
        };
        let super::CompletedRequest { request, answering } =
            complete_wire_request(&mut exchange.held, wire);
        let response = if key {
            super::handle_request(request, &DesktopPolicy::default())
        } else {
            let BrokerRequest::Event { mut state, .. } = request else {
                panic!("event")
            };
            update_generation_state(&mut state, |generation| {
                generation.super_tap = !generation.super_tap
            });
            DesktopResponse::Updated {
                state,
                action: DesktopAction::None,
                samples: Vec::new(),
            }
        };
        let response =
            super::wire_response(&mut exchange.held, response, answering, Vec::new()).unwrap();
        let changes = match response {
            WireResponse::Key { changes, .. } | WireResponse::Updated { changes, .. } => changes,
            _ => panic!("proposal"),
        };
        let mut proposed = current.clone();
        changes
            .write_answer_into(&mut proposed, &exchange.broker_composed)
            .unwrap();
        exchange.broker_view = proposed.for_generation();
        exchange.broker_composed = ComposedOutputs::of(&proposed);
        assert!(matches!(
            super::complete_request(&mut exchange.held, WireRequest::DiscardAnswer).unwrap(),
            super::Completed::Discarded
        ));
        let restored = exported_media_private_state(&mut exchange);
        assert_eq!(restored, accepted);
        assert!(
            super::complete_request(&mut exchange.held, WireRequest::DiscardAnswer).is_err(),
            "a rejection settles exactly one proposal"
        );
        exchange.event(&current, DesktopEvent::StateChanged);
    }
}

impl PipeExchange {
    fn key_raw(
        &mut self,
        current: &ProtocolDesktopState,
        key: KeyPress,
    ) -> (Vec<u8>, WireResponse) {
        let mut baseline = self.broker_view.clone();
        write_event_facts(&mut baseline, None, true);
        let mut current = current.clone();
        write_event_facts(&mut current, None, true);
        let request = WireRequest::Key {
            key,
            source: KeyInputSource::Physical,
            press_sequence: None,
            previous: Default::default(),
            changes: DesktopChanges::request(&baseline, &current),
        };
        let decoded: WireRequest =
            serde_json::from_slice(&serde_json::to_vec(&request).unwrap()).unwrap();
        let super::CompletedRequest { request, answering } =
            complete_wire_request(&mut self.held, decoded);
        let response = super::handle_request(request, &DesktopPolicy::default());
        let wire = super::wire_response(&mut self.held, response, answering, Vec::new()).unwrap();
        let encoded = serde_json::to_vec(&wire).unwrap();
        if let WireResponse::Key { ref changes, .. } = wire {
            let mut next = current;
            changes
                .clone()
                .write_answer_into(&mut next, &self.broker_composed)
                .unwrap();
            self.broker_composed = ComposedOutputs::of(&next);
            self.broker_view = next.for_generation();
        }
        (encoded, wire)
    }

    fn event_raw(
        &mut self,
        current: &ProtocolDesktopState,
        event: DesktopEvent,
    ) -> (Vec<u8>, WireResponse) {
        let pointer = event_pointer(&event);
        let input = is_input_event(&event);
        let mut baseline = self.broker_view.clone();
        write_event_facts(&mut baseline, pointer, input);
        let mut current = current.clone();
        write_event_facts(&mut current, pointer, input);
        let request = WireRequest::event(
            event,
            Default::default(),
            DesktopChanges::request(&baseline, &current),
        );
        let decoded: WireRequest =
            serde_json::from_slice(&serde_json::to_vec(&request).unwrap()).unwrap();
        let super::CompletedRequest { request, answering } =
            complete_wire_request(&mut self.held, decoded);
        let response = super::handle_request(request, &DesktopPolicy::default());
        let wire = super::wire_response(&mut self.held, response, answering, Vec::new()).unwrap();
        let encoded = serde_json::to_vec(&wire).unwrap();
        if let WireResponse::Updated { ref changes, .. } = wire {
            let mut next = current;
            changes
                .clone()
                .write_answer_into(&mut next, &self.broker_composed)
                .unwrap();
            self.broker_composed = ComposedOutputs::of(&next);
            self.broker_view = next.for_generation();
        }
        (encoded, wire)
    }
}

/// The pointer's playful effects reach the broker with the arrow and stay
/// declared through the answers that skip composing the scene again: a
/// pointer motion that changes nothing the shell draws is answered from the
/// last composition, and an answer that wrote back only the arrow withdrew
/// the swing and the Keimling until the next full composition, so the broker
/// started the swing over at almost every frame and it never showed.
/// A program's window showing a SeedDesk card keeps the user's pointer swing
/// and companion declared whether or not the card has a placed area; only an
/// exclusive plane (such as the lock screen) takes them away.
#[test]
fn a_card_somewhere_leaves_the_pointers_play_to_the_broker() {
    let _drafts = no_abandoned_draft();
    let _chosen = AppearanceGuard::capture();
    let mut snapshot = seeddesk_ui::appearance::Snapshot::default();
    snapshot.preferences.pointer_swing.enabled = true;
    snapshot.preferences.pointer_companion.enabled = true;
    seeddesk_ui::appearance::adopt(snapshot);
    let mut initial = desk_state();
    initial.activity = seeddesk_core::desktop_protocol::DesktopActivity {
        serial: 1,
        idle_micros: 0,
    };
    let mut exchange = PipeExchange::restored(initial);
    let card = Rect {
        x: 600,
        y: 300,
        width: 200,
        height: 100,
    };
    for (serial, areas) in [(2, vec![card]), (3, Vec::new())] {
        let mut current = exchange.broker_view.clone();
        current.activity.serial = serial;
        current.target_geometry.host_card_shown = true;
        current.target_geometry.private_areas = areas;
        let _ = exchange.event_raw(&current, pointer_motion(120.0 + serial as f64, 120.0));
        assert!(
            exchange.broker_composed.cursor_swing.is_some(),
            "swing stays declared over cards (serial {serial})"
        );
        assert!(
            exchange.broker_composed.cursor_companion.is_some(),
            "companion stays declared over cards (serial {serial})"
        );
    }
    let mut locked = exchange.broker_view.clone();
    locked.activity.serial = 4;
    locked.power.lock_required = true;
    let _ = exchange.event_raw(&locked, pointer_motion(124.0, 120.0));
    assert!(exchange.broker_composed.cursor_swing.is_none());
    assert!(exchange.broker_composed.cursor_companion.is_none());
}

#[test]
fn the_pointers_effects_survive_answers_that_skip_composing() {
    let _drafts = no_abandoned_draft();
    let _chosen = AppearanceGuard::capture();
    let mut snapshot = seeddesk_ui::appearance::Snapshot::default();
    snapshot.preferences.pointer_swing.enabled = true;
    snapshot.preferences.pointer_companion.enabled = true;
    seeddesk_ui::appearance::adopt(snapshot);
    let mut initial = desk_state();
    initial.activity = seeddesk_core::desktop_protocol::DesktopActivity {
        serial: 1,
        idle_micros: 0,
    };
    let mut exchange = PipeExchange::restored(initial);
    let mut current = exchange.broker_view.clone();
    current.activity.serial = 2;
    let _ = exchange.event_raw(&current, pointer_motion(120.0, 120.0));
    let mut current = exchange.broker_view.clone();
    current.activity.serial = 3;
    let _ = exchange.event_raw(&current, pointer_motion(125.0, 120.0));
    assert!(exchange.broker_composed.cursor_swing.is_some());
    assert!(exchange.broker_composed.cursor_companion.is_some());

    reset_scene_refresh_counters();
    for step in 0..5_u64 {
        let mut next = exchange.broker_view.clone();
        next.activity.serial = 10 + step;
        next.activity.idle_micros = 0;
        let (_, wire) =
            exchange.event_raw(&next, pointer_motion(140.0 + step as f64 * 12.0, 150.0));
        assert!(matches!(wire, WireResponse::Updated { .. }));
        assert!(
            exchange.broker_composed.cursor_swing.is_some(),
            "motion {step} withdrew the swing"
        );
        assert!(
            exchange.broker_composed.cursor_companion.is_some(),
            "motion {step} sent the Keimling away"
        );
    }
    assert!(
        scene_refresh_skips() > 0,
        "no answer skipped composing, so nothing was tested"
    );
}

#[test]
fn ordinary_requests_skip_redundant_validation_and_migration_while_real_changes_still_run() {
    let _drafts = no_abandoned_draft();
    let mut initial = desk_state();
    initial.windows = vec![
        window_at(1, "notepad"),
        window_at(2, "notepad"),
        window_at(3, "notepad"),
    ];
    initial.focused_window = Some(1);
    update_persistent_state(&mut initial, |persistent| {
        persistent.lock_after_seconds = LockAfterSeconds(60);
    });
    initial.activity = seeddesk_core::desktop_protocol::DesktopActivity {
        serial: 1,
        idle_micros: 0,
    };
    let mut exchange = PipeExchange::restored(initial);
    // Two settled motions complete one-time post-restore power initialization
    // and its single follow-up migration so steady-state skipping is measured.
    let mut current = exchange.broker_view.clone();
    current.activity.serial = 2;
    let _ = exchange.event_raw(&current, pointer_motion(120.0, 120.0));
    let mut current = exchange.broker_view.clone();
    current.activity.serial = 3;
    let _ = exchange.event_raw(&current, pointer_motion(125.0, 120.0));
    let expected_cursor = exchange.broker_composed.cursor.clone();
    let expected_wake = exchange.broker_composed.wake_after_micros;
    assert!(!expected_cursor.is_empty());
    assert_eq!(expected_wake, Some(60_000_000));

    drop(take_samples());
    reset_validation_counters();
    reset_migration_counters();
    reset_scene_refresh_counters();

    // Ordinary physical pointer motions (advancing activity.serial) and typing
    // keys must skip validation, migration, and scene.refresh.
    for step in 0..5_u64 {
        let mut next = exchange.broker_view.clone();
        next.activity.serial = 10 + step;
        next.activity.idle_micros = 0;
        let (_, wire) =
            exchange.event_raw(&next, pointer_motion(140.0 + step as f64 * 12.0, 150.0));
        assert!(matches!(wire, WireResponse::Updated { .. }));
        assert_eq!(exchange.broker_composed.cursor, expected_cursor);
        assert_eq!(exchange.broker_composed.wake_after_micros, expected_wake);
    }
    for step in 0..4_u64 {
        let mut next = exchange.broker_view.clone();
        next.activity.serial = 20 + step;
        next.activity.idle_micros = 0;
        let pressed = step % 2 == 0;
        let (_, wire) = exchange.key_raw(
            &next,
            KeyPress {
                press_serial: 0,
                other_modifiers: false,
                keysym: 0,
                modifiers: MOD_NONE,
                evdev_code: 30,
                state: if pressed {
                    ShortcutKeyState::Pressed
                } else {
                    ShortcutKeyState::Released
                },
                physical_modifiers: None,
                broker_owned: false,
                remote: false,
                text: pressed.then_some('a'),
            },
        );
        assert!(matches!(wire, WireResponse::Key { .. }));
        assert_eq!(exchange.broker_composed.cursor, expected_cursor);
        assert_eq!(exchange.broker_composed.wake_after_micros, expected_wake);
    }

    assert_eq!(validation_runs(), 0);
    assert_eq!(validation_skips(), 9);
    assert_eq!(
        migration_runs(),
        0,
        "unexpected migration run, last miss reason: {}",
        last_migration_miss_reason()
    );
    assert_eq!(migration_skips(), 9);
    assert_eq!(scene_refresh_runs(), 0);
    assert_eq!(scene_refresh_skips(), 9);

    let samples = take_samples();
    assert!(
        samples
            .iter()
            .all(|sample| sample.name != SAMPLE_STATE_MIGRATE),
        "skipped requests must not record state.migrate samples"
    );
    assert!(
        samples
            .iter()
            .all(|sample| sample.name != SAMPLE_SCENE_REFRESH),
        "skipped requests must not record scene.refresh samples"
    );

    let mut with_window = exchange.broker_view.clone();
    with_window.windows.push(window_at(4, "notepad"));
    let _ = exchange.event_raw(&with_window, DesktopEvent::StateChanged);
    assert_eq!(migration_runs(), 1);
    assert_eq!(scene_refresh_runs(), 1);

    let mut with_valid_persistent = exchange.broker_view.clone();
    let prefs = PersistentState {
        lock_after_seconds: LockAfterSeconds(300),
        ..Default::default()
    };
    with_valid_persistent.persistent_state = serde_json::to_value(&prefs).unwrap();
    let _ = exchange.event_raw(&with_valid_persistent, DesktopEvent::StateChanged);
    assert_eq!(validation_runs(), 1);
    assert_eq!(migration_runs(), 2);

    let mut with_bad_persistent = exchange.broker_view.clone();
    with_bad_persistent.persistent_state = serde_json::json!({
        "key_repeat": { "delay_millis": 0, "rate_per_second": 0 }
    });
    let (_, rejected) = exchange.event_raw(&with_bad_persistent, DesktopEvent::StateChanged);
    assert!(
        matches!(rejected, WireResponse::Rejected { .. }),
        "changed invalid persistent state must still be refused"
    );

    // A DiscardAnswer must invalidate the caches so the next request re-validates
    // and re-migrates the rolled-back state.
    let mut exchange2 = PipeExchange::restored(desk_state());
    let v0 = exchange2.broker_view.clone();
    let _ = exchange2.event_raw(&v0, pointer_motion(120.0, 120.0));
    let wire = WireRequest::event(
        pointer_motion(130.0, 120.0),
        Default::default(),
        DesktopChanges::default(),
    );
    let super::CompletedRequest { request, answering } =
        complete_wire_request(&mut exchange2.held, wire);
    let response = super::handle_request(request, &DesktopPolicy::default());
    let _ = super::wire_response(&mut exchange2.held, response, answering, Vec::new()).unwrap();
    assert!(matches!(
        super::complete_request(&mut exchange2.held, WireRequest::DiscardAnswer).unwrap(),
        super::Completed::Discarded
    ));
    reset_validation_counters();
    reset_migration_counters();
    let _ = exchange2.event_raw(&v0, pointer_motion(135.0, 120.0));
    assert_eq!(
        validation_runs(),
        1,
        "DiscardAnswer must force re-validation"
    );
    assert_eq!(migration_runs(), 1, "DiscardAnswer must force re-migration");

    let fresh = desk_state();
    let before_restore_val = validation_runs();
    let before_restore_mig = migration_runs();
    let _restored = PipeExchange::restored(fresh);
    assert_eq!(validation_runs(), before_restore_val + 1);
    assert_eq!(migration_runs(), before_restore_mig + 1);

    // Direct handle_request key loops (as desktop.key-request exercises) must
    // also skip validation, migration, and scene refresh in steady state.
    let policy = desktop_policy();
    let mut direct_state = desk_state();
    direct_state.windows = (1..=8_u64).map(|id| window_at(id, "notepad")).collect();
    direct_state = migrate_state(direct_state);
    let mut held = Some(direct_state);
    let mut pressed = false;
    for step in 0..6_u64 {
        if step == 2 {
            reset_validation_counters();
            reset_migration_counters();
            reset_scene_refresh_counters();
        }
        pressed = !pressed;
        let response = handle_request(
            BrokerRequest::Key {
                source: KeyInputSource::Physical,
                state: held.take().expect("previous direct key answer"),
                key: KeyPress {
                    press_serial: 0,
                    other_modifiers: false,
                    keysym: 0,
                    modifiers: MOD_NONE,
                    evdev_code: 30,
                    state: if pressed {
                        ShortcutKeyState::Pressed
                    } else {
                        ShortcutKeyState::Released
                    },
                    physical_modifiers: None,
                    broker_owned: false,
                    remote: false,
                    text: pressed.then_some('a'),
                },
            },
            &policy,
        );
        let (answered, _, _) = expect_key(response);
        held = Some(answered);
    }
    assert_eq!(validation_runs(), 0);
    assert_eq!(
        migration_runs(),
        0,
        "direct handle_request key loop ran migration (reason={})",
        last_migration_miss_reason(),
    );
    assert_eq!(
        scene_refresh_runs(),
        0,
        "direct handle_request key loop ran scene refresh (reason={})",
        last_scene_refresh_miss_reason(),
    );
}

#[test]
fn unchanged_scene_refresh_skips_with_byte_identical_wire_outputs_and_propagates_all_scene_inputs()
{
    let _drafts = no_abandoned_draft();
    let _appearance = AppearanceGuard::capture();
    let mut base = desk_state();
    base.outputs = vec![rect(0, 0, 1920, 1080), rect(1920, 0, 1920, 1080)];
    rehome_displays(&mut base);
    base.displays[1].scale_percent = 200;
    base.displays[1].mode = mode(3840, 2160, 144_000);
    base.displays[1].modes = vec![base.displays[1].mode];
    let mut w1 = window_at(1, "notepad").with_decoration(WindowDecoration::Server);
    w1.rectangle = rect(100, 100, 500, 400);
    let mut w2 = window_at(2, "notepad");
    w2.rectangle = rect(700, 140, 460, 360);
    base.windows = vec![w1, w2];
    base.focused_window = Some(1);
    base.pointer = Point { x: 200.0, y: 200.0 };

    // Run a clean multi-step fast sequence followed by a real window focus
    // change and compare its exact wire bytes against an unskipped run on a
    // fresh thread so both start from the same retained-scene revision base.
    let snap = seeddesk_ui::appearance::current();
    let base_proto = base.for_generation().into_protocol();
    let run_sequence = |force_every_step: bool| -> (
        Vec<Vec<u8>>,
        ProtocolDesktopState,
        ComposedOutputs,
        u64,
        u64,
    ) {
        let base_proto = base_proto.clone();
        let snap = snap.clone();
        std::thread::spawn(move || {
            let _drafts = no_abandoned_draft();
            seeddesk_ui::appearance::adopt(snap);
            let mut exchange = PipeExchange::restored(base_proto.into());
            let warm = exchange.broker_view.clone();
            let _ = exchange.event_raw(&warm, pointer_motion(205.0, 220.0));
            let warm = exchange.broker_view.clone();
            let _ = exchange.event_raw(&warm, pointer_motion(210.0, 220.0));
            reset_scene_refresh_counters();
            let mut packets = Vec::new();
            for event in [
                pointer_motion(220.0, 220.0),
                pointer_motion(340.0, 260.0),
                pointer_motion(1200.0, 420.0),
            ] {
                if force_every_step {
                    invalidate_migration_cache();
                    invalidate_scene_refresh_cache();
                }
                let view = exchange.broker_view.clone();
                let (bytes, _) = exchange.event_raw(&view, event);
                packets.push(bytes);
            }
            let skips = scene_refresh_skips();
            let runs_before_change = scene_refresh_runs();
            if force_every_step {
                invalidate_migration_cache();
                invalidate_scene_refresh_cache();
            }
            let mut changed = exchange.broker_view.clone();
            changed.focused_window = Some(2);
            let (splice_bytes, _) = exchange.event_raw(&changed, DesktopEvent::StateChanged);
            packets.push(splice_bytes);
            (
                packets,
                exchange.broker_view,
                exchange.broker_composed,
                runs_before_change,
                skips,
            )
        })
        .join()
        .unwrap()
    };
    let (fast_packets, fast_view, fast_composed, fast_runs, fast_skips) = run_sequence(false);
    let (forced_packets, forced_view, forced_composed, forced_runs, _) = run_sequence(true);
    assert_eq!(
        fast_runs,
        0,
        "unexpected scene refresh run, migration_miss={}, scene_miss={}",
        last_migration_miss_reason(),
        last_scene_refresh_miss_reason()
    );
    assert_eq!(fast_skips, 3);
    assert_eq!(forced_runs, 3);
    assert_eq!(fast_packets, forced_packets);
    assert_eq!(fast_view, forced_view);
    assert_eq!(fast_composed, forced_composed);

    let mut exchange = PipeExchange::restored(base);
    let v = exchange.broker_view.clone();
    let _ = exchange.event_raw(&v, pointer_motion(245.0, 250.0));
    let v = exchange.broker_view.clone();
    let _ = exchange.event_raw(&v, pointer_motion(250.0, 250.0));

    // 1. Remote foreground cursor appears on StateChanged, and a subsequent
    // ordinary motion skips scene.refresh while preserving the foreground cursor.
    reset_scene_refresh_counters();
    let mut v = exchange.broker_view.clone();
    let remote_region = v.windows[0].rectangle;
    v.remote_input
        .push(seeddesk_core::window_access::RemoteWindowInput {
            window: 1,
            paused: false,
            pointer: Some(Point { x: 40.0, y: 40.0 }),
            regions: vec![remote_region],
            label: "Test chat".to_owned(),
            tint: 0,
        });
    let _ = exchange.event_raw(&v, DesktopEvent::StateChanged);
    assert_eq!(
        scene_refresh_runs(),
        1,
        "foreground remote input must refresh scene"
    );
    assert!(
        !exchange.broker_composed.foreground.is_empty(),
        "remote foreground cursor must be emitted"
    );
    let expected_foreground = exchange.broker_composed.foreground.clone();
    reset_scene_refresh_counters();
    let v = exchange.broker_view.clone();
    let _ = exchange.event_raw(&v, pointer_motion(255.0, 250.0));
    assert_eq!(
        scene_refresh_runs(),
        0,
        "ordinary motion with unchanged remote cursor must skip (migration_miss={}, scene_miss={})",
        last_migration_miss_reason(),
        last_scene_refresh_miss_reason()
    );
    assert_eq!(
        exchange.broker_composed.foreground, expected_foreground,
        "skipped scene refresh must preserve foreground cursor"
    );

    // 1b. Microphone notice copy appears on recording start, survives a skipped
    // ordinary motion byte for byte, survives Clock and Frames events, and
    // disappears once the recording ends.
    {
        let _clock = StableTargetClock::new();
        fix_keyboard_clock(fixed_keyboard_clock() + BAR_SETTLE);
        let mut v = exchange.broker_view.clone();
        v.remote_input.clear();
        let snapshot_state = DesktopState::from(v.clone());
        status_with_sound(
            &snapshot_state,
            &sound::StandInMachine {
                activity: Some(sound::CaptureActivity {
                    known: true,
                    microphone_running: 1,
                    ..sound::CaptureActivity::default()
                }),
                ..ordinary_machine()
            },
        );
        reset_scene_refresh_counters();
        let _ = exchange.event_raw(&v, DesktopEvent::StateChanged);
        assert!(
            !exchange.broker_composed.foreground.is_empty(),
            "recording start must emit the microphone foreground copy"
        );
        let recording_foreground = exchange.broker_composed.foreground.clone();
        // Warm one motion so the cache key matches post-recording state, then
        // verify a skipped ordinary motion preserves foreground byte for byte.
        let v = exchange.broker_view.clone();
        let _ = exchange.event_raw(&v, pointer_motion(256.0, 250.0));
        reset_scene_refresh_counters();
        let v = exchange.broker_view.clone();
        let _ = exchange.event_raw(&v, pointer_motion(257.0, 250.0));
        assert_eq!(
            scene_refresh_runs(),
            0,
            "ordinary motion with active recording must skip (migration_miss={}, scene_miss={})",
            last_migration_miss_reason(),
            last_scene_refresh_miss_reason()
        );
        assert_eq!(
            exchange.broker_composed.foreground, recording_foreground,
            "skipped refresh must preserve microphone foreground copy byte for byte"
        );
        let v = exchange.broker_view.clone();
        let _ = exchange.event_raw(
            &v,
            DesktopEvent::Clock {
                time: seeddesk_core::desktop_protocol::WallClockTime {
                    year: 2026,
                    month: 5,
                    day: 12,
                    hour: 14,
                    minute: 35,
                    second: 0,
                },
            },
        );
        assert_eq!(
            exchange.broker_composed.foreground, recording_foreground,
            "Clock event must keep microphone foreground copy"
        );
        let v = exchange.broker_view.clone();
        let _ = exchange.event_raw(
            &v,
            DesktopEvent::Frames {
                interval_micros: 1_000_000,
                displays: Vec::new(),
            },
        );
        assert_eq!(
            exchange.broker_composed.foreground, recording_foreground,
            "Frames event must keep microphone foreground copy"
        );
        let snapshot_state = DesktopState::from(exchange.broker_view.clone());
        status_with_sound(
            &snapshot_state,
            &sound::StandInMachine {
                activity: Some(sound::CaptureActivity {
                    known: true,
                    ..sound::CaptureActivity::default()
                }),
                ..ordinary_machine()
            },
        );
        let v = exchange.broker_view.clone();
        let _ = exchange.event_raw(&v, DesktopEvent::StateChanged);
        assert!(
            exchange.broker_composed.foreground.is_empty(),
            "ending the recording must remove the microphone foreground copy"
        );
    }

    // 2. Appearance change (high contrast)
    reset_scene_refresh_counters();
    let mut snap = seeddesk_ui::appearance::current();
    snap.preferences.high_contrast = !snap.preferences.high_contrast;
    seeddesk_ui::appearance::adopt(snap);
    let v = exchange.broker_view.clone();
    let _ = exchange.event_raw(&v, pointer_motion(260.0, 250.0));
    assert_eq!(
        scene_refresh_runs(),
        1,
        "appearance change must refresh scene"
    );

    reset_scene_refresh_counters();
    let mut v = exchange.broker_view.clone();
    v.windows[0].rectangle.x += 20;
    let _ = exchange.event_raw(&v, DesktopEvent::StateChanged);
    assert_eq!(
        scene_refresh_runs(),
        1,
        "window geometry change must refresh scene"
    );

    // 3. Clock text change (Clock defers composition to Frames, which must refresh)
    reset_scene_refresh_counters();
    let v = exchange.broker_view.clone();
    let _ = exchange.event_raw(
        &v,
        DesktopEvent::Clock {
            time: seeddesk_core::desktop_protocol::WallClockTime {
                year: 2026,
                month: 5,
                day: 12,
                hour: 14,
                minute: 35,
                second: 1,
            },
        },
    );
    let v = exchange.broker_view.clone();
    let _ = exchange.event_raw(
        &v,
        DesktopEvent::Frames {
            interval_micros: 1_000_000,
            displays: Vec::new(),
        },
    );
    assert_eq!(
        scene_refresh_runs(),
        1,
        "clock text update must refresh scene on Frames"
    );

    reset_scene_refresh_counters();
    let mut v = exchange.broker_view.clone();
    v.pointer_cursor = PointerCursor::Text;
    let _ = exchange.event_raw(&v, pointer_motion(260.0, 250.0));
    assert_eq!(
        scene_refresh_runs(),
        1,
        "pointer cursor change must refresh scene"
    );

    // 5. Crossing onto the 200%-scaled second display
    reset_scene_refresh_counters();
    let v = exchange.broker_view.clone();
    let _ = exchange.event_raw(&v, pointer_motion(2100.0, 250.0));
    assert_eq!(
        scene_refresh_runs(),
        1,
        "crossing to another display scale must refresh scene"
    );

    let v = exchange.broker_view.clone();
    let _ = exchange.event_raw(&v, pointer_motion(260.0, 250.0));
    let title_bar = window_title_bar(&exchange.broker_view.windows[0])
        .expect("server-decorated window must have a title bar");
    let (_, close_rect) = title_controls(title_bar)
        .into_iter()
        .find(|(control, _)| *control == TitleControl::Close)
        .expect("title bar must carry a Close control");
    let close_x = f64::from(close_rect.x + close_rect.width / 2);
    let close_y = f64::from(close_rect.y + close_rect.height / 2);
    reset_scene_refresh_counters();
    let v = exchange.broker_view.clone();
    let _ = exchange.event_raw(&v, pointer_motion(close_x, close_y));
    assert_eq!(
        scene_refresh_runs(),
        1,
        "hovering a title-bar control must refresh scene"
    );

    reset_scene_refresh_counters();
    let bar = bar_rect(shell(exchange.broker_view.outputs[0]));
    let v = exchange.broker_view.clone();
    let _ = exchange.event_raw(
        &v,
        pointer_motion(f64::from(bar.x + 12), f64::from(bar.y + bar.height / 2)),
    );
    assert_eq!(
        scene_refresh_runs(),
        1,
        "entering the bar must refresh scene"
    );

    // 9. Thread-local Slow Keys wait must never be skipped after a settled refresh.
    cancel_pending_slow_key();
    let mut slow_base = desk_state();
    slow_base.windows = vec![window_at(1, "notepad")];
    slow_base.focused_window = Some(1);
    choose_slow_keys(&mut slow_base, true, 600);
    let mut slow_exchange = PipeExchange::restored(slow_base);
    let v = slow_exchange.broker_view.clone();
    let _ = slow_exchange.event_raw(&v, pointer_motion(160.0, 160.0));
    let v = slow_exchange.broker_view.clone();
    let _ = slow_exchange.event_raw(&v, pointer_motion(170.0, 160.0));
    for serial in 1..=2_u64 {
        reset_scene_refresh_counters();
        let v = slow_exchange.broker_view.clone();
        let _ = slow_exchange.key_raw(
            &v,
            KeyPress {
                press_serial: serial,
                other_modifiers: false,
                keysym: 0,
                modifiers: MOD_NONE,
                evdev_code: 44,
                state: ShortcutKeyState::Pressed,
                physical_modifiers: None,
                broker_owned: false,
                remote: false,
                text: Some('z'),
            },
        );
        assert_eq!(
            scene_refresh_runs(),
            1,
            "Slow Keys press {serial} must run scene settlement to schedule its wake"
        );
        assert!(
            slow_exchange
                .broker_composed
                .wake_after_micros
                .is_some_and(|wait| wait <= 600_000),
            "Slow Keys press {serial} must schedule its acceptance wake, got {:?}",
            slow_exchange.broker_composed.wake_after_micros
        );
        let v = slow_exchange.broker_view.clone();
        let _ = slow_exchange.key_raw(
            &v,
            KeyPress {
                press_serial: serial,
                other_modifiers: false,
                keysym: 0,
                modifiers: MOD_NONE,
                evdev_code: 44,
                state: ShortcutKeyState::Released,
                physical_modifiers: None,
                broker_owned: false,
                remote: false,
                text: None,
            },
        );
        let v = slow_exchange.broker_view.clone();
        let _ = slow_exchange.event_raw(&v, pointer_motion(180.0 + serial as f64 * 10.0, 160.0));
    }
    cancel_pending_slow_key();

    // 10. Unmagnified privacy signs survive a skipped scene refresh, clear when
    // recording stops, and appear in a restored desktop process's first answer.
    std::thread::spawn(move || {
        use seeddesk_core::desktop_protocol::{DesktopTargetGeometry, TargetGeometry};
        use seeddesk_ui::accessibility::service::ZoomFollow;
        let _drafts = no_abandoned_draft();
        let mut mag_base = desk_state();
        mag_base.outputs = vec![rect(0, 0, 1920, 1080)];
        rehome_displays(&mut mag_base);
        mag_base.windows = vec![window_at(1, "notepad")];
        mag_base.focused_window = Some(1);
        mag_base.pointer = Point { x: 200.0, y: 200.0 };
        mag_base.target_geometry = DesktopTargetGeometry {
            window: Some(1),
            target: Some("field".into()),
            revision: 1,
            focus: TargetGeometry::Rectangle {
                rectangle: rect(400, 300, 2, 20),
            },
            caret: TargetGeometry::Rectangle {
                rectangle: rect(400, 300, 2, 20),
            },
            caret_sensitive: false,
            focused_caret_sensitive: false,
            host_card_shown: false,
            private_areas: Vec::new(),
        };
        choose_zoom(&mut mag_base, true, 400);
        choose_zoom_follow(&mut mag_base, ZoomFollow::TextCaret);
        let mut recording = ordinary_machine();
        recording.activity = Some(sound::CaptureActivity {
            known: true,
            microphone_running: 1,
            ..sound::CaptureActivity::default()
        });
        crate::sound::stand_in_machine(&recording);
        crate::system_status::stand_in(SystemStatus {
            network: connected_network(),
            bluetooth: BluetoothStatus::default(),
        });
        let mut mag_exchange = PipeExchange::restored(mag_base.clone());
        assert!(
            !mag_exchange.broker_view.appearance.unmagnified.is_empty(),
            "a restored desktop process must carry the magnified privacy sign in its first answer"
        );
        let v = mag_exchange.broker_view.clone();
        let _ = mag_exchange.event_raw(&v, pointer_motion(205.0, 205.0));
        let v = mag_exchange.broker_view.clone();
        let _ = mag_exchange.event_raw(&v, pointer_motion(210.0, 205.0));
        let expected_signs = mag_exchange.broker_view.appearance.unmagnified.clone();
        assert!(!expected_signs.is_empty());
        reset_scene_refresh_counters();
        let v = mag_exchange.broker_view.clone();
        let _ = mag_exchange.event_raw(&v, pointer_motion(215.0, 205.0));
        assert_eq!(
            scene_refresh_runs(),
            0,
            "ordinary motion must reuse the retained scene (migration_miss={}, scene_miss={})",
            last_migration_miss_reason(),
            last_scene_refresh_miss_reason()
        );
        assert_eq!(
            mag_exchange.broker_view.appearance.unmagnified, expected_signs,
            "reusing the retained scene must keep the unmagnified privacy sign intact"
        );
        status_with_sound(&mag_base, &ordinary_machine());
        let v = mag_exchange.broker_view.clone();
        let _ = mag_exchange.event_raw(
            &v,
            DesktopEvent::Wake {
                elapsed_micros: 1_000,
            },
        );
        assert!(
            mag_exchange.broker_view.appearance.unmagnified.is_empty(),
            "ending the recording must clear the unmagnified privacy sign"
        );
        status_with_sound(&mag_base, &recording);
        let restored = PipeExchange::restored(mag_base);
        assert!(
            !restored.broker_view.appearance.unmagnified.is_empty(),
            "restoring while recording must carry the sign in the first answer"
        );
        forget_microphone_hold();
    })
    .join()
    .unwrap();
}

#[test]
fn reader_description_steps_aside_for_a_waiting_request_and_ends_on_the_settled_desktop() {
    let _drafts = no_abandoned_draft();
    reset_reader_described();

    let mut state_a = desk_state();
    state_a.windows = vec![window_at(1, "notepad")];
    state_a = migrate_state(state_a);
    let view_a = state_a.for_generation();
    let mut state_b = open_desk_menu(state_a.clone());
    refresh_scene(&mut state_b);
    let view_b = state_b.for_generation();
    assert_ne!(view_a.scene_id, view_b.scene_id);
    let expected_a = reader_windows(&view_a);
    let expected_b = reader_windows(&view_b);
    reset_reader_described();

    let t0 = seeddesk_core::clock::behaviour();
    let mut coalescer = ReaderDescriptionCoalescer::default();
    let mut published: Vec<Vec<seeddesk_ui::accessibility::WindowSnapshot>> = Vec::new();

    // A key's answer owes a description at once. The description starts and
    // asks the shell about one point; then a request is waiting, and the
    // loop gets it back before a second probe.
    coalescer.note_answer(true);
    let mut looks = 0;
    let described = coalescer.work_while_idle_with(
        &view_a,
        || {
            looks += 1;
            looks > 2
        },
        || true,
        || t0,
        |w| published.push(w),
    );
    assert_eq!(described, 0);
    assert_eq!(looks, 3, "one probe, then the waiting request goes first");
    assert!(coalescer.is_describing());
    assert!(published.is_empty());

    // The waiting request was a key that opened the menu. Once nothing waits,
    // the description that was under way finishes on the desktop it started
    // on, and the one the key owed follows on the desktop as it settled.
    coalescer.note_answer(true);
    let described =
        coalescer.work_while_idle_with(&view_b, || false, || true, || t0, |w| published.push(w));
    assert_eq!(described, 2);
    assert!(!coalescer.is_describing());
    assert_eq!(published, vec![expected_a, expected_b]);

    // A reader that leaves while a description is collected hears nothing of it.
    coalescer.note_answer(true);
    let mut looks = 0;
    coalescer.work_while_idle_with(
        &view_a,
        || {
            looks += 1;
            looks > 2
        },
        || true,
        || t0,
        |w| published.push(w),
    );
    assert!(coalescer.is_describing());
    let described =
        coalescer.work_while_idle_with(&view_a, || false, || false, || t0, |w| published.push(w));
    assert_eq!(described, 0);
    assert!(!coalescer.is_describing());
    assert_eq!(published.len(), 2);
}

#[test]
fn reader_description_coalesces_waiting_requests_and_tracks_for_generation_scene_ids() {
    let _drafts = no_abandoned_draft();
    reset_reader_described();

    let mut state_a = desk_state();
    state_a.windows = vec![window_at(1, "notepad")];
    state_a = migrate_state(state_a);
    let view_a = state_a.for_generation();
    assert!(view_a.scene.is_empty() && view_a.scene_id != 0);

    let mut state_b = open_desk_menu(state_a.clone());
    refresh_scene(&mut state_b);
    let view_b = state_b.for_generation();
    assert_ne!(view_a.scene_id, view_b.scene_id);

    let t0 = seeddesk_core::clock::behaviour();
    let mut coalescer = ReaderDescriptionCoalescer::default();
    let mut published: Vec<Vec<seeddesk_ui::accessibility::WindowSnapshot>> = Vec::new();

    coalescer.note_answer(false);
    assert!(
        (coalescer.work_while_idle_with(&view_a, || false, || true, || t0, |w| published.push(w))
            != 0)
    );
    assert_eq!(published.len(), 1);
    assert_eq!(published[0], reader_windows(&view_a));

    coalescer.note_answer(true);
    assert!(
        !(coalescer.work_while_idle_with(&view_a, || false, || true, || t0, |w| published.push(w))
            != 0)
    );
    assert_eq!(published.len(), 1);

    // A burst of waiting requests containing one immediate input (key) followed by motions
    // suppresses work while busy, then runs one immediate description once idle without waiting for
    // MOTION_REDESCRIBE.
    coalescer.note_answer(false);
    assert!(
        !(coalescer.work_while_idle_with(&view_b, || true, || true, || t0, |w| published.push(w))
            != 0)
    );
    coalescer.note_answer(true);
    assert!(
        !(coalescer.work_while_idle_with(&view_b, || true, || true, || t0, |w| published.push(w))
            != 0)
    );
    coalescer.note_answer(false);
    assert!(
        !(coalescer.work_while_idle_with(&view_b, || true, || true, || t0, |w| published.push(w))
            != 0)
    );
    coalescer.note_answer(false);
    assert!(
        (coalescer.work_while_idle_with(
            &view_b,
            || false,
            || true,
            || t0 + Duration::from_millis(10),
            |w| published.push(w)
        ) != 0)
    );
    assert_eq!(published.len(), 2);
    assert_eq!(published[1], reader_windows(&view_b));

    // Motion-only scene change respects the manual clock's MOTION_REDESCRIBE
    // interval when no immediate input occurred.
    let t_settled = t0 + Duration::from_millis(10);
    coalescer.note_answer(false);
    assert!(
        !(coalescer.work_while_idle_with(
            &view_a,
            || false,
            || true,
            || t_settled + Duration::from_millis(50),
            |w| published.push(w)
        ) != 0)
    );
    assert_eq!(published.len(), 2);
    coalescer.note_answer(false);
    assert!(
        (coalescer.work_while_idle_with(
            &view_a,
            || false,
            || true,
            || t_settled + Duration::from_millis(100),
            |w| published.push(w)
        ) != 0)
    );
    assert_eq!(published.len(), 3);
    assert_eq!(published[2], reader_windows(&view_a));

    // Verify PrivateProtocolInput::has_waiting_request() detects both pipe-ready
    // bytes and unread buffered bytes without blocking.
    use std::os::fd::FromRawFd;
    let mut fds = [0_i32; 2];
    assert_eq!(unsafe { libc::pipe(fds.as_mut_ptr()) }, 0);
    let read_file = unsafe { fs::File::from_raw_fd(fds[0]) };
    let mut write_file = unsafe { fs::File::from_raw_fd(fds[1]) };
    let mut protocol_input = PrivateProtocolInput::new(read_file);
    assert!(!protocol_input.has_waiting_request());

    write_file.write_all(b"first\nsecond\n").unwrap();
    write_file.flush().unwrap();
    assert!(protocol_input.has_waiting_request());

    let line1 = read_private_protocol_line(&mut protocol_input).unwrap();
    assert_eq!(&line1[..], b"first\n");
    assert!(
        protocol_input.has_waiting_request(),
        "second line already buffered in PrivateProtocolInput must report waiting"
    );

    let line2 = read_private_protocol_line(&mut protocol_input).unwrap();
    assert_eq!(&line2[..], b"second\n");
    assert!(!protocol_input.has_waiting_request());
}

fn wire_event_round(
    exchange: &mut PipeExchange,
    current: &ProtocolDesktopState,
    event: DesktopEvent,
) -> DesktopAction {
    let pointer = event_pointer(&event);
    let input = is_input_event(&event);
    let mut baseline = exchange.broker_view.clone();
    write_event_facts(&mut baseline, pointer, input);
    let mut current = current.clone();
    write_event_facts(&mut current, pointer, input);
    let request = WireRequest::event(
        event,
        Default::default(),
        DesktopChanges::request(&baseline, &current),
    );
    let request_bytes = serde_json::to_vec(&request).unwrap();
    let decoded: WireRequest = serde_json::from_slice(&request_bytes).unwrap();
    let super::CompletedRequest { request, answering } =
        complete_wire_request(&mut exchange.held, decoded);
    let response = super::handle_request(request, &DesktopPolicy::default());
    let response = super::wire_response(&mut exchange.held, response, answering, Vec::new())
        .expect("the desktop answers the event it was handed");
    let response_bytes = serde_json::to_vec(&response).unwrap();
    let decoded_response: WireResponse = serde_json::from_slice(&response_bytes)
        .expect("the broker reads every wire answer back from bytes");
    let WireResponse::Updated {
        changes, action, ..
    } = decoded_response
    else {
        panic!("expected WireResponse::Updated, got {decoded_response:?}");
    };
    let mut answer = current;
    changes
        .write_answer_into(&mut answer, &exchange.broker_composed)
        .expect("the broker rebuilds every answer from the desktop it holds");
    exchange.broker_composed = ComposedOutputs::of(&answer);
    exchange.broker_view = answer.for_generation();
    action
}

fn wire_key_round(exchange: &mut PipeExchange, key: KeyPress) -> (DesktopAction, bool) {
    let mut baseline = exchange.broker_view.clone();
    write_event_facts(&mut baseline, None, true);
    let mut current = exchange.broker_view.clone();
    write_event_facts(&mut current, None, true);
    let request = WireRequest::Key {
        source: KeyInputSource::Physical,
        key,
        press_sequence: None,
        previous: Default::default(),
        changes: DesktopChanges::request(&baseline, &current),
    };
    let request_bytes = serde_json::to_vec(&request).unwrap();
    let decoded: WireRequest = serde_json::from_slice(&request_bytes).unwrap();
    let super::CompletedRequest { request, answering } =
        complete_wire_request(&mut exchange.held, decoded);
    let response = super::handle_request(request, &DesktopPolicy::default());
    let response = super::wire_response(&mut exchange.held, response, answering, Vec::new())
        .expect("the desktop answers the key it was handed");
    let response_bytes = serde_json::to_vec(&response).unwrap();
    let decoded_response: WireResponse = serde_json::from_slice(&response_bytes)
        .expect("the broker reads every wire key answer back from bytes");
    let WireResponse::Key {
        changes,
        action,
        consumed,
        ..
    } = decoded_response
    else {
        panic!("expected WireResponse::Key, got {decoded_response:?}");
    };
    let mut answer = current;
    changes
        .write_answer_into(&mut answer, &exchange.broker_composed)
        .expect("the broker rebuilds every key answer from the desktop it holds");
    exchange.broker_composed = ComposedOutputs::of(&answer);
    exchange.broker_view = answer.for_generation();
    (action, consumed)
}

fn export_and_restore(exchange: &mut PipeExchange) -> PipeExchange {
    let generation_state = exported_media_private_state(exchange);
    let mut protocol = exchange.broker_view.clone();
    protocol.generation_state = generation_state;
    let restored = DesktopState::from(protocol);
    PipeExchange::restored(restored)
}

fn pipe_service_event(
    request: u64,
    source: DesktopServiceRequestSource,
    application_id: &str,
    launch_serial: u64,
    origin: DesktopServiceOrigin,
    body: Vec<u8>,
) -> DesktopEvent {
    DesktopEvent::DesktopServiceRequest {
        request,
        principal: None,
        authenticated_relay: false,
        authenticated_image: None,
        source,
        confined_network: None,
        application_id: application_id.to_owned(),
        application_instance: DesktopApplicationInstance::Launch {
            serial: launch_serial,
        },
        origin,
        body,
        descriptor: false,
    }
}

#[test]
fn odd_plain_values_from_outside_restore_again() {
    use crate::global_shortcuts as gs;

    let odd_texts = [
        String::new(),
        " ".to_owned(),
        "tab\tbell\x07line\n".to_owned(),
        "a".repeat(300),
        "ж".repeat(150),
        "界".repeat(100),
        "z".repeat(4096),
    ];

    for (index, text) in odd_texts.iter().enumerate() {
        let base_req = 1000 + (index as u64) * 20;

        // 1. Window title and program name.
        {
            let mut exchange = PipeExchange::restored(desk_state());
            let mut current = exchange.broker_view.clone();
            let mut win = window_at(99, "notepad");
            win.title = text.clone();
            win.client_app_id = text.clone();
            current.windows.push(win);
            wire_event_round(&mut exchange, &current, DesktopEvent::StateChanged);
            let current = exchange.broker_view.clone();
            wire_event_round(
                &mut exchange,
                &current,
                DesktopEvent::WindowArrived {
                    window: 99,
                    desktop_initiated: false,
                },
            );
            let _ = export_and_restore(&mut exchange);
        }

        // 2. Notification.
        {
            let mut exchange = PipeExchange::restored(desk_state());
            let current = exchange.broker_view.clone();
            wire_event_round(
                &mut exchange,
                &current,
                DesktopEvent::OperationalNotice {
                    summary: text.clone(),
                    body: text.clone(),
                },
            );
            let _ = export_and_restore(&mut exchange);
        }

        // 3. Application shortcut.
        {
            let mut initial = click_focus_state();
            initial.keyboard.policy = Some(desktop_policy().keyboard);
            let mut exchange = PipeExchange::restored(initial);
            let mut origin = asking_program("/fixture", 500 + index as u32);
            origin.delegated = Some(DesktopServiceProcess {
                pid: 600 + index as u32,
                start_ticks: 1,
                program: "/fixture".to_owned(),
            });
            origin.bus_application_id = Some("viewer".to_owned());
            let session_path = "/org/freedesktop/portal/desktop/session/1_2/odd";
            let create = serde_json::to_vec(&gs::Envelope {
                service: gs::PORTAL_SERVICE.to_owned(),
                version: 1,
                session: session_path.to_owned(),
                call: gs::Call::Create,
            })
            .unwrap();
            let current = exchange.broker_view.clone();
            wire_event_round(
                &mut exchange,
                &current,
                pipe_service_event(
                    base_req,
                    DesktopServiceRequestSource::Application,
                    "viewer",
                    10,
                    origin.clone(),
                    create,
                ),
            );
            for (offset, action_id) in [text.as_str(), "talk"].into_iter().enumerate() {
                let bind = serde_json::to_vec(&gs::Envelope {
                    service: gs::PORTAL_SERVICE.to_owned(),
                    version: 1,
                    session: session_path.to_owned(),
                    call: gs::Call::Bind {
                        request: format!(
                            "/org/freedesktop/portal/desktop/request/1_2/odd_{index}_{offset}"
                        ),
                        actions: vec![gs::Action {
                            id: action_id.to_owned(),
                            description: text.clone(),
                            preferred_trigger: Some(text.clone()),
                        }],
                    },
                })
                .unwrap();
                let current = exchange.broker_view.clone();
                wire_event_round(
                    &mut exchange,
                    &current,
                    pipe_service_event(
                        base_req + 1 + offset as u64,
                        DesktopServiceRequestSource::Application,
                        "viewer",
                        10,
                        origin.clone(),
                        bind,
                    ),
                );
                exchange = export_and_restore(&mut exchange);
            }
        }

        // 4. File question.
        {
            let catalog = hold_catalog(vec![catalog_app("trusted-browser", 900, 640)]);
            for (offset, title) in [text.as_str(), "Save file"].into_iter().enumerate() {
                let mut initial = desk_state();
                initial.repository_catalog_id.clone_from(&catalog.identity);
                let mut exchange = PipeExchange::restored(initial);
                let mut request =
                    file_chooser_request(portal::FileChooserKind::SaveFile, Path::new("/"));
                request.title = title.to_owned();
                request.accept_label = Some(text.clone());
                request.current_name = Some(text.clone());
                let body = portal::encode_policy_call(portal::PolicyCall::ChooseFiles {
                    request_handle: format!(
                        "/org/freedesktop/portal/desktop/request/1_2/choose_{index}_{offset}"
                    ),
                    request: Box::new(request),
                })
                .unwrap();
                let current = exchange.broker_view.clone();
                wire_event_round(
                    &mut exchange,
                    &current,
                    pipe_service_event(
                        base_req + 5 + offset as u64,
                        DesktopServiceRequestSource::Application,
                        "trusted-browser",
                        20,
                        asking_program("/usr/bin/example", 4242),
                        body,
                    ),
                );
                let _ = export_and_restore(&mut exchange);
            }
        }

        // 5. Saved window data.
        {
            let catalog = hold_catalog(vec![catalog_app(SEEDTERM_APPLICATION_ID, 800, 520)]);
            let mut initial = desk_state();
            initial.repository_catalog_id.clone_from(&catalog.identity);
            let mut win = test_window(1, rect(120, 100, 640, 420))
                .with_app(SEEDTERM_APPLICATION_ID)
                .with_instance(DesktopApplicationInstance::Launch { serial: 30 });
            win.client_app_id = SEEDTERM_APPLICATION_ID.to_owned();
            win.external_parent_handles = vec!["wayland:odd-startup-window".to_owned()];
            initial.windows = vec![win];
            initial.focused_window = Some(1);
            let mut initial = migrate_state(initial);
            let watch_body = serde_json::to_vec(&serde_json::json!({
                "service": "startup_state",
                "version": 1,
                "operation": "watch",
                "window": "wayland:odd-startup-window",
            }))
            .unwrap();
            let _ = app_service_call(
                &mut initial,
                base_req + 10,
                SEEDTERM_APPLICATION_ID,
                30,
                asking_program("/usr/bin/seedterm", 700),
                watch_body,
            );
            let capture_action = toggle_startup_window(&mut initial, 1);
            let DesktopAction::SendDesktopServiceEvent { body, .. } = capture_action else {
                panic!("expected startup capture event, got {capture_action:?}");
            };
            let capture = serde_json::from_slice::<serde_json::Value>(&body).unwrap()["capture"]
                .as_u64()
                .unwrap();
            let mut exchange = PipeExchange::restored(initial);
            let store_body = serde_json::to_vec(&serde_json::json!({
                "service": "startup_state",
                "version": 1,
                "operation": "store",
                "capture": capture,
                "state": { "text": text },
            }))
            .unwrap();
            let current = exchange.broker_view.clone();
            wire_event_round(
                &mut exchange,
                &current,
                pipe_service_event(
                    base_req + 11,
                    DesktopServiceRequestSource::Application,
                    SEEDTERM_APPLICATION_ID,
                    30,
                    asking_program("/usr/bin/seedterm", 700),
                    store_body,
                ),
            );
            let _ = export_and_restore(&mut exchange);
        }

        // 6. Microphone name.
        {
            let initial = status_state();
            status_with_sound(
                &initial,
                &sound::StandInMachine {
                    input: Some(("USB microphone".to_owned(), false, false)),
                    ..ordinary_machine()
                },
            );
            let mut exchange = PipeExchange::restored(initial);
            let (_, consumed) = wire_key_round(
                &mut exchange,
                KeyPress {
                    press_serial: 0,
                    other_modifiers: false,
                    keysym: 0,
                    modifiers: MOD_NONE,
                    evdev_code: MICROPHONE_MUTE_EVDEV_CODE,
                    state: ShortcutKeyState::Pressed,
                    physical_modifiers: None,
                    broker_owned: false,
                    remote: false,
                    text: None,
                },
            );
            assert!(consumed, "microphone key initiates the mute request");
            let (request, muting) = sound::microphone_asked_for()
                .expect("microphone key asks the sound server to mute");
            assert!(muting);
            sound::stand_in_microphone_outcome(
                request,
                sound::MicrophoneOutcome::Applied {
                    label: Some(text.clone()),
                    muted: true,
                },
            );
            let current = exchange.broker_view.clone();
            wire_event_round(
                &mut exchange,
                &current,
                DesktopEvent::Wake {
                    elapsed_micros: MICROPHONE_POLL_MICROS,
                },
            );
            let _ = export_and_restore(&mut exchange);
        }
    }
}

#[test]
fn settings_that_could_not_be_read_back_are_not_handed_over() {
    let mut initial = desk_state();
    update_persistent_state(&mut initial, |persistent| {
        // Fill saved settings just below the broker's 64 KiB cap.
        persistent.carried.insert(
            "padding".to_owned(),
            serde_json::Value::String("a".repeat(62 * 1024)),
        );
    });
    assert!(
        persistent_state_fits(&persistent_state(&initial)),
        "baseline settings fit below the 64 KiB limit"
    );
    let mut exchange = PipeExchange::restored(initial);

    // Pushing settings above 64 KiB answers Updated, carries no settings,
    // keeps the prior settings, and leaves the next answer working.
    let overflow_changes = expect_wire_updated(pipe_round(
        &mut exchange,
        DesktopChanges::default(),
        |state| {
            update_persistent_state(state, |persistent| {
                persistent.carried.insert(
                    "overflow".to_owned(),
                    serde_json::Value::String("b".repeat(8 * 1024)),
                );
            });
        },
    ));
    assert_eq!(
        overflow_changes.persistent_state, None,
        "settings above 64 KiB are held back instead of handed over"
    );
    let follow_up = expect_wire_updated(pipe_round(
        &mut exchange,
        DesktopChanges::default(),
        |state| {
            update_persistent_state(state, |persistent| {
                persistent.hidden_bars.insert("card0-DP-1".to_owned());
            });
        },
    ));
    assert!(
        follow_up.persistent_state.is_some(),
        "the next valid settings change still goes through after a held-back save"
    );

    // A key repeat of zero is rejected by validate_saved_settings, held back
    // from the answer, and leaves the next answer working.
    let bad_repeat = expect_wire_updated(pipe_round(
        &mut exchange,
        DesktopChanges::default(),
        |state| {
            update_persistent_state(state, |persistent| {
                persistent.key_repeat = Some(KeyRepeatPolicy::Enabled {
                    delay_millis: 0,
                    rate_hz: 0,
                });
            });
        },
    ));
    assert_eq!(
        bad_repeat.persistent_state, None,
        "settings with key repeat of zero are never handed over"
    );

    // Invalid repository choice maps are held back by the same whole-state
    // saved-settings check.
    let bad_shortcut_repo = expect_wire_updated(pipe_round(
        &mut exchange,
        DesktopChanges::default(),
        |state| {
            update_persistent_state(state, |persistent| {
                persistent
                    .shortcut_repositories
                    .insert("viewer".to_owned(), String::new());
            });
        },
    ));
    assert_eq!(
        bad_shortcut_repo.persistent_state, None,
        "malformed shortcut_repositories are never handed over"
    );
    let bad_startup_repo = expect_wire_updated(pipe_round(
        &mut exchange,
        DesktopChanges::default(),
        |state| {
            update_persistent_state(state, |persistent| {
                persistent
                    .startup_data_repositories
                    .insert("viewer".to_owned(), "bad\nrepo".to_owned());
            });
        },
    ));
    assert_eq!(
        bad_startup_repo.persistent_state, None,
        "malformed startup_data_repositories are never handed over"
    );

    let after = expect_wire_updated(pipe_round(
        &mut exchange,
        DesktopChanges::default(),
        |state| {
            update_persistent_state(state, |persistent| {
                persistent.hidden_bars.insert("card0-DP-2".to_owned());
            });
        },
    ));
    assert!(
        after.persistent_state.is_some(),
        "valid settings changes continue working after rejected ones"
    );
    let _ = export_and_restore(&mut exchange);
}

#[test]
fn saved_settings_from_before_and_after_repository_scoping_load_and_validate() {
    use crate::global_shortcuts as gs;

    let mut viewer = catalog_app("viewer", 800, 600);
    viewer.repository = Some("photos".to_owned());
    let catalog = hold_catalog(vec![viewer]);

    // 1. A saved state written before shortcut_repositories and
    //    startup_data_repositories existed omits both keys. It must load,
    //    preserve every existing preference, name the installed repository
    //    choices automatically, and pass whole-state validation.
    let mut pre_state = PersistentState {
        application_shortcuts: vec![gs::Assignment {
            application: "viewer".to_owned(),
            id: "capture".to_owned(),
            description: "Capture".to_owned(),
            trigger: Some("CTRL+y".to_owned()),
            enabled: true,
            revoked: false,
        }],
        startup_arrangements: vec![StartupArrangement {
            id: 1,
            desktop: None,
            windows: vec![StartupWindow {
                id: 1,
                program: PinnedProgram::Declared("viewer".to_owned()),
                desktop: 1,
                display: None,
                area: rect(100, 100, 400, 400),
                placement: RulePlacement::Usual,
                keep_above: false,
                group: None,
                front: false,
                state: Some(serde_json::json!({ "tab": "gallery" })),
            }],
        }],
        key_repeat: Some(KeyRepeatPolicy::Enabled {
            delay_millis: 400,
            rate_hz: 30,
        }),
        ..PersistentState::default()
    };
    pre_state.hidden_bars.insert("card0-DP-1".to_owned());
    pre_state
        .carried
        .insert("future_choice".to_owned(), serde_json::json!(true));
    let mut pre_json = serde_json::to_value(&pre_state).unwrap();
    let object = pre_json.as_object_mut().unwrap();
    object.remove("shortcut_repositories");
    object.remove("startup_data_repositories");

    let mut before_desktop = desk_state();
    before_desktop
        .repository_catalog_id
        .clone_from(&catalog.identity);
    before_desktop.persistent_state = PrivateState::received(pre_json);
    validate_private_state(&before_desktop)
        .expect("pre-scoping saved settings pass whole-state validation");
    let mut exchange = PipeExchange::restored(before_desktop);
    let restored_pre: PersistentState =
        serde_json::from_value(exchange.broker_view.persistent_state.clone()).unwrap();
    validate_saved_settings(&restored_pre).expect("restored pre-scoping settings validate");
    assert_eq!(restored_pre.application_shortcuts.len(), 1);
    assert_eq!(
        restored_pre.startup_arrangements[0].windows[0].state,
        Some(serde_json::json!({ "tab": "gallery" }))
    );
    assert_eq!(
        restored_pre.carried.get("future_choice"),
        Some(&serde_json::json!(true))
    );
    assert_eq!(
        restored_pre
            .shortcut_repositories
            .get("viewer")
            .map(String::as_str),
        Some("photos")
    );
    assert_eq!(
        restored_pre
            .startup_data_repositories
            .get("viewer")
            .map(String::as_str),
        Some("photos")
    );

    // 2. A saved state written after scoping already carries both maps and
    //    loads and round-trips cleanly.
    let post_json = exchange.broker_view.persistent_state.clone();
    let _ = export_and_restore(&mut exchange);
    let mut post_desktop = desk_state();
    post_desktop
        .repository_catalog_id
        .clone_from(&catalog.identity);
    post_desktop.persistent_state = PrivateState::received(post_json.clone());
    validate_private_state(&post_desktop)
        .expect("post-scoping saved settings pass whole-state validation");
    let mut post_exchange = PipeExchange::restored(post_desktop);
    assert_eq!(post_exchange.broker_view.persistent_state, post_json);
    let _ = export_and_restore(&mut post_exchange);

    // 3. Whole-state validation refuses malformed entries in either map.
    let mut bad_shortcut = restored_pre.clone();
    bad_shortcut
        .shortcut_repositories
        .insert("viewer".to_owned(), "x".repeat(257));
    assert!(validate_saved_settings(&bad_shortcut).is_err());

    let mut bad_startup = restored_pre;
    bad_startup
        .startup_data_repositories
        .insert(String::new(), "photos".to_owned());
    assert!(validate_saved_settings(&bad_startup).is_err());
}
