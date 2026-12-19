//! The authenticated desktop_access service. Keep action discovery and
//! selection here. The broker owns the connection and each live provider.
use super::*;
use seeddesk_ui::app_calls::Request;
use serde_json::{json, Value};

#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub(super) struct InputState {
    locked: bool,
    dictating: bool,
    muted: bool,
}

impl InputState {
    fn available(self) -> bool {
        !self.locked && !self.muted && !self.dictating
    }

    fn current(state: &DesktopState) -> Self {
        let g = generation_state(state);
        Self {
            locked: g.locked() || !state.power.session_active || state.power.lock_required,
            dictating: g.dictation.session.is_some(),
            muted: crate::sound::default_input().muted == Some(true),
        }
    }

    fn message(self) -> Vec<u8> {
        json!({"version":1,"input":self}).to_string().into_bytes()
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub(super) struct Watches {
    requests: Vec<u64>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    arrivals: Vec<(u64, u64)>,
    last: InputState,
}

impl Watches {
    pub(super) fn waiting_for_window(&self) -> bool {
        !self.arrivals.is_empty()
    }
}

// Only the window that consumed this launch is eligible. Later windows
// inherit the same context, even after the original window has closed.
fn launch_target(state: &DesktopState, launch: u64) -> Option<u64> {
    let mut matches = state.windows.iter().filter(|w| {
        launch != 0
            && w.launch_context == launch
            && w.arrival == WindowArrival::Launched
            && w.mapped
    });
    let first = matches.next()?;
    matches.next().is_none().then_some(first.id)
}

fn arrival(state: &DesktopState, launch: u64, input: InputState) -> Option<Vec<u8>> {
    let target = launch_target(state, launch);
    let available = input.available();
    let launches = &generation_state(state).launches;
    if available
        && target.is_none()
        && (launches.service_launches.contains_key(&launch)
            || launches.waiting.iter().any(|w| w.context == launch))
    {
        return None;
    }
    Some(
        json!({"version":1,"window":target.filter(|_| available),"launch":launch})
            .to_string()
            .into_bytes(),
    )
}

pub(super) fn settle(state: &mut DesktopState) -> DesktopAction {
    let g = generation_state(state);
    let watches = &g.desktop_watches;
    if watches.requests.is_empty() && watches.arrivals.is_empty() {
        return DesktopAction::None;
    }
    let input = InputState::current(state);
    let mut events = Vec::new();
    if input != watches.last {
        update_generation_state(state, |g| g.desktop_watches.last = input);
        events.extend(watches.requests.iter().map(|&request| {
            DesktopAction::SendDesktopServiceEvent {
                request,
                body: input.message(),
            }
        }));
    }
    for &(request, launch) in &watches.arrivals {
        if let Some(body) = arrival(state, launch, input) {
            events.push(DesktopAction::SendDesktopServiceEvent { request, body });
            closed(state, request);
        }
    }
    desktop_actions(events)
}

pub(super) fn restore(state: &DesktopState, request: u64) -> DesktopAction {
    if let Some(&(_, launch)) = generation_state(state)
        .desktop_watches
        .arrivals
        .iter()
        .find(|(id, _)| *id == request)
    {
        return DesktopAction::EstablishDesktopServiceSubscription {
            request,
            body: arrival(state, launch, InputState::current(state))
                .unwrap_or_else(|| br#"{"version":1,"waiting":true}"#.to_vec()),
        };
    }
    if generation_state(state)
        .desktop_watches
        .requests
        .contains(&request)
    {
        DesktopAction::EstablishDesktopServiceSubscription {
            request,
            body: InputState::current(state).message(),
        }
    } else {
        DesktopAction::None
    }
}

pub(super) fn closed(state: &mut DesktopState, request: u64) -> DesktopAction {
    let g = generation_state(state);
    if g.desktop_watches.requests.contains(&request)
        || g.desktop_watches
            .arrivals
            .iter()
            .any(|(id, _)| *id == request)
    {
        update_generation_state(state, |g| {
            g.desktop_watches.requests.retain(|id| *id != request);
            g.desktop_watches.arrivals.retain(|(id, _)| *id != request);
        });
    }
    DesktopAction::None
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Call {
    service: String,
    version: u32,
    operation: String,
    #[serde(default)]
    require_input: bool,
    #[serde(default)]
    window: Option<u64>,
    #[serde(default)]
    desired: Option<bool>,
    #[serde(default)]
    launch: Option<u64>,
    #[serde(default)]
    id: String,
    #[serde(default)]
    folder: String,
    #[serde(default)]
    invoke: Option<Request>,
    #[serde(default)]
    files: Vec<seeddesk_core::window_access::AppCallFile>,
    #[serde(default)]
    offset: usize,
}

fn page(request: u64, offset: usize, rows: impl Iterator<Item = Value>) -> DesktopAction {
    let mut items = Vec::new();
    let mut size = 0;
    let mut next = None;
    for row in rows.skip(offset) {
        size += row.to_string().len() + 1;
        if size > 60 * 1024 || items.len() == 128 {
            if items.is_empty() {
                return desktop_actions::refused(request, "An item is too large to list.");
            }
            next = Some(offset + items.len());
            break;
        }
        items.push(row);
    }
    json_service_reply(request, json!({"version":1,"items":items,"next":next}))
}

// Removed by register_application_launches before the launch leaves the
// generation. Only that point knows the assigned launch context.
pub(super) const REPLY: &str = "desktop_access_reply";

// The active interface language need not be the language of a command.
// Keep titles distinct from search keywords. A match for "performance"
// can suggest a program without naming it as the target of a command.
fn application_row(app: &CatalogApplication) -> Value {
    let mut aliases = BTreeSet::new();
    let mut budget = 8192usize;
    let mut titles = BTreeSet::new();
    let names = std::iter::once(&app.title).chain(
        app.locales
            .values()
            .filter_map(|locale| locale.title.as_ref()),
    );
    let keywords = app
        .keywords
        .iter()
        .chain(app.locales.values().flat_map(|locale| &locale.keywords));
    for (word, title) in names.map(|s| (s, true)).chain(keywords.map(|s| (s, false))) {
        if word.len() < budget && aliases.insert(word.as_str()) {
            budget -= word.len() + 1;
            if title {
                titles.insert(word.as_str());
            }
        }
    }
    json!({"id":format!("app:{}",app.id),"name":catalog_title(app),"titles":titles,"aliases":aliases})
}

// Only construct a File Explorer launch. Never load an app-provided path
// on the compositor thread or pass its contents back to the program.
fn app_folder(home: &Path, caller: &str, relative: &str) -> Option<Vec<u8>> {
    let apps = catalog_applications();
    let app = apps.iter().find(|app| app.id == caller)?;
    let repository = app.repository.as_deref()?;
    let simple = |part: &str| !matches!(part, "" | "." | "..") && !part.contains(['/', '\0']);
    if !simple(repository) || !simple(caller) || !relative.split('/').all(simple) {
        return None;
    }
    let path = home
        .join(".local/share/seeddesk/app-data")
        .join(repository)
        .join(caller)
        .join(relative);
    let bytes = path.as_os_str().as_bytes();
    valid_absolute_launch_path(bytes).then(|| bytes.to_vec())
}

pub(super) fn handle(
    state: &mut DesktopState,
    request: u64,
    source: DesktopServiceRequestSource,
    caller: &str,
    body: &[u8],
    descriptor: bool,
) -> DesktopAction {
    let no = |reason: &str| desktop_actions::refused(request, reason);
    let DesktopServiceRequestSource::DesktopAccess { inspect, control } = source else {
        return no("Only an app with desktop permissions can use this service.");
    };
    let Some(call) = serde_json::from_slice::<Call>(body).ok().filter(|c| {
        c.service == "desktop_access"
            && c.version == 1
            && descriptor != c.files.is_empty()
            && (!descriptor
                || (c.operation == "invoke"
                    && matches!(c.invoke, Some(Request::Function { .. }))
                    && c.files.len() <= seeddesk_ui::app_calls::MAX_CALL_FILES))
    }) else {
        return no("This desktop request is invalid.");
    };
    let read = match call.operation.as_str() {
        "watch" | "await_launch" | "windows" | "actions" | "applications" => true,
        "invoke" => matches!(call.invoke, Some(Request::Describe)),
        "run" | "launch" | "focus" | "close" | "open_app_folder" => false,
        _ => return no("This operation is unknown."),
    };
    let allowed = if read { inspect } else { control };
    if !allowed {
        return no("The app lacks permission for this operation.");
    }
    if call.operation == "watch" {
        if generation_state(state).desktop_watches.requests.len() >= 32 {
            return no("Too many apps are watching the desktop.");
        }
        update_generation_state(state, |g| g.desktop_watches.requests.push(request));
        return restore(state, request);
    }
    if generation_state(state).locked()
        || !state.power.session_active
        || state.power.lock_required
        || (!read && blocked(state))
    {
        return no("The desktop is locked or waiting for an answer.");
    }
    if !read && call.require_input && !InputState::current(state).available() {
        return no("Voice input is no longer available.");
    }
    if let Some(id) = call.window {
        if !state.windows.iter().any(|w| {
            w.id == id
                && w.mapped
                && call
                    .launch
                    .is_none_or(|launch| launch_target(state, launch) == Some(id))
        }) {
            return no("That window has closed.");
        }
    }
    let mut action = match call.operation.as_str() {
        "await_launch" => {
            let Some(launch) = call.launch.filter(|id| *id != 0) else {
                return no("Choose a launch.");
            };
            if generation_state(state).desktop_watches.arrivals.len() >= 32 {
                return no("Too many pending launches.");
            }
            if let Some(body) = arrival(state, launch, InputState::current(state)) {
                return DesktopAction::AnswerDesktopServiceRequest { request, body };
            }
            update_generation_state(state, |g| {
                g.desktop_watches.arrivals.push((request, launch))
            });
            return restore(state, request);
        }
        "windows" => {
            let windows = state.windows.iter().filter(|w| w.mapped).map(|w| {
                json!({
                    "window": w.id,
                    "title": w.title,
                    "app": w.application_id,
                    "client": w.client_app_id,
                    "launch": w.launch_context,
                    "launched": w.arrival == WindowArrival::Launched,
                    "maximized": window_is_maximized(state, w.id),
                    "fullscreen": w.presentation.fullscreen,
                    "focused": Some(w.id) == state.focused_window
                })
            });
            return page(request, call.offset, windows);
        }
        "open_app_folder" => {
            let Some(path) = session_home().and_then(|home| app_folder(home, caller, &call.folder))
            else {
                return no("Choose a folder in this application's own home.");
            };
            return open_directory_from_service(state, request, path);
        }
        "applications" => {
            let native = catalog_applications();
            let entries = program::applications();
            let apps = native
                .iter()
                .filter(|a| !a.unlisted && !a.noninteractive)
                .map(application_row);
            let installed = entries
                .iter()
                .map(|a| json!({"id": format!("entry:{}", a.desktop_id), "name": a.name}));
            return page(request, call.offset, apps.chain(installed));
        }
        "actions" => {
            let actions = catalogue(state).into_iter().map(|a| {
                let mut row = json!({"id": a.id, "name": a.name, "place": a.place});
                use DesktopCommand::*;
                row["needs_window"] = json!(matches!(
                    a.command,
                    Minimize
                        | Maximize
                        | Fullscreen
                        | CloseWindow
                        | Arrange(_)
                        | CarryToDisplay(_)
                        | SwapDirection(_)
                        | Resize
                        | Float
                        | ScratchpadSend
                        | TabGroup
                        | StepTab { .. }
                        | MoveToDesktop(_)
                        | TakeToDesktop { .. }
                ));
                let app = match a.command {
                    DesktopCommand::Terminal => Some(SEEDTERM_APPLICATION_ID),
                    DesktopCommand::Files => Some(FILE_EXPLORER_APPLICATION_ID),
                    DesktopCommand::TaskManager => Some(TASK_MANAGER_APPLICATION_ID),
                    DesktopCommand::Mutator => Some(MUTATOR_APPLICATION_ID),
                    _ => None,
                };
                if let Some(id) = app {
                    row["launch_app"] = json!(format!("app:{id}"));
                }
                row
            });
            return page(request, call.offset, actions);
        }
        "invoke" => {
            let (Some(window), Some(invoke)) = (call.window, call.invoke) else {
                return no("Choose a window and call.");
            };
            if let Err(reason) = invoke.validate() {
                return no(&reason);
            }
            return DesktopAction::InvokeWindow {
                request,
                window,
                body: if descriptor {
                    serde_json::to_vec(&(invoke, call.files))
                } else {
                    serde_json::to_vec(&invoke)
                }
                .expect("validated call"),
            };
        }
        "focus" => {
            let Some(window) = call.window else {
                return no("Choose a window.");
            };
            reach_window_desktop(state, window);
            reach_window(state, window);
            if state.focused_window != Some(window) {
                return no("That window cannot take focus.");
            }
            DesktopAction::None
        }
        "close" => {
            let Some(window) = call.window else {
                return no("Choose a window.");
            };
            DesktopAction::RequestWindow {
                window,
                request: WindowRequest::Close,
            }
        }
        "run" => {
            let Some(item) = catalogue_action(state, &call.id) else {
                return no("That action is unavailable.");
            };
            if let Some(window) = call.window {
                if state.focused_window != Some(window) || window_to_close(state) != Some(window) {
                    return no("Focus changed. Check which window to use.");
                }
            }
            if let Some(desired) = call.desired {
                let Some(window) = call.window else {
                    return no("Choose a window.");
                };
                let current = match item.command {
                    DesktopCommand::Maximize => window_is_maximized(state, window),
                    DesktopCommand::Fullscreen => state
                        .windows
                        .iter()
                        .any(|w| w.id == window && w.presentation.fullscreen),
                    _ => return no("This action has no target state."),
                };
                if current == desired {
                    return json_service_reply(request, json!({"version":1,"result":"unchanged"}));
                }
            }
            run_desktop_command(state, item.command, None)
        }
        "launch" => {
            let Some((_, output)) = pointer_or_first_output(state) else {
                return no("No display is available.");
            };
            let launch = if let Some(id) = call.id.strip_prefix("app:") {
                if !catalog_applications()
                    .iter()
                    .any(|a| a.id == id && !a.noninteractive && !a.unlisted)
                {
                    return no("That app is unavailable.");
                }
                launch_catalog_under_pointer(state, id)
            } else if let Some(id) = call.id.strip_prefix("entry:") {
                let entries = program::applications();
                let Some(entry) = entries.iter().find(|a| a.desktop_id == id) else {
                    return no("That program is unavailable.");
                };
                launch_desktop_entry(state, entry, output)
            } else {
                return no("Choose a listed program.");
            };
            if launch == DesktopAction::None {
                return no("The program could not be started.");
            }
            launch
        }
        _ => return no("This operation is unknown."),
    };
    if let DesktopAction::LaunchApplication {
        service_context, ..
    } = &mut action
    {
        service_context.insert(REPLY.to_owned(), request.to_string());
        return action;
    }
    desktop_actions([
        action,
        json_service_reply(request, json!({"version":1,"result":"dispatched"})),
    ])
}

#[cfg(test)]
mod tests {
    use super::super::tests::{catalog_app, hold_catalog};
    use super::*;

    fn handle(
        state: &mut DesktopState,
        request: u64,
        source: DesktopServiceRequestSource,
        body: &[u8],
        descriptor: bool,
    ) -> DesktopAction {
        super::handle(state, request, source, "test-caller", body, descriptor)
    }
    #[test]
    fn desktop_grants_separate_discovery_from_execution_and_reject_stale_targets() {
        let mut state = super::super::portal_test_support::active_desk_state();
        let reader = DesktopServiceRequestSource::DesktopAccess {
            inspect: true,
            control: false,
        };
        let writer = DesktopServiceRequestSource::DesktopAccess {
            inspect: false,
            control: true,
        };
        let mut ask = |source, op: &str| {
            let body = json!({"service":"desktop_access","version":1,"operation":op}).to_string();
            let DesktopAction::AnswerDesktopServiceRequest { body, .. } =
                handle(&mut state, 5, source, body.as_bytes(), false)
            else {
                panic!("expected reply")
            };
            serde_json::from_slice::<Value>(&body).unwrap()
        };
        assert!(ask(reader, "windows")["items"].is_array());
        assert_eq!(ask(writer, "windows")["result"], "refused");
        assert_eq!(
            ask(reader, "run")["reason"],
            "The app lacks permission for this operation."
        );
        assert_eq!(
            ask(DesktopServiceRequestSource::Application, "windows")["result"],
            "refused"
        );
        let body=br#"{"service":"desktop_access","version":1,"operation":"close","window":9223372036854775807}"#;
        let DesktopAction::AnswerDesktopServiceRequest { body, .. } =
            handle(&mut state, 6, writer, body, false)
        else {
            panic!("stale target")
        };
        assert_eq!(
            serde_json::from_slice::<Value>(&body).unwrap()["reason"],
            "That window has closed."
        );

        let window = state.windows[0].id;
        state.windows[0].launch_context = 99;
        state.windows[0].arrival = WindowArrival::Launched;
        let send = |state: &mut DesktopState, source, mut packet: Value| {
            packet["service"] = json!("desktop_access");
            packet["version"] = json!(1);
            handle(state, 7, source, packet.to_string().as_bytes(), false)
        };
        let rejected = |action| {
            matches!(action,DesktopAction::AnswerDesktopServiceRequest{body,..}
            if serde_json::from_slice::<Value>(&body).unwrap()["result"]=="refused")
        };
        {
            let mut app = catalog_app("test-caller", 640, 480);
            app.repository = Some("examples".into());
            app.title = "Workbench".into();
            app.locales.entry("de".into()).or_default().title = Some("Werkstatt".into());
            app.locales
                .entry("de".into())
                .or_default()
                .keywords
                .push("Werkbank".into());
            let mut explorer = catalog_app(FILE_EXPLORER_APPLICATION_ID, 800, 600);
            explorer.open_path = true;
            let _catalog = hold_catalog(vec![app, explorer]);
            let row = application_row(&catalog_applications()[0]);
            let aliases = row["aliases"].as_array().unwrap();
            assert!(aliases.contains(&json!("Werkbank")) && aliases.contains(&json!("Workbench")));
            assert!(aliases.contains(&json!("Werkstatt")));
            assert_eq!(row["titles"], json!(["Werkstatt", "Workbench"]));
            let home = Path::new("/home/test");
            let folder = "Sessions/one";
            let packet = json!({"operation":"open_app_folder","folder":folder});
            assert!(rejected(send(&mut state, reader, packet)));
            for invalid in [
                "",
                "/etc",
                "../other",
                "one/../two",
                ".",
                "one//two",
                "bad\0name",
            ] {
                assert!(app_folder(home, "test-caller", invalid).is_none());
            }
            assert!(app_folder(home, "unknown", folder).is_none());
            let path = app_folder(home, "test-caller", folder).unwrap();
            assert_eq!(
                path,
                b"/home/test/.local/share/seeddesk/app-data/examples/test-caller/Sessions/one"
            );
            let action = open_directory_from_service(&state, 7, path.clone());
            assert!(
                matches!(action, DesktopAction::Batch {ref actions} if actions.iter().any(|a| matches!(a,
                DesktopAction::LaunchApplication{application_id,parameters,..} if application_id==FILE_EXPLORER_APPLICATION_ID && parameters.get(REPOSITORY_APP_OPEN_PATH_PARAMETER)==Some(&path))))
            );
        }
        let describe = json!({"operation":"invoke","window":window,"invoke":{"call":"describe"}});
        assert!(rejected(send(&mut state, writer, describe.clone())));
        assert!(matches!(
            send(&mut state, reader, describe),
            DesktopAction::InvokeWindow { .. }
        ));
        for call in [
            json!({"call":"press","control":"button","revision":"now"}),
            json!({"call":"function","function":"save","arguments":{"name":"note"}}),
            json!({"call":"command","command":14}),
        ] {
            let packet = json!({"operation":"invoke","window":window,"invoke":call});
            assert!(rejected(send(&mut state, reader, packet.clone())));
            let DesktopAction::InvokeWindow { body, .. } = send(&mut state, writer, packet) else {
                panic!("expected a provider call")
            };
            assert_eq!(serde_json::from_slice::<Value>(&body).unwrap(), call);
        }
        let packet=json!({"service":"desktop_access","version":1,"operation":"invoke","window":window,
            "invoke":{"call":"function","function":"import_file","arguments":{"file":0}},"files":[{"name":"film.mp4","size":3}]}).to_string();
        assert!(rejected(handle(
            &mut state,
            6,
            writer,
            packet.as_bytes(),
            false
        )));
        assert!(rejected(handle(
            &mut state,
            6,
            reader,
            packet.as_bytes(),
            true
        )));
        let DesktopAction::InvokeWindow { body, .. } =
            handle(&mut state, 6, writer, packet.as_bytes(), true)
        else {
            panic!("authorized file call")
        };
        let (function, files): (Request, Vec<seeddesk_core::window_access::AppCallFile>) =
            serde_json::from_slice(&body).unwrap();
        assert!(matches!(function, Request::Function { .. }));
        assert_eq!(files[0].name, "film.mp4");
        let close = |launch| json!({"operation":"close","window":window,"launch":launch});
        for input in [
            InputState {
                muted: true,
                ..InputState::default()
            },
            InputState {
                dictating: true,
                ..InputState::default()
            },
            InputState {
                locked: true,
                ..InputState::default()
            },
        ] {
            let reply = arrival(&state, 99, input).unwrap();
            assert!(serde_json::from_slice::<Value>(&reply).unwrap()["window"].is_null());
        }
        // Dictation can start between arrival and the guarded command,
        // before a watch notification reaches the client.
        use super::super::dictation::{DictationPhase, DictationSession};
        use seeddesk_core::desktop_protocol::{KeyInputLease, KeyInputTarget};
        update_generation_state(&mut state, |g| {
            g.dictation.session = Some(DictationSession {
                id: 1,
                lease: KeyInputLease {
                    target: KeyInputTarget::Window {
                        window,
                        client_connection: 12,
                    },
                    epoch: 4,
                    keyboard_epoch: 5,
                },
                phase: DictationPhase::Writing,
                limit_reached: false,
            });
        });
        let mut guarded = close(99);
        guarded["require_input"] = json!(true);
        assert!(rejected(send(&mut state, writer, guarded.clone())));
        assert!(matches!(
            send(&mut state, writer, close(99)),
            DesktopAction::Batch { .. }
        ));
        update_generation_state(&mut state, |g| g.dictation.session = None);
        assert!(matches!(
            send(&mut state, writer, guarded),
            DesktopAction::Batch { .. }
        ));
        assert!(rejected(send(&mut state, writer, close(98))));
        assert!(matches!(
            send(&mut state, writer, close(99)),
            DesktopAction::Batch { .. }
        ));
        state.windows[0].arrival = WindowArrival::Opened;
        assert!(rejected(send(&mut state, writer, close(99))));
        state.windows[0].arrival = WindowArrival::Launched;
        let mut later = state.windows[0].clone();
        later.id += 1;
        later.arrival = WindowArrival::Opened;
        state.windows.push(later);
        assert_eq!(launch_target(&state, 99), Some(window));
        state.windows[0].mapped = false;
        assert_eq!(launch_target(&state, 99), None);
        state.windows[0].mapped = true;
        state.focused_window = Some(window);
        let desired = window_is_maximized(&state, window);
        let unchanged = send(
            &mut state,
            writer,
            json!({"operation":"run","id":"maximize","desired":desired,"window":window}),
        );
        assert!(
            matches!(unchanged,DesktopAction::AnswerDesktopServiceRequest{body,..}
            if serde_json::from_slice::<Value>(&body).unwrap()["result"]=="unchanged")
        );
        state.windows[0].mapped = false;
        // Move focus away before the launch maps. The visible frame can
        // disappear, but the subscription must keep its original context.
        let mut action = launch_application(
            "editor",
            state.windows[0].rectangle,
            LaunchSize::Desktop,
            BTreeMap::new(),
        );
        let DesktopAction::LaunchApplication {
            service_context, ..
        } = &mut action
        else {
            panic!("launch")
        };
        service_context.insert(REPLY.to_owned(), "12".into());
        register_application_launches(&mut state, &mut action);
        let context = *generation_state(&state)
            .launches
            .service_launches
            .keys()
            .next()
            .unwrap();
        state.windows[0].launch_context = context;
        state.focused_window = Some(state.windows[1].id);
        settle_launches(&mut state);
        assert!(generation_state(&state).launches.waiting.is_empty());
        let packet = json!({"service":"desktop_access","version":1,"operation":"await_launch","launch":context}).to_string();
        let wait = packet.as_bytes();
        assert!(matches!(
            handle(&mut state, 8, reader, wait, false),
            DesktopAction::EstablishDesktopServiceSubscription { .. }
        ));
        assert_eq!(settle(&mut state), DesktopAction::None);
        state.windows[0].mapped = true;
        assert!(
            matches!(settle(&mut state),DesktopAction::SendDesktopServiceEvent{request:8,body}
            if serde_json::from_slice::<Value>(&body).unwrap()["window"]==window)
        );
        assert_eq!(settle(&mut state), DesktopAction::None);
        state.windows[0].mapped = false;
        handle(&mut state, 8, reader, wait, false);
        closed(&mut state, 8);
        handle(&mut state, 9, reader, wait, false);
        super::super::launch_placeholders::advance_launches(
            &mut state,
            super::super::launch_placeholders::LAUNCH_PLACEHOLDER_PATIENCE_MICROS + 1,
        );
        assert!(
            matches!(settle(&mut state),DesktopAction::SendDesktopServiceEvent{request:9,body}
            if serde_json::from_slice::<Value>(&body).unwrap()["window"].is_null())
        );
        assert!(!generation_state(&state)
            .desktop_watches
            .waiting_for_window());
        state.windows[0].mapped = true;
        assert_eq!(settle(&mut state), DesktopAction::None);
        assert!(matches!(
            send(&mut state, reader, json!({"operation":"watch"})),
            DesktopAction::EstablishDesktopServiceSubscription { .. }
        ));
        state.power.lock_required = true;
        assert!(rejected(send(&mut state, writer, close(99))));
        let DesktopAction::SendDesktopServiceEvent { body, .. } = settle(&mut state) else {
            panic!("expected lock signal")
        };
        assert_eq!(
            serde_json::from_slice::<Value>(&body).unwrap()["input"]["locked"],
            true
        );
        closed(&mut state, 7);
        assert_eq!(restore(&state, 7), DesktopAction::None);
    }
}
