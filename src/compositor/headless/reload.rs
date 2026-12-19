//! Replacing the desktop generation under a running session, end to end on a
//! headless session: `Super+W` and a controlled activation committing a
//! staged bundle, a candidate the broker refuses, an app-only candidate that
//! keeps the generation standing, a preview and the way back to canonical, a
//! generation killed and brought back, and a reload asked for while a key is
//! held.
//!
//! This is the broker's half of what the desktop VM layer's `reload` case,
//! the full layer's `reload-vt` case and the `application-shortcuts` case's
//! reload experiments asserted: the broker's own snapshot of a candidate,
//! handshake, migration and commit, run against bundles staged in the
//! session's catalog (`generations.rs`), with probe clients standing in for
//! the programs whose windows must survive. The controller's publication and
//! activation commands, the approved screencast, polkit, the portals on a
//! program's private bus, VT switching and the real toolkits stay with the
//! VM cases.

use super::generations::{process_exists, Bundle};
use super::probe::*;
use super::*;

const A: u32 = 30;
const F9: u32 = 67;

const CANONICAL: Bundle = Bundle {
    desktop: "canonical",
    applications: "first",
};

fn seeded_store() -> Vec<u8> {
    serde_json::to_vec(&serde_json::json!({
        "schema": 2,
        "displays": [],
        "generation": {
            "hidden_bars": [],
            "pinned": [],
            "full_window_buttons": false,
            "keyboard": { "layout": "de,es", "variant": ",", "options": "" },
            "locale": {
                "language": "german",
                "language_selected": true,
                "region": "germany",
            },
        },
    }))
    .expect("a store document")
}

fn start() -> HeadlessSession {
    HeadlessSession::start_with(
        HeadlessStart::default_display()
            .broker_effective_uid(unsafe { libc::geteuid() })
            .store(seeded_store())
            .capture_logs(),
    )
}

#[derive(Debug, PartialEq)]
struct Continuity {
    windows: Vec<(u64, u64, bool)>,
    focused: Option<u64>,
    attention: serde_json::Value,
    locale: serde_json::Value,
    stored_locale: Option<serde_json::Value>,
    broker: String,
}

fn continuity(session: &mut HeadlessSession) -> Continuity {
    Continuity {
        windows: session
            .runtime
            .wayland
            .windows
            .iter()
            .filter(|record| record.shell.alive())
            .map(|record| (record.id, record.client_connection, record.mapped))
            .collect(),
        focused: session.runtime.wayland.focused_window,
        attention: session.generation_state()["attention_windows"].clone(),
        locale: session.runtime.wayland.desktop_persistent_state["locale"].clone(),
        stored_locale: session
            .stored()
            .map(|stored| stored["generation"]["locale"].clone()),
        broker: session.session_id().to_owned(),
    }
}

fn keyboard_layouts(session: &HeadlessSession) -> String {
    session
        .runtime
        .wayland
        .desktop_keyboard
        .policy
        .as_ref()
        .map(|policy| policy.layout.clone())
        .unwrap_or_default()
}

fn heard(probe: &Probe, key: u32) -> bool {
    probe.has_key(key, true) && probe.has_key(key, false)
}

fn typing_reaches(session: &mut HeadlessSession, probe: &mut Probe, when: &str) {
    probe.forget_events(session);
    session.tap(A);
    session.roundtrip(probe);
    assert!(
        heard(probe, A),
        "{when}, the focused program no longer hears the keyboard"
    );
}

fn count(session: &HeadlessSession, event: &str) -> usize {
    session.logged(event).len()
}

fn last_refusal(session: &HeadlessSession) -> String {
    session
        .logged("desktop_reload_failed")
        .last()
        .map(|failure| failure["error"].as_str().unwrap_or_default().to_owned())
        .expect("the broker refused a reload")
}

fn two_programs(session: &mut HeadlessSession) -> (Probe, Probe) {
    let mut focused = session.connect();
    focused.create_window(session, "Focused", (500, 300), None);
    let focused_window = session.window_id("Focused");
    assert_eq!(session.runtime.wayland.focused_window, Some(focused_window));
    let mut behind = session.connect();
    behind.create_window(session, "Behind", (400, 300), None);
    let behind_window = session.window_id("Behind");
    assert_eq!(
        session.runtime.wayland.focused_window,
        Some(focused_window),
        "a window nobody asked for took the keyboard"
    );
    assert_eq!(
        session.generation_state()["attention_windows"],
        serde_json::json!([behind_window]),
        "the window opened behind is not asking for attention"
    );
    session.roundtrip(&mut focused);
    session.roundtrip(&mut behind);
    (focused, behind)
}

