//! Tests Gate Runner Servers in Settings and Test Jobs overview against synthetic state under the
//! sealed test's XDG dirs, a mock Unix-socket service, and a synthetic pool file.

use super::*;
use crate::frontend::headless::HeadlessMutator;
use crate::gate_runners::{self, Locations};
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::{UnixListener, UnixStream};

fn locations(window: &HeadlessMutator) -> Locations {
    Locations::of_this_user(&window.mutator.chat_store.shared_state_directory)
        .expect("a sealed test has a home")
}

fn open_focused_window() -> (HeadlessMutator, Locations) {
    let mut window = HeadlessMutator::open();
    window.focus();
    let locations = locations(&window);
    (window, locations)
}

fn serve_machines(
    locations: &Locations,
    machines: impl IntoIterator<Item = (&'static str, serde_json::Value)>,
) -> Service {
    Service::serve(
        &locations.socket,
        machines
            .into_iter()
            .map(|(alias, machine)| (alias.to_owned(), machine))
            .collect(),
    )
}

fn publish(path: &Path, value: &serde_json::Value) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    seeddesk_atomic_file::write(path, value.to_string()).unwrap();
}

fn list(locations: &Locations, servers: serde_json::Value) {
    publish(
        &locations.list,
        &serde_json::json!({ "schema": 1, "servers": servers }),
    );
}

/// The SDScheduler service as the window meets it: serves live machine status
/// on its Unix socket for each `{"command": "status"}` request, and quietly
/// accepts probe connections from `is_listening`.
struct Service {
    socket: PathBuf,
    machines: Arc<Mutex<BTreeMap<String, serde_json::Value>>>,
    stop: Arc<AtomicBool>,
    thread: Option<thread::JoinHandle<()>>,
}

impl Service {
    fn serve(socket: &Path, machines: BTreeMap<String, serde_json::Value>) -> Self {
        if let Some(parent) = socket.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        let _ = std::fs::remove_file(socket);
        let listener = UnixListener::bind(socket).unwrap();
        let machines = Arc::new(Mutex::new(machines));
        let serving = Arc::clone(&machines);
        let stop = Arc::new(AtomicBool::new(false));
        let stopping = Arc::clone(&stop);
        let thread = thread::spawn(move || {
            for stream in listener.incoming() {
                if stopping.load(Ordering::Acquire) {
                    return;
                }
                let Ok(mut stream) = stream else {
                    continue;
                };
                let mut line = String::new();
                if BufReader::new(&stream).read_line(&mut line).is_err() || line.trim().is_empty() {
                    continue;
                }
                let request: serde_json::Value = serde_json::from_str(&line).unwrap_or_default();
                assert_eq!(
                    request["command"].as_str(),
                    Some("status"),
                    "unexpected request {request}"
                );
                let machines: Vec<serde_json::Value> =
                    serving.lock().unwrap().values().cloned().collect();
                let answer = serde_json::json!({
                    "done": true,
                    "protocol_version": 1,
                    "slots": 4,
                    "draining": false,
                    "active": [],
                    "waiting": [],
                    "queues": {},
                    "runs": [],
                    "machines": machines,
                });
                let _ = stream.write_all(format!("{answer}\n").as_bytes());
            }
        });
        Self {
            socket: socket.to_owned(),
            machines,
            stop,
            thread: Some(thread),
        }
    }

    fn set_machine(&self, alias: &str, machine: serde_json::Value) {
        self.machines
            .lock()
            .unwrap()
            .insert(alias.to_owned(), machine);
    }
}

