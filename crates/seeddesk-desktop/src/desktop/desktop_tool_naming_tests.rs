//! Guards desktop-tool prompt and screen-copy indicator naming: must show the started desktop
//! entry's Name and id, never the generic launcher or window title (which sits on a separate dim
//! line).
use super::super::tests::{test_window, DesktopWindowTestExt};
use super::*;
use seeddesk_core::desktop_protocol::{DesktopToolOwner, ScreenCopier};

const ENTRY: &str = "seeddesk-fixture-program-03";
const ENTRY_NAME: &str = "Fixture program 03 (seeddesk-fixture-program-03)";

fn fixture() -> DesktopState {
    reset_camera_consent_press();
    let mut state = super::super::tests::desk_state();
    state.power.session_active = true;
    state.power.lock_required = false;
    state
}

fn launch_context_of(action: &DesktopAction) -> Option<u64> {
    match action {
        DesktopAction::LaunchApplication { launch_context, .. } => Some(*launch_context),
        DesktopAction::WithDesktopIntent { operation, .. } => launch_context_of(operation),
        DesktopAction::Batch { actions } => actions.iter().find_map(launch_context_of),
        _ => None,
    }
}

fn tagged(state: &mut DesktopState, mut action: DesktopAction) -> u64 {
    tag_application_launches(state, &mut action);
    let context = launch_context_of(&action).expect("a launch");
    assert_ne!(context, 0);
    context
}

fn started_from_start(state: &mut DesktopState) -> (String, u64) {
    let application = program::launch_recipe(ENTRY).expect("the fixture entry");
    let output = shell_outputs(state)[0];
    let action = launch_desktop_entry(state, &application, output);
    let launcher = launcher_of(&action).expect("a launch");
    (launcher, tagged(state, action))
}

fn launcher_of(action: &DesktopAction) -> Option<String> {
    match action {
        DesktopAction::LaunchApplication { application_id, .. } => Some(application_id.clone()),
        DesktopAction::WithDesktopIntent { operation, .. } => launcher_of(operation),
        DesktopAction::Batch { actions } => actions.iter().find_map(launcher_of),
        _ => None,
    }
}

/// Starts the fixture entry under `launcher` with its entry in the launch's
/// service context, as the mail handler and a terminal entry do.
fn started_under(state: &mut DesktopState, launcher: &str) -> u64 {
    let mut action = launch_application_with_activation_source(
        launcher,
        Rect {
            x: 0,
            y: 0,
            width: 400,
            height: 300,
        },
        LaunchSize::Program,
        BTreeMap::new(),
        LaunchActivationTarget::ApplicationId {
            app_id: ENTRY.to_owned(),
        },
        LaunchActivationSource::Desktop,
    );
    let DesktopAction::LaunchApplication {
        service_context, ..
    } = &mut action
    else {
        panic!("not a launch: {action:?}");
    };
    service_context.insert("desktop_application".to_owned(), ENTRY.to_owned());
    tagged(state, action)
}

fn owner(application_id: &str, context: u64) -> DesktopToolOwner {
    DesktopToolOwner {
        application_id: application_id.to_owned(),
        instance: DesktopApplicationInstance::Launch {
            serial: context.max(1),
        },
        launch_context: context,
    }
}

fn with_titled_window(state: &mut DesktopState, owner: &DesktopToolOwner, title: &str) {
    let mut window = test_window(
        900,
        Rect {
            x: 10,
            y: 10,
            width: 300,
            height: 200,
        },
    )
    .with_app(&owner.application_id)
    .with_instance(owner.instance);
    window.title = title.to_owned();
    state.windows.push(window);
}

fn asked(state: &mut DesktopState, owner: &DesktopToolOwner) -> (Vec<String>, Vec<String>) {
    state.desktop_tools.requests = vec![DesktopToolRequest {
        id: 41,
        tool: DesktopTool::ScreenCopy,
        owner: owner.clone(),
    }];
    let layout = camera_consent_layout(state).expect("the program is asked");
    let (bright, dim): (Vec<_>, Vec<_>) = layout.lines.iter().partition(|line| line.bright);
    (
        bright.into_iter().map(|line| line.text.clone()).collect(),
        dim.into_iter().map(|line| line.text.clone()).collect(),
    )
}