fn assert_generation_inherits_account(session: &HeadlessSession) {
    let pid = session.generation_process_id();
    let uid = session.runtime.application_session.uid;
    assert_eq!(
        session.runtime.application_session.broker_credentials(),
        crate::broker_credentials::BrokerCredentials::Account(uid)
    );
    for namespace in ["user", "mnt", "pid", "ipc", "net", "cgroup"] {
        assert_eq!(
            fs::read_link(format!("/proc/{pid}/ns/{namespace}")).unwrap(),
            fs::read_link(format!("/proc/self/ns/{namespace}")).unwrap()
        );
    }
    assert_eq!(
        fs::read_to_string(format!("/proc/{pid}/cgroup")).unwrap(),
        fs::read_to_string("/proc/self/cgroup").unwrap()
    );
    let child = fs::read_to_string(format!("/proc/{pid}/status")).unwrap();
    let own = fs::read_to_string("/proc/self/status").unwrap();
    for field in ["Uid:", "Gid:", "Groups:"] {
        assert_eq!(
            child.lines().find(|line| line.starts_with(field)),
            own.lines().find(|line| line.starts_with(field)),
            "the generation changed {field}"
        );
    }
}

#[test]
fn super_w_replaces_the_generation_and_every_window_focus_and_choice_stays() {
    seeddesk_test_seal::seal_test!();
    let mut session = start();
    assert_generation_inherits_account(&session);
    let (mut focused, _behind) = two_programs(&mut session);
    // The generation asks for the chosen keyboard on the first request it
    // answers after it was started.
    typing_reaches(&mut session, &mut focused, "before the reload");
    assert_eq!(keyboard_layouts(&session), "de,es");
    let before = continuity(&mut session);
    assert_eq!(before.locale["language"], "german");
    let generation = session.generation_process_id();
    let activations = count(&session, "desktop_generation_activated");
    let pings = session.harness().watchdog_pings();

    let candidate = session.stage_generation(CANONICAL);
    session.select_canonical(&candidate);
    focused.forget_events(&mut session);
    focused.state.keymaps.clear();
    session.press_reload();

    let activated = session.logged("desktop_generation_activated");
    assert_eq!(
        activated.len(),
        activations + 1,
        "Super+W committed no generation: {:?}",
        session.logged("desktop_reload_failed")
    );
    let activated = activated.last().expect("the activation");
    assert_eq!(activated["candidate_id"], candidate.as_str());
    assert_eq!(activated["initial"], false);
    assert!(activated.get("repository_only").is_none());
    assert_eq!(session.runtime.active_generation.candidate_id, candidate);
    let replacement = session.generation_process_id();
    assert_generation_inherits_account(&session);
    assert_ne!(
        replacement, generation,
        "Super+W kept the generation process"
    );
    assert!(
        !process_exists(generation),
        "the replaced generation process is still running"
    );
    assert!(
        session
            .runtime
            .wayland
            .desktop
            .path
            .starts_with(session.directory().join("snapshots")),
        "the replacement does not run from the broker's own snapshot of the bundle"
    );
    assert!(session.broker_running());
    assert!(
        session.generation_runs_on_the_harness_clock(),
        "the replacement does not run on the session's clock"
    );
    assert!(
        session.harness().watchdog_pings() > pings,
        "the reload transaction never pinged the service manager's watchdog"
    );

    // Restore installs the chosen keyboard before the first input. There is
    // no intermediate default map, and an identical map needs no broadcast.
    assert_eq!(keyboard_layouts(&session), "de,es");
    typing_reaches(&mut session, &mut focused, "after the reload");
    session.roundtrip(&mut focused);
    assert!(
        focused
            .state
            .keymaps
            .iter()
            .all(|map| map.contains("Spanish")),
        "reload briefly replaced the chosen keyboard with the default"
    );
    assert_eq!(continuity(&mut session), before);
}