fn sds_machine(
    alias: &str,
    state: &str,
    vm_jobs: Option<bool>,
    login_url: Option<&str>,
    reason: Option<&str>,
) -> serde_json::Value {
    let mut object = serde_json::Map::new();
    object.insert("runner".to_owned(), serde_json::json!(alias));
    object.insert("running".to_owned(), serde_json::json!(0));
    object.insert("state".to_owned(), serde_json::json!(state));
    if let Some(vm) = vm_jobs {
        object.insert("vm_jobs".to_owned(), serde_json::json!(vm));
    }
    if let Some(url) = login_url {
        object.insert("login_url".to_owned(), serde_json::json!(url));
    }
    if let Some(why) = reason {
        object.insert("reason".to_owned(), serde_json::json!(why));
    }
    if matches!(state, "online" | "draining" | "disabled") {
        object.insert(
            "free".to_owned(),
            serde_json::json!({
                "cpu": 30.0,
                "cpuCount": 32,
                "ram": 64_u64 << 30,
                "swap": 0,
                "disks": {"/": 512_u64 << 30}
            }),
        );
    }
    serde_json::Value::Object(object)
}

impl Drop for Service {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        let _ = UnixStream::connect(&self.socket);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn open_servers(window: &mut HeadlessMutator) {
    window.mutator.select_settings();
    window.settle();
    let tabs = crate::settings_tabs_layout(
        window.mutator.sidebar_width,
        i32::try_from(window.mutator.width).unwrap(),
        window.mutator.content_top(),
    );
    window.click_area(tabs.servers);
    assert_eq!(window.mutator.settings.page, SettingsPage::Servers);
    window.mutator.finish_servers_read();
    window.draw();
}

fn reread(window: &mut HeadlessMutator) {
    window.mutator.refresh_servers_settings();
    window.mutator.poll_servers_settings();
    window.mutator.finish_servers_read();
    window.draw();
}

fn control(window: &HeadlessMutator, label: &str) -> Area {
    window
        .mutator
        .ring_controls()
        .into_iter()
        .find(|control| control.label == label)
        .unwrap_or_else(|| {
            panic!(
                "no control is called {label:?}: {:#?}",
                window
                    .mutator
                    .ring_controls()
                    .iter()
                    .map(|control| control.label.clone())
                    .collect::<Vec<_>>()
            )
        })
        .area
}

fn press(window: &mut HeadlessMutator, label: &str) {
    let area = control(window, label);
    window.click_area(area);
    window.settle_filesystem();
}

fn aliases(window: &HeadlessMutator) -> Vec<(String, bool, u8)> {
    window
        .mutator
        .settings
        .servers
        .rows()
        .iter()
        .map(|row| {
            (
                row.listed.alias.clone(),
                row.listed.enabled,
                row.listed.cpu_target_percent,
            )
        })
        .collect()
}

fn listed(locations: &Locations) -> serde_json::Value {
    serde_json::from_slice(&std::fs::read(&locations.list).unwrap()).unwrap()
}

#[test]
fn a_server_is_added_by_its_alias_turned_off_retargeted_and_removed_from_its_row() {
    seeddesk_test_seal::seal_test!();
    let (mut window, locations) = open_focused_window();
    open_servers(&mut window);
    assert_eq!(
        window.mutator.settings.servers.reading,
        Some(gate_runners::ServersReading {
            rows: Vec::new(),
            list_error: None,
        }),
        "nobody listed a server yet"
    );
    assert_eq!(window.mutator.last_render_error, None);
    window.keep_frame("no-servers");

    window.type_text("two words");
    window.press_key(Keysym::Return, None);
    window.settle_filesystem();
    assert!(
        window
            .mutator
            .settings
            .error
            .as_deref()
            .is_some_and(|error| error.contains("Enter one SSH host alias")),
        "{:?}",
        window.mutator.settings.error
    );
    assert_eq!(
        window.mutator.settings.servers.alias_editor.text(),
        "two words"
    );
    window.keep_frame("refused-alias");

    window
        .mutator
        .settings
        .servers
        .alias_editor
        .apply(TextFieldEdit::SelectAll);
    window.type_text("builder");
    window.press_key(Keysym::Return, None);
    window.settle_filesystem();
    assert_eq!(window.mutator.settings.error, None);
    assert_eq!(window.mutator.settings.servers.alias_editor.text(), "");
    window.type_text("spare");
    press(&mut window, "Add server");
    assert_eq!(
        aliases(&window),
        [
            ("builder".to_owned(), true, 100),
            ("spare".to_owned(), true, 100)
        ]
    );
    assert_eq!(
        listed(&locations)["servers"],
        serde_json::json!([
            {"alias": "builder", "directory": null, "enabled": true, "cpu_target_percent": 100},
            {"alias": "spare", "directory": null, "enabled": true, "cpu_target_percent": 100},
        ])
    );
    reread(&mut window);
    assert_eq!(
        aliases(&window).len(),
        2,
        "a reading keeps the rows the edit made"
    );
    window.keep_frame("two-servers");

    press(&mut window, "Disable builder");
    assert_eq!(listed(&locations)["servers"][0]["enabled"], false);
    assert_eq!(
        crate::server_state_line(&window.mutator.settings.servers.rows()[0]).0,
        "Disabled: it takes no new jobs"
    );
    press(&mut window, "Lower the CPU target of spare");
    press(&mut window, "Lower the CPU target of spare");
    assert_eq!(listed(&locations)["servers"][1]["cpu_target_percent"], 90);
    press(&mut window, "Raise the CPU target of spare");
    assert_eq!(
        aliases(&window),
        [
            ("builder".to_owned(), false, 100),
            ("spare".to_owned(), true, 95)
        ]
    );
    window.keep_frame("disabled-and-retargeted");
    press(&mut window, "Enable builder");
    assert_eq!(listed(&locations)["servers"][0]["enabled"], true);

    press(&mut window, "Remove spare");
    assert_eq!(aliases(&window), [("builder".to_owned(), true, 100)]);
    assert_eq!(
        listed(&locations)["servers"],
        serde_json::json!([
            {"alias": "builder", "directory": null, "enabled": true, "cpu_target_percent": 100},
        ])
    );
    window.keep_frame("one-server-left");

    // A list this window cannot read is shown as such and never written
    // over.
    publish(
        &locations.list,
        &serde_json::json!({"schema": 2, "servers": []}),
    );
    reread(&mut window);
    window.type_text("third");
    window.press_key(Keysym::Return, None);
    window.settle_filesystem();
    assert!(window
        .mutator
        .settings
        .error
        .as_deref()
        .is_some_and(|error| error.contains("another version of SeedDesk")));
    assert_eq!(listed(&locations)["schema"], 2);
    assert_eq!(window.mutator.last_render_error, None);
    window.keep_frame("unreadable-list");
}

/// The page's last caption says what jobs on a server reach. It is whole at
/// the window's default width in both languages, and the first row stands
/// below it.
#[test]
fn the_page_says_what_jobs_on_a_server_reach() {
    seeddesk_test_seal::seal_test!();
    use seeddesk_locale::{Language, Preferences};
    for (language, label, expected) in [
        (
            Language::English,
            "account-reach-en",
            "Jobs there reach the server's local services and network; \
             use an account with no desktop login.",
        ),
        (
            Language::German,
            "account-reach-de",
            "Aufträge erreichen dort die Dienste und das Netzwerk des Servers; \
             nutzen Sie ein Konto ohne Desktop-Anmeldung.",
        ),
    ] {
        let preferences = Preferences {
            language,
            ..Preferences::default()
        };
        seeddesk_locale::presentation::with_preferences(&preferences, || {
            let (mut window, locations) = open_focused_window();
            list(&locations, serde_json::json!([{"alias": "builder"}]));
            open_servers(&mut window);
            window.mutator.locale_changed();
            window.keep_frame(label);
            let text = crate::servers_captions()[2];
            assert_eq!(text, expected);
            let layout = window.mutator.servers_layout_now();
            let baseline = layout.caption_baselines()[2];
            let size = crate::themed_text(|typography| typography.settings.caption);
            assert_eq!(
                crate::fit_text_prefix(&window.mutator.font, text, layout.viewport.width, size),
                text,
                "the caption is cut"
            );
            // Its ink reaches as far as the whole line does.
            let band = Area {
                x: layout.viewport.x,
                y: baseline - size as i32,
                width: layout.viewport.width,
                height: size as i32,
            };
            let frame = window.window_frame();
            let page = frame
                .pixel(
                    u32::try_from(band.x + band.width - 1).unwrap(),
                    u32::try_from(band.y).unwrap(),
                )
                .0;
            let drawn = frame
                .bounds(Some(band), |color| color != page)
                .expect("the caption is drawn");
            let whole = crate::text_width(&window.mutator.font, text, size).ceil() as i32;
            assert!(
                drawn.x + drawn.width > layout.viewport.x + whole - size as i32,
                "{drawn:?} of {whole}"
            );
            assert!(layout.row(0).row.y > baseline);
        });
    }
}

/// Folder hands the shared page field to the row; Enter or Save stores it, relative paths are
/// refused keeping the field, Escape returns it to new-alias entry, and empty resets to default.
#[test]
fn a_servers_folder_is_chosen_and_returned_to_the_default_from_its_row() {
    seeddesk_test_seal::seal_test!();
    let (mut window, locations) = open_focused_window();
    list(
        &locations,
        serde_json::json!([{"alias": "builder", "future": "kept"}]),
    );
    open_servers(&mut window);
    window.type_text("half-typed");

    press(
        &mut window,
        "Change the folder SeedDesk uses on builder, now the default folder in the SSH user’s home",
    );
    assert_eq!(
        window.mutator.settings.servers.directory_edit.as_deref(),
        Some("builder")
    );
    let field = control(
        &window,
        "Folder SeedDesk uses on builder; leave empty for the default",
    );
    assert_eq!(field, window.mutator.servers_layout_now().path_field);
    window.keep_frame("folder-field");

    window.type_text("relative/path");
    window.press_key(Keysym::Return, None);
    window.settle_filesystem();
    assert!(
        window
            .mutator
            .settings
            .error
            .as_deref()
            .is_some_and(|error| error.contains("full path starting with /")),
        "{:?}",
        window.mutator.settings.error
    );
    assert_eq!(listed(&locations)["servers"][0].get("directory"), None);
    assert_eq!(
        window.mutator.settings.servers.directory_editor.text(),
        "relative/path",
        "the refused folder stays in the field to be corrected"
    );

    window
        .mutator
        .settings
        .servers
        .directory_editor
        .apply(TextFieldEdit::SelectAll);
    window.type_text("/srv/seeddesk");
    press(&mut window, "Save the folder for builder");
    assert_eq!(window.mutator.settings.error, None);
    assert_eq!(window.mutator.settings.servers.directory_edit, None);
    assert_eq!(
        window.mutator.settings.servers.alias_editor.text(),
        "half-typed",
        "the alias typed before keeps its field"
    );
    assert_eq!(
        listed(&locations)["servers"],
        serde_json::json!([{
            "alias": "builder",
            "directory": "/srv/seeddesk",
            "enabled": true,
            "cpu_target_percent": 100,
            "future": "kept",
        }])
    );
    reread(&mut window);
    assert_eq!(
        window.mutator.settings.servers.rows()[0]
            .listed
            .directory
            .as_deref(),
        Some("/srv/seeddesk")
    );
    assert_eq!(window.mutator.last_render_error, None);
    window.keep_frame("folder-chosen");

    press(
        &mut window,
        "Change the folder SeedDesk uses on builder, now /srv/seeddesk",
    );
    assert_eq!(
        window.mutator.settings.servers.directory_editor.text(),
        "/srv/seeddesk"
    );
    window.type_text("/elsewhere");
    window.press_key(Keysym::Escape, None);
    window.settle_filesystem();
    assert_eq!(window.mutator.settings.servers.directory_edit, None);
    assert_eq!(
        listed(&locations)["servers"][0]["directory"],
        "/srv/seeddesk"
    );

    press(
        &mut window,
        "Change the folder SeedDesk uses on builder, now /srv/seeddesk",
    );
    window
        .mutator
        .settings
        .servers
        .directory_editor
        .apply(TextFieldEdit::SelectAll);
    window.press_key(Keysym::BackSpace, None);
    window.press_key(Keysym::Return, None);
    window.settle_filesystem();
    assert_eq!(window.mutator.settings.error, None);
    assert_eq!(
        listed(&locations)["servers"][0]["directory"],
        serde_json::Value::Null
    );
}

#[test]
fn every_server_state_reads_in_plain_words_with_its_progress_and_root_command() {
    seeddesk_test_seal::seal_test!();
    let (mut window, locations) = open_focused_window();
    let servers = ["login", "ready", "draining", "unreachable", "new", "off"];
    list(
        &locations,
        serde_json::Value::Array(
            servers
                .iter()
                .map(|alias| {
                    serde_json::json!({"alias": alias, "directory": null,
                                       "enabled": *alias != "off", "cpu_target_percent": 100})
                })
                .collect(),
        ),
    );

    // Before SDScheduler runs, no server can be checked, and the page says so
    // plainly instead of leaking raw socket error text.
    open_servers(&mut window);
    let rows = window.mutator.settings.servers.rows().to_vec();
    assert_eq!(rows.len(), servers.len());
    assert_eq!(
        crate::server_problem_lines(&rows[0]),
        ["Nothing can check it now: the scheduler service is not running."]
    );
    window.keep_frame("service-not-running");

    let command = "ssh login true";
    let _service = serve_machines(
        &locations,
        [
            (
                "login",
                sds_machine(
                    "login",
                    "offline",
                    None,
                    Some("https://login.tailscale.com/a/abc"),
                    None,
                ),
            ),
            (
                "ready",
                sds_machine("ready", "online", Some(true), None, None),
            ),
            (
                "draining",
                sds_machine("draining", "draining", Some(false), None, None),
            ),
            (
                "unreachable",
                sds_machine(
                    "unreachable",
                    "offline",
                    None,
                    None,
                    Some("Non-interactive SSH failed. Check that `ssh unreachable true` works without a password."),
                ),
            ),
            (
                "off",
                sds_machine("off", "disabled", Some(false), None, None),
            ),
        ],
    );
    reread(&mut window);
    let rows = window.mutator.settings.servers.rows().to_vec();
    let state = |alias: &str| {
        let row = rows.iter().find(|row| row.listed.alias == alias).unwrap();
        (
            crate::server_state_line(row),
            crate::server_detail_line(row),
            crate::server_problem_lines(row),
        )
    };
    use crate::Tone::{Attention, Good, Problem, Quiet, Working};
    for (alias, words, tone) in [
        ("login", "Needs SSH login", Attention),
        ("ready", "Ready to run Test Jobs", Good),
        ("draining", "Ready to run Test Jobs", Good),
        ("unreachable", "Cannot be reached over SSH", Problem),
        ("new", "Not checked yet", Working),
        ("off", "Disabled: it takes no new jobs", Quiet),
    ] {
        assert_eq!(state(alias).0, (words.to_owned(), tone), "{alias}");
    }
    assert!(
        state("login").1.starts_with(
            "The server's Tailscale SSH waits for you to log in through a browser: run the \
             command below once in your own terminal and open the link it prints; SeedDesk then \
             checks the server again by itself · checked at "
        ),
        "{}",
        state("login").1
    );
    assert!(state("ready")
        .1
        .starts_with("32 CPUs · 64 GiB memory · 512 GiB free · takes VM jobs too · checked at "));
    assert_eq!(
        state("new").1,
        "SeedDesk starts checking a new server within a few seconds."
    );
    assert!(state("off").1.starts_with(
        "Last check: Ready to run Test Jobs · 32 CPUs · 64 GiB memory · 512 GiB free · takes no VM jobs: KVM is not usable there"
    ));
    assert_eq!(
        state("login").2,
        ["SSH login required: https://login.tailscale.com/a/abc"]
    );
    assert_eq!(
        state("unreachable").2,
        ["Non-interactive SSH failed. Check that `ssh unreachable true` works without a password."]
    );
    assert_eq!(state("ready").2, Vec::<String>::new());
    assert_eq!(window.mutator.last_render_error, None);
    window.keep_frame("every-state-first-rows");
    window.mutator.scroll_settings(4);
    window.keep_frame("every-state-middle-rows");
    window.mutator.scroll_settings(8);
    window.keep_frame("every-state-last-rows");
    window.mutator.scroll_settings(-12);

    press(&mut window, "Command for login");
    assert_eq!(
        window.mutator.settings.servers.selected_command.as_deref(),
        Some("login")
    );
    window.keep_frame("root-command-selected");
    press(&mut window, "Copy the command for login");
    window.settle();
    assert_eq!(pasted_window_text(&mut window), command);
    window.mutator.scroll_settings(i32::MAX);
    let field = control(&window, "SSH host alias of a server to add");
    window.click_area(field);
    assert_eq!(window.mutator.settings.servers.selected_command, None);
}

/// Live SDScheduler runner states — a server waiting on a Tailscale SSH login,
/// an unreachable server with a reason, and a draining server — say in plain
/// words where each server stands and offer Copy only for an actionable command.
#[test]
fn a_tailscale_login_row_explains_and_copies_its_ssh_command() {
    seeddesk_test_seal::seal_test!();
    let (mut window, locations) = open_focused_window();
    let servers = ["login", "offline", "draining"];
    list(
        &locations,
        serde_json::Value::Array(
            servers
                .iter()
                .map(|alias| serde_json::json!({"alias": alias, "directory": null}))
                .collect(),
        ),
    );
    let _service = serve_machines(
        &locations,
        [
            (
                "login",
                sds_machine(
                    "login",
                    "offline",
                    None,
                    Some("https://login.tailscale.com/a/xyz"),
                    None,
                ),
            ),
            (
                "offline",
                sds_machine(
                    "offline",
                    "offline",
                    None,
                    None,
                    Some("SSH connection refused"),
                ),
            ),
            (
                "draining",
                sds_machine("draining", "draining", Some(false), None, None),
            ),
        ],
    );
    open_servers(&mut window);
    let rows = window.mutator.settings.servers.rows().to_vec();
    let row = |alias: &str| rows.iter().find(|row| row.listed.alias == alias).unwrap();
    use crate::Tone::{Attention, Good, Problem};
    assert_eq!(
        crate::server_state_line(row("login")),
        ("Needs SSH login".to_owned(), Attention)
    );
    assert!(
        crate::server_detail_line(row("login")).starts_with(
            "The server's Tailscale SSH waits for you to log in through a browser: run the \
             command below once in your own terminal and open the link it prints; SeedDesk then \
             checks the server again by itself · checked at "
        ),
        "{}",
        crate::server_detail_line(row("login"))
    );
    assert_eq!(
        crate::server_problem_lines(row("login")),
        ["SSH login required: https://login.tailscale.com/a/xyz"]
    );
    assert_eq!(
        crate::server_state_line(row("offline")),
        ("Cannot be reached over SSH".to_owned(), Problem)
    );
    assert_eq!(crate::root_command(row("offline")), None);
    assert_eq!(
        crate::server_problem_lines(row("offline")),
        ["SSH connection refused"]
    );
    assert_eq!(
        crate::server_state_line(row("draining")),
        ("Ready to run Test Jobs".to_owned(), Good)
    );
    assert_eq!(
        crate::server_problem_lines(row("draining")),
        ["Draining running jobs; no new jobs will start."]
    );
    window.keep_frame("setup-and-approval");

    press(&mut window, "Copy the command for login");
    window.settle();
    assert_eq!(pasted_window_text(&mut window), "ssh login true");
    assert!(window
        .mutator
        .ring_controls()
        .iter()
        .all(|control| control.label != "Copy the command for offline"
            && control.label != "Read the setup script for login"));
    assert_eq!(window.mutator.settings.error, None);
}

/// A change to the rows another window made waits while the pointer rests
/// on them; what is known of each server does not.
#[test]
fn another_windows_change_to_the_rows_waits_while_the_pointer_rests_on_them() {
    seeddesk_test_seal::seal_test!();
    let (mut window, locations) = open_focused_window();
    list(
        &locations,
        serde_json::json!([{"alias": "builder", "directory": null}]),
    );
    open_servers(&mut window);
    let layout = window.mutator.servers_layout_now();
    let row = layout.row(0).row;
    window.point_at((
        f64::from(row.x + row.width / 3),
        f64::from(row.y + row.height / 2),
    ));
    list(
        &locations,
        serde_json::json!([{"alias": "other"}, {"alias": "builder"}]),
    );
    let _service = serve_machines(
        &locations,
        [(
            "builder",
            sds_machine("builder", "online", Some(false), None, None),
        )],
    );
    reread(&mut window);
    assert_eq!(aliases(&window), [("builder".to_owned(), true, 100)]);
    assert!(
        window.mutator.settings.servers.rows()[0]
            .readiness
            .is_some(),
        "its state still updates"
    );
    leave_the_page(&mut window);
    window.mutator.poll_servers_settings();
    assert_eq!(
        aliases(&window)
            .into_iter()
            .map(|(alias, ..)| alias)
            .collect::<Vec<_>>(),
        ["other", "builder"],
        "once the pointer has left, the rows change"
    );
}

fn leave_the_page(window: &mut HeadlessMutator) {
    let tabs = crate::settings_tabs_layout(
        window.mutator.sidebar_width,
        i32::try_from(window.mutator.width).unwrap(),
        window.mutator.content_top(),
    );
    window.point_at((
        f64::from(tabs.general.x + 4),
        f64::from(tabs.general.y + tabs.general.height / 2),
    ));
}

/// A root command that comes while the pointer rests on its row waits until
/// the pointer leaves, so no box and no Copy appear under it; what is known
/// of the server still updates at once.
#[test]
fn a_root_command_that_comes_under_the_pointer_waits_for_it_to_leave() {
    seeddesk_test_seal::seal_test!();
    let (mut window, locations) = open_focused_window();
    list(
        &locations,
        serde_json::json!([{"alias": "builder", "directory": null}]),
    );
    let service = Service::serve(&locations.socket, BTreeMap::new());
    open_servers(&mut window);
    let row = window.mutator.servers_layout_now().row(0);
    window.point_at(middle(row.command));
    let command = "ssh builder true";
    service.set_machine(
        "builder",
        sds_machine(
            "builder",
            "offline",
            None,
            Some("https://login.tailscale.com/a/wait"),
            None,
        ),
    );
    reread(&mut window);
    let shown = &window.mutator.settings.servers.rows()[0];
    assert_eq!(
        crate::root_command(shown),
        None,
        "no box comes under the pointer"
    );
    assert_eq!(
        crate::server_state_line(shown).0,
        "Needs SSH login",
        "its state still updates"
    );
    assert!(window
        .mutator
        .ring_controls()
        .iter()
        .all(|control| control.label != "Copy the command for builder"));
    window.keep_frame("root-command-held");
    leave_the_page(&mut window);
    window.mutator.poll_servers_settings();
    assert_eq!(
        crate::root_command(&window.mutator.settings.servers.rows()[0]),
        Some(command),
        "once the pointer has left, the command shows"
    );
    window.draw();
    window.keep_frame("root-command-shown");
}

/// Every press counts, however quickly the next follows: presses made while
/// the first is still being saved each start from what the one before chose,
/// the row shows the last choice at once, and the list ends with it.
#[test]
fn presses_made_before_the_first_is_saved_all_count() {
    seeddesk_test_seal::seal_test!();
    let (mut window, locations) = open_focused_window();
    list(
        &locations,
        serde_json::json!([{"alias": "spare", "directory": null}]),
    );
    open_servers(&mut window);
    // The list's lock, held as another window saving holds it, keeps the
    // first save waiting while the later presses come.
    let lock = gate_runners::lock_list(&locations.list).unwrap();
    let lower = control(&window, "Lower the CPU target of spare");
    window.click_area(lower);
    window.click_area(lower);
    let disable = control(&window, "Disable spare");
    window.click_area(disable);
    window.click_area(disable);
    window.click_area(disable);
    assert_eq!(
        aliases(&window),
        [("spare".to_owned(), false, 90)],
        "the row shows the last choices before any is saved"
    );
    assert!(listed(&locations)["servers"][0]
        .get("cpu_target_percent")
        .is_none());
    // No reading starts while an edit is being saved: it would read the
    // list from before it.
    window.mutator.refresh_servers_settings();
    window.mutator.poll_servers_settings();
    assert!(window.mutator.servers_read.is_none());
    drop(lock);
    window.settle_filesystem();
    assert_eq!(listed(&locations)["servers"][0]["cpu_target_percent"], 90);
    assert_eq!(listed(&locations)["servers"][0]["enabled"], false);
    assert_eq!(aliases(&window), [("spare".to_owned(), false, 90)]);
    reread(&mut window);
    assert_eq!(aliases(&window), [("spare".to_owned(), false, 90)]);
}

#[test]
fn a_reading_begun_before_an_edit_never_undoes_it() {
    seeddesk_test_seal::seal_test!();
    let (mut window, locations) = open_focused_window();
    list(
        &locations,
        serde_json::json!([{"alias": "builder", "directory": null}]),
    );
    open_servers(&mut window);
    let before = gate_runners::read_servers(&locations);
    let begun = window.mutator.settings.servers.edits_started;
    press(&mut window, "Disable builder");
    assert_eq!(listed(&locations)["servers"][0]["enabled"], false);
    let (sender, receiver) = crate::events::mpsc::sync_channel(1);
    sender.send((begun, before)).unwrap();
    window.mutator.servers_read = Some(receiver);
    window.mutator.poll_servers_settings();
    assert_eq!(
        aliases(&window),
        [("builder".to_owned(), false, 100)],
        "the old reading is dropped"
    );
    window.mutator.finish_servers_read();
    assert_eq!(aliases(&window), [("builder".to_owned(), false, 100)]);
}

#[test]
fn selecting_in_the_field_gives_up_the_root_commands_selection() {
    seeddesk_test_seal::seal_test!();
    let (mut window, locations) = open_focused_window();
    list(
        &locations,
        serde_json::json!([{"alias": "builder", "directory": null}]),
    );
    let _service = serve_machines(
        &locations,
        [(
            "builder",
            sds_machine(
                "builder",
                "offline",
                None,
                Some("https://login.tailscale.com/a/sel"),
                None,
            ),
        )],
    );
    open_servers(&mut window);
    window.type_text("lab-two");
    press(&mut window, "Command for builder");
    assert_eq!(
        window.mutator.settings.servers.selected_command.as_deref(),
        Some("builder")
    );
    let ctrl = Modifiers {
        ctrl: true,
        ..Modifiers::default()
    };
    window.hold_modifiers(ctrl);
    window.press_key(Keysym::a, Some("a"));
    window.hold_modifiers(Modifiers::default());
    assert_eq!(window.mutator.settings.servers.selected_command, None);
    window.hold_modifiers(ctrl);
    window.press_key(Keysym::c, Some("c"));
    window.hold_modifiers(Modifiers::default());
    window.settle();
    assert_eq!(pasted_window_text(&mut window), "lab-two");
    press(&mut window, "Command for builder");
    window.type_text("x");
    assert_eq!(window.mutator.settings.servers.selected_command, None);
}