#[test]
fn a_program_started_from_start_is_named_by_its_entry_and_its_title_stands_apart() {
    let mut state = fixture();
    let (launcher, context) = started_from_start(&mut state);
    assert_eq!(launcher, DESKTOP_ENTRY_APPLICATION_ID);
    let asker = owner(DESKTOP_ENTRY_APPLICATION_ID, context);
    with_titled_window(&mut state, &asker, "Settings");
    let (bright, dim) = asked(&mut state, &asker);
    assert!(bright.iter().any(|line| line == ENTRY_NAME), "{bright:?}");
    assert!(
        !bright.iter().any(|line| line.contains("Settings")),
        "{bright:?}"
    );
    assert!(
        dim.iter().any(|line| line == "Window title: Settings"),
        "{dim:?}"
    );
    assert!(!bright
        .iter()
        .chain(&dim)
        .any(|line| line.contains(DESKTOP_ENTRY_APPLICATION_ID)));

    // The screen-copy indicator names it the same way, and Stop still stops
    // that copier.
    state.desktop_tools.requests.clear();
    state.desktop_tools.copiers.push(ScreenCopier {
        id: 12,
        owner: asker.clone(),
    });
    synchronize_portal_indicators(&state);
    let rows = portal_indicator_rows(&state);
    assert!(
        rows.iter()
            .any(|row| row.label.contains("Fixture program 03")),
        "{:?}",
        rows.iter().map(|row| &row.label).collect::<Vec<_>>()
    );
    assert!(!rows
        .iter()
        .any(|row| row.label.contains(DESKTOP_ENTRY_APPLICATION_ID)));
    let targets = portal_share_targets(&state);
    assert_eq!(
        stop_portal_share_target(&mut state, &targets[0]),
        DesktopAction::StopScreenCopy { copier: 12 }
    );

    // Once the launch has ended its record is gone, and the generic launch
    // is an unknown application; its title still stands only as the title.
    launch_exited(&mut state, context);
    assert!(!generation_state(&state)
        .launches
        .entry_ids
        .contains_key(&context));
    let (bright, dim) = asked(&mut state, &asker);
    assert!(
        bright.iter().any(|line| line == "Unknown application"),
        "{bright:?}"
    );
    assert!(!bright.iter().any(|line| line.contains("Settings")));
    assert!(dim.iter().any(|line| line == "Window title: Settings"));
}

#[test]
fn a_file_opener_launch_is_an_unknown_application_titled_apart() {
    let mut state = fixture();
    let asker = owner(FILE_OPENER_APPLICATION_ID, 0);
    with_titled_window(&mut state, &asker, "Firefox");
    let (bright, dim) = asked(&mut state, &asker);
    assert!(
        bright.iter().any(|line| line == "Unknown application"),
        "{bright:?}"
    );
    assert!(
        !bright.iter().any(|line| line.contains("Firefox")),
        "{bright:?}"
    );
    assert!(
        dim.iter().any(|line| line == "Window title: Firefox"),
        "{dim:?}"
    );
}

#[test]
fn every_route_that_carries_an_entry_is_named_by_it() {
    for launcher in [
        DESKTOP_ENTRY_NATIVE_PAYLOAD_APPLICATION_ID,
        DESKTOP_ENTRY_DBUS_OPEN_APPLICATION_ID,
        SEEDTERM_APPLICATION_ID,
    ] {
        let mut state = fixture();
        let context = started_under(&mut state, launcher);
        let asker = owner(launcher, context);
        let (bright, dim) = asked(&mut state, &asker);
        assert!(
            bright.iter().any(|line| line == ENTRY_NAME),
            "{launcher}: {bright:?}"
        );
        assert!(
            !bright
                .iter()
                .chain(&dim)
                .any(|line| line.contains(launcher)),
            "{launcher}: {bright:?} {dim:?}"
        );
    }
}

#[test]
fn a_window_title_s_hidden_characters_are_shown() {
    let mut state = fixture();
    let (_, context) = started_from_start(&mut state);
    let asker = owner(DESKTOP_ENTRY_APPLICATION_ID, context);
    with_titled_window(&mut state, &asker, "abc\u{202e}def");
    let (_, dim) = asked(&mut state, &asker);
    assert!(
        dim.iter()
            .any(|line| line.starts_with("Window title:") && line.contains("\\u{202e}")),
        "{dim:?}"
    );
}

#[test]
fn the_launch_entry_record_is_bounded_and_validated() {
    let mut state = fixture();
    let mut contexts = Vec::new();
    for _ in 0..=MAX_LAUNCH_ENTRIES {
        contexts.push(started_under(
            &mut state,
            DESKTOP_ENTRY_NATIVE_PAYLOAD_APPLICATION_ID,
        ));
    }
    let entries = &generation_state(&state).launches.entry_ids;
    assert_eq!(entries.len(), MAX_LAUNCH_ENTRIES);
    assert!(!entries.contains_key(&contexts[0]));
    assert!(entries.contains_key(&contexts[MAX_LAUNCH_ENTRIES]));
    assert!(validate_private_state(&state).is_ok());

    // A state written without the record reads as an empty one.
    let mut value = serde_json::to_value(&generation_state(&state).launches).unwrap();
    value.as_object_mut().unwrap().remove("entry_ids");
    let read: LaunchPlaceholders = serde_json::from_value(value).unwrap();
    assert!(read.entry_ids.is_empty());

    for (context, id) in [(0, ENTRY.to_owned()), (5, "bad\u{7}id".to_owned())] {
        let mut refused = fixture();
        update_generation_state(&mut refused, |generation| {
            generation.launches.entry_ids.insert(context, id.clone());
        });
        assert!(validate_private_state(&refused).is_err());
    }
}