#[test]
fn every_candidate_the_broker_cannot_take_is_refused_and_the_desktop_stays() {
    seeddesk_test_seal::seal_test!();
    let mut session = start();
    let (mut focused, _behind) = two_programs(&mut session);
    typing_reaches(&mut session, &mut focused, "before any reload");
    let before = continuity(&mut session);
    let generation = session.generation_process_id();
    let active = session.runtime.active_generation.candidate_id.clone();

    let not_a_desktop = session.stage_program_as_generation("/bin/false");
    let damaged_desktop = session.stage_generation(Bundle {
        desktop: "damaged desktop",
        applications: "",
    });
    session.damage_bundle(&damaged_desktop, "seeddesk-desktop");
    let damaged_application = session.stage_generation(Bundle {
        desktop: "damaged application",
        applications: "",
    });
    session.damage_bundle(&damaged_application, "applications/mutator");

    let cases: [(&str, String, &str); 4] = [
        (
            "a canonical reference naming no bundle",
            "invalid-reload\n".to_owned(),
            "",
        ),
        (
            "a bundle whose desktop was damaged",
            format!("{damaged_desktop}\n"),
            "copied into a protected snapshot as content",
        ),
        (
            "a bundle one of whose applications was damaged",
            format!("{damaged_application}\n"),
            "copied into a protected snapshot as content",
        ),
        (
            "a bundle carrying a program that is no desktop",
            format!("{not_a_desktop}\n"),
            "",
        ),
    ];
    for (case, reference, reason) in cases {
        let refusals = count(&session, "desktop_reload_failed");
        let activations = count(&session, "desktop_generation_activated");
        session.write_canonical_reference(&reference);
        session.press_reload();
        assert_eq!(
            count(&session, "desktop_reload_failed"),
            refusals + 1,
            "{case} was not refused"
        );
        assert!(
            last_refusal(&session).contains(reason),
            "{case} was refused for another reason: {}",
            last_refusal(&session)
        );
        assert_eq!(
            count(&session, "desktop_generation_activated"),
            activations,
            "{case} was activated"
        );
        assert_eq!(
            session.generation_process_id(),
            generation,
            "{case} displaced the running generation"
        );
        assert_eq!(session.runtime.active_generation.candidate_id, active);
        assert_eq!(session.generation_failure(), None);
        assert!(session.broker_running());
        typing_reaches(&mut session, &mut focused, &format!("after {case}"));
        assert_eq!(keyboard_layouts(&session), "de,es");
        assert_eq!(
            continuity(&mut session),
            before,
            "{case} changed the desktop"
        );
    }
}

/// Waits until the generation's async autostart-scan worker thread finishes and rings the
/// compositor, after which private state stabilizes.
fn startup_at_rest(session: &mut HeadlessSession) {
    session.wait_for("the desktop's startup work to come to rest", |session| {
        let state = session.generation_state();
        let autostart = &state["autostart"];
        let at_rest = state["power"]["controls_clock_started"] == true
            && autostart["scanned"] == true
            && autostart["scans"]
                .as_array()
                .is_some_and(|scans| scans.iter().all(|scan| scan["state"] != "pending"));
        if !at_rest {
            session.advance_a_frame();
        }
        at_rest
    });
}

/// Guards against wiping private state on a refused export; only the decoded export answer is
/// hooked while the real process stays on the normal protocol path.
#[test]
fn a_refused_export_keeps_private_state_and_the_standing_worker_usable() {
    seeddesk_test_seal::seal_test!();
    let mut session = start();
    let (mut focused, _behind) = two_programs(&mut session);
    let candidate = session.stage_generation(CANONICAL);
    let generation = session.generation_process_id();
    let active = session.runtime.active_generation.candidate_id.clone();
    let token = session.runtime.active_generation.activation_token.clone();
    startup_at_rest(&mut session);

    for same_worker in [false, true] {
        let private = session.generation_state();
        let before = continuity(&mut session);
        let activations = count(&session, "desktop_generation_activated");
        let lost = count(&session, "desktop_generation_state_lost");
        session
            .runtime
            .wayland
            .desktop
            .refuse_export_for_test(0, "state handover is busy");
        let reason = if same_worker {
            format!(
                "{:#}",
                session.runtime.synchronize_active_desktop().unwrap_err()
            )
        } else {
            let reply = session.activate_bundle(&candidate);
            assert_eq!(reply["status"], "rejected", "{reply}");
            reply["reason"].as_str().unwrap().to_owned()
        };
        assert!(reason.contains("state handover is busy"), "{reason}");
        assert_eq!(count(&session, "desktop_generation_activated"), activations);
        assert_eq!(count(&session, "desktop_generation_state_lost"), lost);
        assert_eq!(session.generation_process_id(), generation);
        assert_eq!(session.runtime.active_generation.candidate_id, active);
        assert_eq!(session.runtime.active_generation.activation_token, token);
        assert_eq!(session.generation_failure(), None);
        assert!(session.runtime.wayland.desktop.exchange_usable());
        assert!(session.runtime.wayland.desktop.holds_desktop());
        assert!(session.broker_running());
        assert_eq!(
            session.generation_state(),
            private,
            "private state was discarded (same worker: {same_worker})"
        );
        assert_eq!(continuity(&mut session), before);
        typing_reaches(&mut session, &mut focused, "after export refused");
    }

    let before = continuity(&mut session);
    session.runtime.synchronize_active_desktop().unwrap();
    assert_eq!(session.generation_process_id(), generation);
    assert_eq!(continuity(&mut session), before);
    let reply = session.activate_bundle(&candidate);
    assert_eq!(reply["status"], "activated", "{reply}");
    assert_ne!(session.generation_process_id(), generation);
    assert_eq!(continuity(&mut session), before);
    typing_reaches(
        &mut session,
        &mut focused,
        "after export and reload succeeded",
    );
}

/// App-only activation exports once to identify handover and again before restoring under the new
/// catalog; refusing the second export must abort without entering restore/rollback.
#[test]
fn a_refused_catalog_export_keeps_the_active_registry_and_private_state() {
    seeddesk_test_seal::seal_test!();
    let mut session = HeadlessSession::start_with(
        HeadlessStart::default_display()
            .application(launches::StandIn::repository(
                "calculator",
                "Calculator",
                (400, 500),
            ))
            .capture_logs(),
    );
    let (mut focused, _behind) = two_programs(&mut session);
    let first = session.stage_generation(CANONICAL);
    let reply = session.activate_bundle(&first);
    assert_eq!(reply["status"], "activated", "{reply}");
    let candidate = session.stage_generation(Bundle {
        desktop: CANONICAL.desktop,
        applications: "second",
    });
    let generation = session.generation_process_id();
    let private = session.generation_state();
    let before = continuity(&mut session);
    let token = session.runtime.active_generation.activation_token.clone();
    let catalog = serde_json::to_value(&session.runtime.repository_catalog).unwrap();
    let executable = session.runtime.application_registry.applications["calculator"]
        .executable
        .clone();
    let activations = count(&session, "desktop_generation_activated");
    let lost = count(&session, "desktop_generation_state_lost");
    session
        .runtime
        .wayland
        .desktop
        .refuse_export_for_test(1, "catalog state handover is busy");

    let reply = session.activate_bundle(&candidate);
    assert_eq!(reply["status"], "rejected", "{reply}");
    assert!(reply["reason"]
        .as_str()
        .unwrap()
        .contains("catalog state handover is busy"));
    assert_eq!(count(&session, "desktop_generation_activated"), activations);
    assert_eq!(count(&session, "desktop_generation_state_lost"), lost);
    assert_eq!(session.runtime.active_generation.candidate_id, first);
    assert_eq!(session.runtime.active_generation.activation_token, token);
    assert_eq!(
        serde_json::to_value(&session.runtime.repository_catalog).unwrap(),
        catalog
    );
    assert_eq!(
        session.runtime.application_registry.applications["calculator"].executable,
        executable
    );
    assert_eq!(session.generation_process_id(), generation);
    assert_eq!(session.generation_failure(), None);
    assert!(session.runtime.wayland.desktop.exchange_usable());
    assert!(session.runtime.wayland.desktop.holds_desktop());
    assert_eq!(session.generation_state(), private);
    assert_eq!(continuity(&mut session), before);
    typing_reaches(
        &mut session,
        &mut focused,
        "after the catalog export refused",
    );

    let reply = session.activate_bundle(&candidate);
    assert_eq!(reply["status"], "activated", "{reply}");
    assert_eq!(session.generation_process_id(), generation);
    assert_eq!(session.runtime.active_generation.candidate_id, candidate);
    assert_ne!(
        session.runtime.application_registry.applications["calculator"].executable,
        executable
    );
    assert_eq!(continuity(&mut session), before);
}

#[test]
fn an_app_only_candidate_keeps_the_generation_and_super_w_returns_from_a_preview() {
    seeddesk_test_seal::seal_test!();
    let mut session = HeadlessSession::start_with(
        HeadlessStart::default_display()
            .application(launches::StandIn::repository(
                "calculator",
                "Calculator",
                (400, 500),
            ))
            .capture_logs(),
    );
    let (mut focused, _behind) = two_programs(&mut session);
    let before = continuity(&mut session);

    // A first canonical bundle is activated in full: the running generation
    // came from no bundle, so nothing of it can be compared.
    let first = session.stage_generation(CANONICAL);
    session.select_canonical(&first);
    session.press_reload();
    assert_eq!(session.runtime.active_generation.candidate_id, first);
    let generation = session.generation_process_id();

    let app_only = session.stage_generation(Bundle {
        desktop: CANONICAL.desktop,
        applications: "second",
    });
    assert_ne!(app_only, first);
    session.select_canonical(&app_only);
    session.press_reload();
    let activated = session
        .logged("desktop_generation_activated")
        .pop()
        .expect("an activation");
    assert_eq!(activated["candidate_id"], app_only.as_str());
    assert_eq!(activated["repository_only"], true);
    assert_eq!(session.runtime.active_generation.candidate_id, app_only);
    assert_eq!(
        session.generation_process_id(),
        generation,
        "an app-only candidate replaced the generation process"
    );
    let calculator = String::from_utf8_lossy(
        &fs::read(&session.runtime.application_registry.applications["calculator"].executable)
            .expect("the registered calculator"),
    )
    .into_owned();
    assert!(
        calculator.contains("second"),
        "future launches do not run the candidate's application"
    );
    typing_reaches(&mut session, &mut focused, "after the app-only reload");

    let preview = session.stage_generation(Bundle {
        desktop: "preview",
        applications: "second",
    });
    let answer = session.activate_bundle(&preview);
    assert_eq!(answer["status"], "activated", "{answer}");
    assert_eq!(answer["candidate_id"], preview.as_str());
    assert_eq!(
        answer["build_id"],
        session.runtime.wayland.desktop.manifest.build_id.as_str()
    );
    let token = answer["activation_token"]
        .as_str()
        .expect("an activation token")
        .to_owned();
    assert!(Uuid::parse_str(&token).is_ok());
    let previewed = session.generation_process_id();
    assert_ne!(
        previewed, generation,
        "the preview kept the generation process"
    );
    assert!(!process_exists(generation));
    assert_eq!(
        fs::read_to_string(session.directory().join("canonical")).expect("the reference"),
        format!("{app_only}\n"),
        "activating a preview changed what Super+W reloads"
    );
    let confirmed = session.confirm_active(&preview, &token);
    assert_eq!(confirmed["status"], "confirmed", "{confirmed}");
    assert_eq!(confirmed["activation_token"], token.as_str());
    assert_eq!(
        session.confirm_active(&app_only, &token)["status"],
        "rejected",
        "the token confirmed a generation it was not answered for"
    );

    session.press_reload();
    assert_eq!(session.runtime.active_generation.candidate_id, app_only);
    let canonical = session.generation_process_id();
    assert_ne!(canonical, previewed);
    assert!(!process_exists(previewed));
    assert_eq!(
        session.confirm_active(&preview, &token)["status"],
        "rejected",
        "the displaced preview's token still confirms it"
    );

    session.damage_bundle(&app_only, "applications/mutator");
    let tampered = session.stage_generation(Bundle {
        desktop: "tampered",
        applications: "second",
    });
    session.damage_bundle(&tampered, "seeddesk-desktop");
    for (case, reference) in [
        ("the damaged canonical bundle", &app_only),
        ("a bundle with a damaged desktop", &tampered),
    ] {
        let refusals = count(&session, "desktop_reload_failed");
        session.select_canonical(reference);
        session.press_reload();
        assert_eq!(
            count(&session, "desktop_reload_failed"),
            refusals + 1,
            "{case} was not refused"
        );
        assert_eq!(session.generation_process_id(), canonical, "{case}");
        assert_eq!(session.runtime.active_generation.candidate_id, app_only);
        typing_reaches(&mut session, &mut focused, &format!("after {case}"));
    }
    let after = continuity(&mut session);
    assert_eq!(after.windows, before.windows);
    assert_eq!(after.focused, before.focused);
    assert_eq!(after.broker, before.broker);
}

/// Broker-owned windows, focus, and `Super+W` survive a killed generation; only generation-private
/// state is lost because a dead process cannot export it.
#[test]
fn a_killed_generation_leaves_the_desktop_standing_until_super_w_brings_another() {
    seeddesk_test_seal::seal_test!();
    let mut session = start();
    let (mut focused, _behind) = two_programs(&mut session);
    typing_reaches(
        &mut session,
        &mut focused,
        "before the generation was killed",
    );
    let before = continuity(&mut session);
    assert_ne!(
        before.attention,
        serde_json::json!([]),
        "the killed generation must have held something of its own to lose"
    );
    let candidate = session.stage_generation(CANONICAL);
    session.select_canonical(&candidate);

    session.expect_generation_failures();
    session.spend_automatic_recovery_budget();
    let generation = session.generation_process_id();
    session.kill_generation();
    // Export itself finds the genuinely lost transport. This is recovery
    // from a worker that died, so it still contributes no private state.
    let lost = count(&session, "desktop_generation_state_lost");
    assert_eq!(
        session.runtime.standing_generation_state().unwrap(),
        serde_json::Value::Null
    );
    assert!(!session.runtime.wayland.desktop.exchange_usable());
    assert_eq!(count(&session, "desktop_generation_state_lost"), lost + 1);
    // Ordinary work now records that the retired exchange needs a reload.
    session.tap(A);
    session.wait_for(
        "the broker to stop consulting the killed generation",
        |session| {
            session.generation_failure().is_some() && session.runtime.desktop_recovery.is_none()
        },
    );
    assert!(session.broker_running());
    let failed = continuity(&mut session);
    assert_eq!(failed.windows, before.windows);
    assert_eq!(failed.focused, before.focused);

    session.press_reload();
    assert_eq!(
        session.generation_failure(),
        None,
        "Super+W did not bring a generation back: {:?}",
        session.logged("desktop_reload_failed")
    );
    assert_eq!(session.runtime.active_generation.candidate_id, candidate);
    assert_ne!(session.generation_process_id(), generation);
    assert!(session.generation_runs_on_the_harness_clock());
    typing_reaches(
        &mut session,
        &mut focused,
        "after Super+W brought a generation back",
    );
    assert_eq!(keyboard_layouts(&session), "de,es");
    assert_eq!(
        continuity(&mut session),
        Continuity {
            attention: serde_json::json!([]),
            ..before
        }
    );
}

/// Security invariant: lock state belongs to the session, not generation-private state, so a
/// crashed or reloaded generation cannot unlock the screen.
#[test]
fn a_generation_replaced_behind_the_lock_screen_keeps_the_screen_locked() {
    seeddesk_test_seal::seal_test!();
    let mut session = start();
    let (_focused, _behind) = two_programs(&mut session);
    let candidate = session.stage_generation(CANONICAL);
    session.select_canonical(&candidate);

    session.chord(&[keys::LEFT_META], keys::L);
    session.wait_for("Super+L to lock the screen", |session| {
        session.runtime.wayland.desktop_appearance.lock_screen
    });

    session.expect_generation_failures();
    session.spend_automatic_recovery_budget();
    session.kill_generation();
    // Ordinary work now records that the retired exchange needs a reload.
    session.tap(A);
    session.wait_for(
        "the broker to stop consulting the killed generation",
        |session| {
            session.generation_failure().is_some() && session.runtime.desktop_recovery.is_none()
        },
    );
    assert!(session.broker_running());
    assert!(
        session.runtime.wayland.desktop_appearance.lock_screen,
        "the lock screen left the picture when its generation was killed"
    );

    session.press_reload();
    assert_eq!(
        session.generation_failure(),
        None,
        "Super+W did not bring a generation back: {:?}",
        session.logged("desktop_reload_failed")
    );
    assert!(
        session.runtime.wayland.desktop_appearance.lock_screen,
        "the generation Super+W brought back shows the desktop unlocked, although the \
         screen was locked when its predecessor was killed (the keyboard is with window {:?})",
        session.runtime.wayland.focused_window
    );
}

/// Defers reload until all held keys are released so the generation that saw each press delivers
/// its release without sticking keys.
#[test]
fn a_reload_asked_for_while_keys_are_held_waits_until_every_key_is_let_go() {
    seeddesk_test_seal::seal_test!();
    let mut session = start();
    let (mut focused, _behind) = two_programs(&mut session);
    let candidate = session.stage_generation(CANONICAL);
    let generation = session.generation_process_id();

    focused.forget_events(&mut session);
    session.key(keys::LEFT_CTRL, true);
    session.key(F9, true);
    let replies = session.request_activation(&candidate);
    session.advance(Duration::from_secs(1));
    assert!(
        session.runtime.reload_pending.is_some() && session.runtime.reload_preparing.is_none(),
        "a reload began while keys were held"
    );
    assert_eq!(session.generation_process_id(), generation);

    session.key(F9, false);
    session.advance(Duration::from_secs(1));
    assert!(
        session.runtime.reload_pending.is_some(),
        "a reload began while Ctrl was still held"
    );
    assert_eq!(session.generation_process_id(), generation);
    session.key(keys::LEFT_CTRL, false);
    let mut reply = None;
    session.wait_for("the held reload to be answered", |_| {
        reply = replies.try_recv().ok();
        reply.is_some()
    });
    let reply = super::generations::answer(&reply.expect("an answer"));
    assert_eq!(reply["status"], "activated", "{reply}");
    assert_ne!(session.generation_process_id(), generation);
    session.roundtrip(&mut focused);
    assert!(
        heard(&focused, F9) && heard(&focused, keys::LEFT_CTRL),
        "a key held across the reload was never let go for the program: {:?}",
        focused.state.events
    );

    focused.forget_events(&mut session);
    session.chord(&[keys::LEFT_CTRL], F9);
    session.roundtrip(&mut focused);
    assert!(
        heard(&focused, F9) && heard(&focused, keys::LEFT_CTRL),
        "the chord no longer reaches the program after the reload"
    );

    let refusals = count(&session, "desktop_reload_failed");
    session.write_canonical_reference("invalid-shortcut-reload\n");
    session.press_reload();
    assert_eq!(count(&session, "desktop_reload_failed"), refusals + 1);
    focused.forget_events(&mut session);
    session.chord(&[keys::LEFT_CTRL], F9);
    session.roundtrip(&mut focused);
    assert!(
        heard(&focused, F9) && heard(&focused, keys::LEFT_CTRL),
        "the chord no longer reaches the program after a refused reload"
    );
}

#[test]
fn generation_commands_inherit_account_placement_and_refuse_root() {
    seeddesk_test_seal::seal_test!();
    use crate::broker_credentials::BrokerCredentials;
    let session = HeadlessSession::start_with(
        HeadlessStart::default_display().broker_effective_uid(unsafe { libc::geteuid() }),
    );
    let account = session.runtime.application_session.clone();
    let inherited = BrokerCredentials::Account(account.uid);
    // Both would fail if attempted: an invalid namespace descriptor and a
    // nonexistent cgroup. The account is already placed by its spawner.
    let missing = session.directory().join("absent-cgroup-procs");
    let mut command = super::super::application_lifecycle::session_command_with_credentials(
        Path::new("/usr/bin/true"),
        &account,
        Some(-1),
        Some(&missing),
        inherited,
    );
    assert!(command
        .status()
        .expect("the account child starts")
        .success());
    let mut root = super::super::application_lifecycle::session_command_with_credentials(
        Path::new("/usr/bin/true"),
        &account,
        None,
        None,
        BrokerCredentials::Root,
    );
    assert_eq!(
        root.status().unwrap_err().raw_os_error(),
        Some(libc::EACCES)
    );
    let mut other = super::super::application_lifecycle::session_command_with_credentials(
        Path::new("/usr/bin/true"),
        &account,
        None,
        None,
        BrokerCredentials::Account(account.uid + 1),
    );
    assert_eq!(
        other.status().unwrap_err().raw_os_error(),
        Some(libc::EACCES)
    );
}
