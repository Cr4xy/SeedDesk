//! The appearance page's portable session contract, as Settings speaks it. The real service relay
//! reaches the generation's image importer and durable publisher; native
//! readers observe that publication before a reload or a fresh broker reads
//! it again. GTK settings, header bars and actual background scanout stay in
//! the appearance VM case.

use super::generations::Bundle;
use super::launches::{HeadlessLaunch, StandIn, StartedLaunch};
use super::probe::middle;
use super::*;
use crate::desktop_protocol::DesktopXSetting;
use crate::model::Point;
use seeddesk_ui::appearance::{
    self as visual,
    service::{Operation, Output, Reply, Request},
    Accent, Background, Client, Image, InterfaceFont, LockBackground, MonospaceFont, Placement,
    Preferences, Snapshot, Store, TextSize,
};

fn start(snapshot: &Snapshot) -> HeadlessSession {
    HeadlessSession::start_with(
        HeadlessStart::new(&[
            VirtualDisplay::new("Virtual-1", 1280, 800),
            VirtualDisplay::new("Virtual-2", 1920, 1200),
        ])
        .home_file(
            ".config/seeddesk/appearance/preferences.json",
            serde_json::to_vec(snapshot).expect("appearance preferences"),
        )
        .store(
            serde_json::to_vec(&serde_json::json!({
                "schema": 2,
                "displays": [{
                    "name": "Virtual-1", "enabled": true, "x": 0, "y": 0,
                    "mode": {"width": 1280, "height": 800, "refresh_mhz": 60000},
                    "scale_percent": 100, "primary": true,
                }, {
                    "name": "Virtual-2", "enabled": true, "x": 1280, "y": 100,
                    "mode": {"width": 1920, "height": 1200, "refresh_mhz": 60000},
                    "scale_percent": 150, "primary": false,
                }],
                "generation": null,
            }))
            .expect("the kept display configuration"),
        )
        .application(StandIn::settings()),
    )
}

fn store(session: &HeadlessSession) -> Store {
    Store::new(visual::directory_for_home(session.directory().join("home")))
}

/// Launch through the desktop's context menu, which chooses the screen that
/// the person pressed rather than an arbitrary primary output.
fn open_on(session: &mut HeadlessSession, output: usize) -> StartedLaunch {
    let before = session.launches().len();
    session.secondary_click(middle(session.layout()[output]));
    let inventory = Inventory {
        inventory: session.ui_inventory(),
    };
    let (_, entry) = inventory.one("Change background", |node| {
        node.label == "Change background"
    });
    session.click(centre(entry));
    match &session.launches()[before..] {
        [HeadlessLaunch::Started(launch)] if launch.application_id == "settings" => launch.clone(),
        other => panic!("the background menu did not open Settings: {other:?}"),
    }
}

/// Sends one appearance request as Settings does; waiting on a held Poll uses the generation's
/// doorbell without advancing the clock so later test timings stay deterministic.
fn ask(session: &mut HeadlessSession, launch: &StartedLaunch, operation: Operation) -> Reply {
    let request = serde_json::to_vec(&Request::new(operation)).expect("an appearance request");
    let call = session.call_desktop_service_as(launch, &request);
    serde_json::from_slice(&session.answer(&call)).expect("the appearance service's answer")
}

fn finish(session: &mut HeadlessSession, launch: &StartedLaunch, operation: Operation) -> Reply {
    visual::service::exchange(
        operation,
        |operation| Ok::<_, std::convert::Infallible>(ask(session, launch, operation)),
        || true,
    )
    .unwrap_or_else(|never| match never {})
}

fn query(session: &mut HeadlessSession, launch: &StartedLaunch) -> (Snapshot, Vec<Output>) {
    match finish(session, launch, Operation::Query) {
        Reply::Current {
            snapshot,
            outputs,
            warnings,
        } => {
            assert!(
                warnings.is_empty(),
                "background preparation failed: {warnings:?}"
            );
            (snapshot, outputs)
        }
        other => panic!("Settings could not read its preferences: {other:?}"),
    }
}

fn apply(
    session: &mut HeadlessSession,
    launch: &StartedLaunch,
    previous: &Snapshot,
    preferences: Preferences,
) -> Snapshot {
    apply_with_retry(session, launch, previous, preferences, || {})
}

/// Publication may briefly hold the write lock. Retry only that refusal,
/// keeping the same revision so a concurrent preferences edit still fails.
fn apply_with_retry(
    session: &mut HeadlessSession,
    launch: &StartedLaunch,
    previous: &Snapshot,
    preferences: Preferences,
    mut on_retry: impl FnMut(),
) -> Snapshot {
    let mut reply = ask(
        session,
        launch,
        Operation::Apply {
            expected: previous.revision,
            preferences: preferences.clone(),
        },
    );
    session.wait_for(
        "the appearance save to finish after any publication",
        |session| {
            let operation = match &reply {
                Reply::Pending { job } => Operation::Poll { job: *job },
                Reply::Unavailable { reason }
                    if reason.starts_with("Another appearance change is being saved.") =>
                {
                    on_retry();
                    Operation::Apply {
                        expected: previous.revision,
                        preferences: preferences.clone(),
                    }
                }
                _ => return true,
            };
            reply = ask(session, launch, operation);
            false
        },
    );
    match reply {
        Reply::Saved { snapshot } => {
            assert_eq!(snapshot.revision, previous.revision + 1);
            assert_eq!(
                snapshot.preferences, preferences,
                "the generation saved other choices"
            );
            assert_eq!(
                store(session).load().expect("durable preferences"),
                snapshot
            );
            snapshot
        }
        other => panic!("Settings could not save its choices: {other:?}"),
    }
}

fn typography() -> Preferences {
    Preferences {
        accent: Accent::from_rgb([184, 157, 246]),
        text_size: TextSize::from_percent(130),
        interface_font: InterfaceFont::Serif,
        monospace_font: MonospaceFont::Bold,
        ..Preferences::default()
    }
}

/// Apply the real shipped styles through Settings' service, then keep using
/// the same broker-owned client through ordinary delta exchanges. Recovery
/// must never be needed for valid retained art.
#[test]
fn shipped_styles_keep_retained_scenes_and_client_input_without_recovery() {
    seeddesk_test_seal::seal_test!();
    let mut session = start(&Snapshot::default());
    let launch = open_on(&mut session, 0);
    let mut client = session.connect_launch(&launch);
    client.create_window(&mut session, "Settings", (600, 400), None);
    let id = session.window_id("Settings");
    let pid = session.generation_process_id();
    let token = session.runtime.active_generation.activation_token.clone();
    let mut saved = query(&mut session, &launch).0;
    for name in [
        "original",
        "conversation-pit",
        "conversation-pit",
        "paper",
        "sci-fi",
        "conversation-pit",
        "original",
    ] {
        let mut preferences = saved.preferences.clone();
        preferences.theme = visual::theme::ThemeName::new(name).unwrap();
        saved = apply(&mut session, &launch, &saved, preferences);
        // Saving finishes on the publisher, before the generation's reader
        // necessarily sees it. Observe adoption at a normal event boundary
        // before starting the manual settling interval.
        session.wait_for(
            "the running generation to adopt the saved style",
            |session| {
                query(session, &launch);
                let inventory = session.ui_inventory();
                let adopted = inventory
                    .sources
                    .iter()
                    .flat_map(|source| &source.nodes)
                    .filter_map(|node| match &node.value {
                        Some(crate::widget_inspection::WidgetValue::Resource {
                            namespace,
                            identity,
                            complete: true,
                            ..
                        }) if namespace == "appearance.adopted" => Some(identity),
                        _ => None,
                    })
                    .collect::<Vec<_>>();
                // The Settings window can cover one output's background; only
                // visible backgrounds expose the shared Client's observation.
                !adopted.is_empty()
                    && adopted.iter().all(|identity| {
                        serde_json::from_str::<Snapshot>(identity).is_ok_and(|value| value == saved)
                    })
            },
        );
        // Move only the manual clock, past appearance settling and the
        // longest shipped arrival transition, before testing client input.
        session.advance(Duration::from_secs(1));
        let point = middle(session.client_rectangle(id));
        session.move_pointer(point);
        // A theme's pointer trail draws where the pointer moved until it has
        // faded; the art a resting pointer leaves is what must stay retained.
        session.advance(Duration::from_secs(1));
        let before = session.runtime.wayland.desktop_snapshot();
        if name == "original" {
            assert!(before.appearance.gpu_scene.scene_boxes.is_empty());
        } else if matches!(name, "conversation-pit" | "sci-fi" | "kintsugi" | "vitrail") {
            assert!(
                !before.appearance.gpu_scene.scene_boxes.is_empty(),
                "{name}: visible skin was flattened"
            );
            assert!(
                !before.appearance.gpu_scene.capture_boxes.is_empty(),
                "{name}: capture skin was flattened"
            );
        }
        session.move_pointer(Point {
            x: point.x + 1.0,
            y: point.y + 1.0,
        });
        let after = session.runtime.wayland.desktop_snapshot();
        assert_eq!(
            before.scene_id, after.scene_id,
            "{name}: motion changed retained art"
        );
        assert_eq!(before.capture_scene_id, after.capture_scene_id);
        assert_eq!(before.scene, after.scene);
        assert_eq!(before.capture_scene, after.capture_scene);
        client.forget_events(&mut session);
        session.click(point);
        session.roundtrip(&mut client);
        assert!(
            client.last_press().is_some(),
            "{name}: the client lost clicks"
        );
        let keys = client.keys().len();
        session.key(keys::A, true);
        session.key(keys::A, false);
        session.roundtrip(&mut client);
        assert_eq!(
            &client.keys()[keys..],
            &[(keys::A, true), (keys::A, false)],
            "{name}: the client lost typing"
        );
        session.advance(Duration::from_secs(2));
        assert!(
            session.generation_failure().is_none(),
            "{name}: a valid style failed"
        );
        assert!(session.runtime.desktop_recovery.is_none());
        assert_eq!(
            session.generation_process_id(),
            pid,
            "{name}: the worker was replaced"
        );
        assert_eq!(session.runtime.active_generation.activation_token, token);
        assert_eq!(session.window_id("Settings"), id);
        assert_eq!(
            query(&mut session, &launch).0.preferences.theme.as_str(),
            name,
            "{name}: fell back to Original"
        );
    }
}

/// Asks the desktop for its controls right now, behind whatever it is still
/// answering, and requires the answer once nothing is left to answer: an
/// event the broker loses on the way never comes back.
#[track_caller]
fn require_an_answered_inventory(session: &mut HeadlessSession, context: &str) {
    let (received, _reader) = session.runtime.request_ui_inventory();
    session.settle();
    match received.try_recv() {
        Ok(GenerationControlResponse::Inventory { .. }) => {}
        Ok(GenerationControlResponse::Rejected { reason, .. }) => {
            panic!("{context}: the desktop refused to name its controls: {reason}")
        }
        Ok(_) => panic!("{context}: the desktop answered something else"),
        Err(_) => panic!("{context}: the desktop lost an event"),
    }
}

/// An adopted answer that changes the theme changes what the desktop may read
/// of windows and pointer. The event waiting behind it carries the new
/// theme's access, not the old one's, whose answer the broker refuses.
#[test]
fn an_event_waiting_behind_a_theme_change_is_not_lost() {
    seeddesk_test_seal::seal_test!();
    let mut snapshot = Snapshot::default();
    snapshot.preferences.theme = visual::theme::ThemeName::new("sci-fi").unwrap();
    let mut session = start(&snapshot);
    require_an_answered_inventory(&mut session, "sci-fi");
    for name in ["kintsugi", "paper", "concertina", "cyanotype", "original"] {
        let runtime = &mut session.runtime;
        assert!(runtime.wayland.desktop_theme_access.is_some());
        runtime.wayland.desktop_appearance.gpu_scene.theme_hint =
            Some(crate::desktop_protocol::ActiveThemeHint {
                reference: name.into(),
                ..Default::default()
            });
        require_an_answered_inventory(&mut session, name);
    }
}

/// One theme after another, in Settings or a recording: what the desktop is
/// asked while it takes each one in is answered, whatever the asking waits
/// behind.
#[test]
fn many_theme_switches_in_a_row_lose_no_event() {
    seeddesk_test_seal::seal_test!();
    let mut session = start(&Snapshot::default());
    let store = store(&session);
    let mut saved = store.load().unwrap();
    for theme in visual::theme::SHIPPED.iter().chain(visual::theme::SHIPPED) {
        let mut preferences = saved.preferences.clone();
        preferences.theme = visual::theme::ThemeName::new(theme.name).unwrap();
        saved = store.commit(saved.revision, preferences).unwrap();
        let guard = seeddesk_test_seal::hang_guard::deadline(HANG_GUARD);
        loop {
            session.turn(Some(Duration::from_millis(10)));
            // The desktop takes the saved theme in with whatever it is told
            // next; the question waits right behind that.
            session
                .runtime
                .dispatch_desktop_event(DesktopEvent::StateChanged);
            require_an_answered_inventory(&mut session, theme.name);
            let appearance = &session.runtime.wayland.desktop_appearance;
            let shown = appearance.gpu_scene.theme_hint.as_ref();
            if shown.is_some_and(|hint| hint.reference == theme.name) {
                break;
            }
            assert!(
                !seeddesk_test_seal::hang_guard::passed(guard),
                "the desktop never showed {}",
                theme.name
            );
        }
    }
}

#[test]
fn a_busy_appearance_writer_keeps_preferences_until_the_apply_retry_commits_once() {
    use seeddesk_core::lock_diagnostics::{CrossProcessLockPurpose, HeldFlock, LockMode};
    seeddesk_test_seal::seal_test!();
    let previous = Snapshot::default();
    let mut session = start(&previous);
    let launch = open_on(&mut session, 0);
    let store = store(&session);
    store.prepare().unwrap();
    let file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(store.directory.join("write.lock"))
        .unwrap();
    let mut held = Some(
        HeldFlock::acquire(
            file,
            LockMode::Exclusive,
            false,
            CrossProcessLockPurpose::AppearancePreferencesWrite,
        )
        .unwrap()
        .expect("the fixture waits for the appearance writer"),
    );
    let mut refused = false;
    let saved = apply_with_retry(&mut session, &launch, &previous, typography(), || {
        if held.is_some() {
            let unchanged = store.load().unwrap();
            assert_eq!(unchanged.revision, previous.revision);
            assert_eq!(unchanged.preferences, previous.preferences);
            refused = true;
            drop(held.take());
        }
    });
    assert!(
        refused,
        "the held writer must refuse Apply before it is released"
    );
    assert_eq!(saved.revision, previous.revision + 1);
    assert_eq!(query(&mut session, &launch).0, saved);
}

/// Exercise the escape route with an invalid drawing, independently of which
/// shipped skins currently draw correctly. Repeated deliberate changes must
/// each recover, while the client's window and input connection survive.
#[test]
fn invalid_skin_drawing_recovers_original_repeatedly_and_preserves_client_input() {
    use crate::desktop_protocol::SceneBox;
    use crate::generation_primitives::builders;
    seeddesk_test_seal::seal_test!();
    let mut session = start(&Snapshot::default());
    session.expect_generation_failures();
    let launch = open_on(&mut session, 0);
    let mut client = session.connect_launch(&launch);
    client.create_window(&mut session, "Settings", (600, 400), None);
    let id = session.window_id("Settings");
    let registry = session.runtime.active_generation.candidate_id.clone();
    for _ in 0..2 {
        let pid = session.generation_process_id();
        let token = session.runtime.active_generation.activation_token.clone();
        let previous = store(&session).load().unwrap();
        let mut preferences = typography();
        preferences.theme = visual::theme::ThemeName::new("conversation-pit").unwrap();
        store(&session)
            .commit(previous.revision, preferences.clone())
            .unwrap();
        let before = session.runtime.wayland.desktop_snapshot();
        let mut invalid = before.clone();
        invalid.appearance.gpu_scene.scene_boxes = vec![SceneBox {
            solid_elements_before: u32::MAX,
            value: builders::shaped_box(
                SceneRect::from_logical(Rect {
                    x: 0,
                    y: 0,
                    width: 40,
                    height: 40,
                }),
                [20, 20, 20, 255],
            ),
            clip: Vec::new(),
        }];
        let error = session
            .runtime
            .prepare_gpu_migration(&before, invalid)
            .unwrap_err();
        session
            .runtime
            .desktop_generation_failed(&before, "answer", error);
        assert!(
            matches!(
                session.runtime.confirm_active_generation(&registry, &token),
                GenerationControlResponse::Rejected { .. }
            ),
            "a failed worker was confirmable during recovery"
        );
        session.wait_for(
            "Original to replace the failed appearance worker",
            |session| {
                session.runtime.desktop_recovery.is_none()
                    && session.generation_failure().is_none()
                    && session.generation_process_id() != pid
            },
        );
        let saved = store(&session).load().unwrap();
        assert!(saved.preferences.theme.is_original());
        assert_eq!(saved.revision, previous.revision + 2);
        preferences.theme = Default::default();
        assert_eq!(
            saved.preferences, preferences,
            "recovery changed unrelated preferences"
        );
        assert_eq!(session.window_id("Settings"), id);
        assert_eq!(session.runtime.active_generation.candidate_id, registry);
        assert_ne!(session.runtime.active_generation.activation_token, token);
        assert!(
            matches!(
                session.runtime.confirm_active_generation(&registry, &token),
                GenerationControlResponse::Rejected { .. }
            ),
            "recovery retained the failed worker's approval identity"
        );
        assert!(matches!(
            session.runtime.confirm_active_generation(
                &registry,
                &session.runtime.active_generation.activation_token
            ),
            GenerationControlResponse::Confirmed { .. }
        ));
        session.click(super::probe::middle(session.client_rectangle(id)));
        let keys = client.keys().len();
        session.key(keys::A, true);
        session.key(keys::A, false);
        session.roundtrip(&mut client);
        assert_eq!(&client.keys()[keys..], &[(keys::A, true), (keys::A, false)]);
        let snapshot = query(&mut session, &launch).0;
        assert!(
            snapshot.preferences.theme.is_original(),
            "Settings did not observe recovery"
        );
    }
}

#[test]
fn a_hung_skin_worker_recovers_original_without_restarting_its_client() {
    seeddesk_test_seal::seal_test!();
    let mut session = start(&Snapshot::default());
    session.clock().opt_in_watchdog(GENERATION_RESPONSE);
    session.expect_generation_failures();
    let launch = open_on(&mut session, 0);
    let mut client = session.connect_launch(&launch);
    client.create_window(&mut session, "Settings", (600, 400), None);
    let id = session.window_id("Settings");
    session.click(super::probe::middle(session.client_rectangle(id)));
    let pid = session.generation_process_id();
    session.roundtrip(&mut client);
    let held_keys = client.keys().len();
    let stopped = session.stop_generation();
    let previous = store(&session).load().unwrap();
    store(&session)
        .commit(
            previous.revision,
            Preferences {
                theme: visual::theme::ThemeName::new("conversation-pit").unwrap(),
                ..previous.preferences
            },
        )
        .unwrap();
    session.key_unanswered(keys::A, true);
    session.key_unanswered(keys::A, false);
    session
        .clock()
        .advance(GENERATION_PROTOCOL_TIMEOUT + Duration::from_secs(1));
    session.turn_until("the stopped worker's exchange to expire", |session| {
        session.generation_failure().is_some()
    });
    session.wait_for("the hung skin worker to recover", |session| {
        session.runtime.desktop_recovery.is_none()
            && session.generation_failure().is_none()
            && session.generation_process_id() != pid
    });
    drop(stopped);
    assert!(store(&session)
        .load()
        .unwrap()
        .preferences
        .theme
        .is_original());
    assert_eq!(session.window_id("Settings"), id);
    session.roundtrip(&mut client);
    assert_eq!(
        &client.keys()[held_keys..],
        &[(keys::A, true), (keys::A, false)],
        "typing held by the failed worker was not delivered exactly once"
    );
    session.click(super::probe::middle(session.client_rectangle(id)));
    let keys = client.keys().len();
    session.key(keys::A, true);
    session.key(keys::A, false);
    session.roundtrip(&mut client);
    assert_eq!(&client.keys()[keys..], &[(keys::A, true), (keys::A, false)]);
}

#[test]
fn a_crashed_skin_worker_recovers_original_and_keeps_its_client_connected() {
    seeddesk_test_seal::seal_test!();
    let mut session = start(&Snapshot::default());
    session.expect_generation_failures();
    let launch = open_on(&mut session, 0);
    let mut client = session.connect_launch(&launch);
    client.create_window(&mut session, "Settings", (600, 400), None);
    let id = session.window_id("Settings");
    let pid = session.generation_process_id();
    let stopped = session.stop_generation();
    let previous = store(&session).load().unwrap();
    store(&session)
        .commit(
            previous.revision,
            Preferences {
                theme: visual::theme::ThemeName::new("conversation-pit").unwrap(),
                ..previous.preferences
            },
        )
        .unwrap();
    // SAFETY: this is this sealed session's own generation process.
    assert_eq!(unsafe { libc::kill(pid, libc::SIGKILL) }, 0);
    session.key_unanswered(keys::A, true);
    session.key_unanswered(keys::A, false);
    session.wait_for("Original to replace the crashed worker", |session| {
        session.runtime.desktop_recovery.is_none()
            && session.generation_failure().is_none()
            && session.runtime.wayland.desktop.worker_identity() != Some(pid as u32)
    });
    drop(stopped);
    assert!(store(&session)
        .load()
        .unwrap()
        .preferences
        .theme
        .is_original());
    assert_eq!(session.window_id("Settings"), id);
    session.click(super::probe::middle(session.client_rectangle(id)));
    session.roundtrip(&mut client);
    let keys = client.keys().len();
    session.key(keys::A, true);
    session.key(keys::A, false);
    session.roundtrip(&mut client);
    assert_eq!(&client.keys()[keys..], &[(keys::A, true), (keys::A, false)]);
}

/// Guards lock-screen security during skin-worker recovery: the replacement generation lacks its
/// predecessor's private state, so the broker keeps the lock curtain and withholds keyboard focus.
#[test]
fn a_skin_worker_recovered_behind_the_lock_screen_keeps_the_screen_locked() {
    seeddesk_test_seal::seal_test!();
    let mut session = start(&Snapshot::default());
    let launch = open_on(&mut session, 0);
    let mut client = session.connect_launch(&launch);
    client.create_window(&mut session, "Settings", (600, 400), None);
    let id = session.window_id("Settings");
    session.click(super::probe::middle(session.client_rectangle(id)));
    session.roundtrip(&mut client);
    session.chord(&[keys::LEFT_META], keys::L);
    session.wait_for("Super+L to lock the screen", |session| {
        session.runtime.wayland.desktop_appearance.lock_screen
    });

    session.expect_generation_failures();
    let pid = session.generation_process_id();
    session.kill_generation();
    let previous = store(&session).load().unwrap();
    store(&session)
        .commit(
            previous.revision,
            Preferences {
                theme: visual::theme::ThemeName::new("conversation-pit").unwrap(),
                ..previous.preferences
            },
        )
        .unwrap();
    session.tap(keys::A);
    session.wait_for("a recovered worker to replace the killed one", |session| {
        session.runtime.desktop_recovery.is_none()
            && session.generation_failure().is_none()
            && session.generation_process_id() != pid
    });
    assert!(
        session.runtime.wayland.desktop_appearance.lock_screen,
        "automatic recovery replaced the lock screen with an unlocked desktop"
    );
    assert_eq!(
        session.runtime.wayland.desktop_appearance.scene_plane,
        ScenePlane::Exclusive
    );
    assert_eq!(session.runtime.wayland.focused_window, None);
    assert!(!session.runtime.wayland.desktop_power.lock_required);
    session.roundtrip(&mut client);
    let typed = client.keys().len();
    session.tap(keys::A);
    session.roundtrip(&mut client);
    assert!(
        client.keys()[typed..].is_empty(),
        "typing behind the recovered lock screen reached a program: {:?}",
        &client.keys()[typed..]
    );
}

#[test]
fn a_transient_failure_on_original_automatically_recovers_window_management() {
    seeddesk_test_seal::seal_test!();
    let saved_original = Snapshot {
        revision: 1,
        preferences: typography(),
        ..Snapshot::default()
    };
    let mut session = start(&saved_original);
    session.expect_generation_failures();
    let launch = open_on(&mut session, 0);
    let mut client = session.connect_launch(&launch);
    client.create_window(&mut session, "Settings", (600, 400), None);
    let id = session.window_id("Settings");
    let pid = session.generation_process_id();
    let token = session.runtime.active_generation.activation_token.clone();

    let before = session.runtime.wayland.desktop_snapshot();
    session.runtime.desktop_generation_failed(
        &before,
        "answer",
        anyhow!("injected transient failure in Original"),
    );
    session.wait_for(
        "a fresh Original worker to replace the failed one",
        |session| {
            session.runtime.desktop_recovery.is_none()
                && session.generation_failure().is_none()
                && session.generation_process_id() != pid
        },
    );

    assert_eq!(
        store(&session).load().unwrap(),
        saved_original,
        "Original recovery must keep saved preferences and revision untouched"
    );
    assert!(!session.runtime.desktop_recovery_state.notice_active());
    assert_eq!(
        session.runtime.desktop_recovery_state.attempts_in_burst(),
        1
    );
    assert_ne!(session.runtime.active_generation.activation_token, token);
    assert_eq!(session.window_id("Settings"), id);

    // Client input and generation-driven window management both work again
    // without a manual Super+W reload.
    session.click(super::probe::middle(session.client_rectangle(id)));
    session.roundtrip(&mut client);
    let keys = client.keys().len();
    session.key(keys::A, true);
    session.key(keys::A, false);
    session.roundtrip(&mut client);
    assert_eq!(&client.keys()[keys..], &[(keys::A, true), (keys::A, false)]);

    session.chord(&[keys::LEFT_META], keys::L);
    session.wait_for(
        "Super+L to lock the screen on the recovered Original worker",
        |session| session.runtime.wayland.desktop_appearance.lock_screen,
    );
}

#[test]
fn a_repeating_original_failure_stops_at_the_retry_bound_and_draws_the_broker_notice() {
    seeddesk_test_seal::seal_test!();
    let mut session = start(&Snapshot::default());
    session.enable_software_rendering();
    session.expect_generation_failures();
    let candidate = session.stage_generation(Bundle {
        desktop: "original-recovery-reload",
        applications: "",
    });
    session.select_canonical(&candidate);

    let launch = open_on(&mut session, 0);
    let mut client = session.connect_launch(&launch);
    client.create_window(&mut session, "Settings", (600, 400), None);
    let id = session.window_id("Settings");
    let baseline = session.render_output("Virtual-1");

    for expected_attempt in 1..=MAX_AUTOMATIC_DESKTOP_RECOVERIES {
        let pid = session.generation_process_id();
        let before = session.runtime.wayland.desktop_snapshot();
        session.runtime.desktop_generation_failed(
            &before,
            "answer",
            anyhow!("repeating Original failure #{expected_attempt}"),
        );
        session.wait_for("bounded automatic recovery on Original", |session| {
            session.runtime.desktop_recovery.is_none()
                && session.generation_failure().is_none()
                && session.generation_process_id() != pid
        });
        assert_eq!(
            session.runtime.desktop_recovery_state.attempts_in_burst(),
            expected_attempt
        );
        assert!(!session.runtime.desktop_recovery_state.notice_active());
    }

    let exhausted_pid = session.generation_process_id();
    let before = session.runtime.wayland.desktop_snapshot();
    session.runtime.desktop_generation_failed(
        &before,
        "answer",
        anyhow!("deterministic Original failure past retry bound"),
    );
    for _ in 0..3 {
        session.settle();
    }
    assert!(session.runtime.desktop_recovery.is_none());
    assert!(session.generation_failure().is_some());
    assert_eq!(session.generation_process_id(), exhausted_pid);
    assert!(session.runtime.desktop_recovery_state.notice_active());
    assert_eq!(store(&session).load().unwrap().revision, 0);

    // The broker composes its high-contrast fallback notice on both unscaled
    // and scaled outputs without restarting applications.
    let failure_accent = seeddesk_ui::appearance::theme::shell::ShellStatus::ORIGINAL
        .critical
        .premultiplied();
    let panel_fill = seeddesk_ui::appearance::theme::shell::ShellPalette::ORIGINAL
        .notification
        .premultiplied();
    for output_name in ["Virtual-1", "Virtual-2"] {
        let rendered = session.render_output(output_name);
        let top_band_pixels = &rendered.pixels.as_chunks::<4>().0
            [..(rendered.identity.width as usize) * (rendered.identity.height as usize / 3)];
        let accent_pixels = top_band_pixels
            .iter()
            .filter(|pixel| **pixel == failure_accent)
            .count();
        let panel_pixels = top_band_pixels
            .iter()
            .filter(|pixel| **pixel == panel_fill)
            .count();
        let bright_text_pixels = top_band_pixels
            .iter()
            .filter(|pixel| {
                pixel[0] >= 150 && pixel[1] >= 150 && pixel[2] >= 150 && pixel[3] == 255
            })
            .count();
        assert!(
            accent_pixels > 0 && panel_pixels > 0 && bright_text_pixels > 0,
            "{output_name}: broker recovery notice did not compose visibly (accent={accent_pixels}, panel={panel_pixels}, text={bright_text_pixels})"
        );
    }
    assert_ne!(session.render_output("Virtual-1").pixels, baseline.pixels);
    assert_eq!(session.window_id("Settings"), id);

    session.press_reload();
    assert!(session.generation_failure().is_none());
    assert!(!session.runtime.desktop_recovery_state.notice_active());
    assert_eq!(
        session.runtime.desktop_recovery_state.attempts_in_burst(),
        0
    );
    let after_reload = session.render_output("Virtual-1");
    let remaining_accent = after_reload.pixels.as_chunks::<4>().0
        [..(after_reload.identity.width as usize) * (after_reload.identity.height as usize / 3)]
        .iter()
        .filter(|pixel| **pixel == failure_accent)
        .count();
    assert_eq!(
        remaining_accent, 0,
        "broker recovery notice remained on screen after manual reload"
    );

    let pid_after_reload = session.generation_process_id();
    let before = session.runtime.wayland.desktop_snapshot();
    session.runtime.desktop_generation_failed(
        &before,
        "answer",
        anyhow!("failure after manual reload reset"),
    );
    session.wait_for("recovery after manual reload reset", |session| {
        session.runtime.desktop_recovery.is_none()
            && session.generation_failure().is_none()
            && session.generation_process_id() != pid_after_reload
    });
    assert_eq!(
        session.runtime.desktop_recovery_state.attempts_in_burst(),
        1
    );

    session.advance(DESKTOP_RECOVERY_STABLE_WINDOW);
    let pid_after_stable = session.generation_process_id();
    let before = session.runtime.wayland.desktop_snapshot();
    session.runtime.desktop_generation_failed(
        &before,
        "answer",
        anyhow!("failure after stability window"),
    );
    session.wait_for("recovery after stability window reset", |session| {
        session.runtime.desktop_recovery.is_none()
            && session.generation_failure().is_none()
            && session.generation_process_id() != pid_after_stable
    });
    assert_eq!(
        session.runtime.desktop_recovery_state.attempts_in_burst(),
        1,
        "stability window must reset the recovery burst counter before counting the new recovery"
    );

    session.click(super::probe::middle(session.client_rectangle(id)));
    session.roundtrip(&mut client);
    let keys = client.keys().len();
    session.key(keys::A, true);
    session.key(keys::A, false);
    session.roundtrip(&mut client);
    assert_eq!(&client.keys()[keys..], &[(keys::A, true), (keys::A, false)]);
}

#[test]
fn original_recovery_and_exhaustion_behind_the_lock_screen_preserve_lock_exclusivity() {
    seeddesk_test_seal::seal_test!();
    let mut session = start(&Snapshot::default());
    let candidate = session.stage_generation(Bundle {
        desktop: "locked-original-reload",
        applications: "",
    });
    session.select_canonical(&candidate);
    let launch = open_on(&mut session, 0);
    let mut client = session.connect_launch(&launch);
    client.create_window(&mut session, "Settings", (600, 400), None);
    let id = session.window_id("Settings");
    session.click(super::probe::middle(session.client_rectangle(id)));
    session.roundtrip(&mut client);

    session.chord(&[keys::LEFT_META], keys::L);
    session.wait_for("Super+L to lock the screen", |session| {
        session.runtime.wayland.desktop_appearance.lock_screen
    });

    session.expect_generation_failures();
    let pid = session.generation_process_id();
    session.kill_generation();
    session.tap(keys::A);
    session.wait_for(
        "locked Original worker to recover automatically",
        |session| {
            session.runtime.desktop_recovery.is_none()
                && session.generation_failure().is_none()
                && session.generation_process_id() != pid
        },
    );
    assert!(session.runtime.wayland.desktop_appearance.lock_screen);
    assert_eq!(
        session.runtime.wayland.desktop_appearance.scene_plane,
        ScenePlane::Exclusive
    );
    assert_eq!(session.runtime.wayland.focused_window, None);
    assert!(!session.runtime.wayland.desktop_power.lock_required);

    // Exhausting recovery keeps lock protection active and refuses to compose any unlocked notice
    // overlay over the lock screen.
    session.spend_automatic_recovery_budget();
    let exhausted_pid = session.generation_process_id();
    session.kill_generation();
    session.tap(keys::A);
    session.wait_for("locked recovery exhaustion", |session| {
        session.runtime.desktop_recovery.is_none()
            && session.generation_failure().is_some()
            && session.runtime.desktop_recovery_state.notice_active()
    });
    assert_eq!(session.generation_process_id(), exhausted_pid);
    assert!(session.runtime.wayland.desktop_appearance.lock_screen);
    assert_eq!(
        session.runtime.wayland.desktop_appearance.scene_plane,
        ScenePlane::Exclusive
    );
    assert!(
        session.runtime.wayland.desktop_power.lock_required,
        "stopping recovery behind a lock screen must keep lock_required enforced"
    );
    assert_eq!(session.runtime.wayland.focused_window, None);
    let grid = crate::scene::OutputGrid::unscaled(session.layout()[0]);
    let warning = seeddesk_ui::appearance::theme::shell::ShellStatus::ORIGINAL
        .warning
        .premultiplied();
    let critical = seeddesk_ui::appearance::theme::shell::ShellStatus::ORIGINAL
        .critical
        .premultiplied();
    let (elements, _) = session
        .runtime
        .desktop_recovery_state
        .notice_for_grid(grid, true, true)
        .expect("a failed desktop behind the lock screen still shows the fixed failure plate");
    assert_eq!(
        elements.len(),
        1,
        "only the failure plate — never the unlocked recovery notice — may compose over a locked session"
    );
    assert!(
        elements[0]
            .image
            .pixels
            .as_chunks::<4>()
            .0
            .contains(&warning),
        "the locked failure element must be the amber failure plate"
    );
    assert!(
        elements[0]
            .image
            .pixels
            .as_chunks::<4>()
            .0
            .iter()
            .all(|pixel| *pixel != critical),
        "broker recovery notice must never compose over a locked session"
    );
    session.roundtrip(&mut client);
    let typed = client.keys().len();
    session.tap(keys::A);
    session.roundtrip(&mut client);
    assert!(
        client.keys()[typed..].is_empty(),
        "typing while recovery is exhausted behind the lock screen reached a program"
    );

    session.press_reload();
    assert!(session.generation_failure().is_none());
    assert!(!session.runtime.desktop_recovery_state.notice_active());
    assert!(session.runtime.wayland.desktop_appearance.lock_screen);
    assert_eq!(
        session.runtime.wayland.desktop_appearance.scene_plane,
        ScenePlane::Exclusive
    );
    assert_eq!(session.runtime.wayland.focused_window, None);
    assert!(!session.runtime.wayland.desktop_power.lock_required);
}

fn color_y_bounds_in(
    frame: &super::software_rendering::SoftwareFrame,
    color: [u8; 4],
    x_range: std::ops::Range<usize>,
    max_y: usize,
) -> Option<(usize, usize)> {
    let width = frame.identity.width as usize;
    let x0 = x_range.start.min(width);
    let x1 = x_range.end.min(width);
    let limit = max_y.min(frame.identity.height as usize);
    let mut min_y = None;
    let mut max_seen = None;
    let chunks = frame.pixels.as_chunks::<4>().0;
    for y in 0..limit {
        let row = &chunks[y * width + x0..y * width + x1];
        if row.contains(&color) {
            min_y.get_or_insert(y);
            max_seen = Some(y);
        }
    }
    min_y.zip(max_seen)
}

#[test]
fn a_failed_desktop_shows_that_signs_cannot_be_checked_until_a_desktop_answers_again() {
    seeddesk_test_seal::seal_test!();
    let mut session = start(&Snapshot::default());
    session.enable_software_rendering();
    session.expect_generation_failures();
    let candidate = session.stage_generation(Bundle {
        desktop: "failure-plate-recovery",
        applications: "",
    });
    session.select_canonical(&candidate);

    let launch = open_on(&mut session, 0);
    let mut client = session.connect_launch(&launch);
    client.create_window(&mut session, "Settings", (600, 400), None);
    let warning = seeddesk_ui::appearance::theme::shell::ShellStatus::ORIGINAL
        .warning
        .premultiplied();
    let critical = seeddesk_ui::appearance::theme::shell::ShellStatus::ORIGINAL
        .critical
        .premultiplied();

    // Fail the desktop once; right after the call, before any loop turn, the
    // broker exposes exactly one element — the fixed failure plate.
    let pid = session.generation_process_id();
    let before = session.runtime.wayland.desktop_snapshot();
    session.runtime.desktop_generation_failed(
        &before,
        "answer",
        anyhow!("single failure for plate check"),
    );
    let grid = session.runtime.virtual_outputs[&0].grid();
    let (elements, _) = session
        .runtime
        .desktop_recovery_state
        .notice_for_grid(grid, true, false)
        .expect("failure plate must appear immediately on desktop failure");
    assert_eq!(elements.len(), 1);
    assert!(elements[0]
        .image
        .pixels
        .as_chunks::<4>()
        .0
        .contains(&warning));
    assert!(elements[0]
        .image
        .pixels
        .as_chunks::<4>()
        .0
        .iter()
        .all(|pixel| *pixel != critical));

    session.wait_for("automatic recovery clears failure plate", |session| {
        session.runtime.desktop_recovery.is_none()
            && session.generation_failure().is_none()
            && session.generation_process_id() != pid
    });
    assert!(session
        .runtime
        .desktop_recovery_state
        .notice_for_grid(grid, session.generation_failure().is_some(), false)
        .is_none());
    let recovered = session.render_output("Virtual-1");
    assert_eq!(
        color_y_bounds_in(
            &recovered,
            warning,
            0..recovered.identity.width as usize,
            recovered.identity.height as usize / 3,
        ),
        None,
        "failure plate remained in the top band after automatic recovery"
    );

    session.spend_automatic_recovery_budget();
    let before = session.runtime.wayland.desktop_snapshot();
    session.runtime.desktop_generation_failed(
        &before,
        "answer",
        anyhow!("exhausted failure for plate check"),
    );
    session.wait_for("recovery notice and failure plate active", |session| {
        session.runtime.desktop_recovery.is_none()
            && session.generation_failure().is_some()
            && session.runtime.desktop_recovery_state.notice_active()
    });
    let mut checked_spans = Vec::new();
    for (output_key, output_name) in [(0, "Virtual-1"), (1, "Virtual-2")] {
        let output_grid = session.runtime.virtual_outputs[&output_key].grid();
        let (elements, _) = session
            .runtime
            .desktop_recovery_state
            .notice_for_grid(output_grid, true, false)
            .expect("both recovery notice and failure plate");
        assert_eq!(elements.len(), 2);
        assert!(
            elements[1].rectangle.y > elements[0].rectangle.y + elements[0].rectangle.height,
            "{output_name}: failure plate rect {:?} must stand below notice rect {:?}",
            elements[1].rectangle,
            elements[0].rectangle
        );
        let notice_w = elements[0].image.width as usize;
        let plate_w = elements[1].image.width as usize;
        let width = output_grid.device_width as usize;
        let notice_x = (width - notice_w) / 2..((width - notice_w) / 2 + notice_w);
        let plate_x = (width - plate_w) / 2..((width - plate_w) / 2 + plate_w);
        checked_spans.push((output_name, notice_x.clone(), plate_x.clone()));

        let rendered = session.render_output(output_name);
        let top_limit = rendered.identity.height as usize / 2;
        let notice_band = color_y_bounds_in(&rendered, critical, notice_x, top_limit)
            .unwrap_or_else(|| panic!("{output_name}: missing recovery notice"));
        let plate_band = color_y_bounds_in(&rendered, warning, plate_x, top_limit)
            .unwrap_or_else(|| panic!("{output_name}: missing failure plate"));
        assert!(
            plate_band.0 > notice_band.1,
            "{output_name}: failure plate ({plate_band:?}) must stand below the recovery notice ({notice_band:?})"
        );
    }

    // A public capture leaves the broker's failure plate out.
    let public_capture = session
        .runtime
        .test_desktop_capture_pixels(session.layout()[0], true)
        .expect("public capture during desktop failure");
    assert!(
        !public_capture.2.as_chunks::<4>().0.contains(&warning),
        "public capture must omit the failure plate"
    );

    session.press_reload();
    assert!(session.generation_failure().is_none());
    assert!(session
        .runtime
        .desktop_recovery_state
        .notice_for_grid(grid, false, false)
        .is_none());
    for (output_name, notice_x, plate_x) in checked_spans {
        let rendered = session.render_output(output_name);
        let top_limit = rendered.identity.height as usize / 2;
        assert_eq!(
            color_y_bounds_in(&rendered, warning, plate_x, top_limit),
            None
        );
        assert_eq!(
            color_y_bounds_in(&rendered, critical, notice_x, top_limit),
            None
        );
    }
}

#[test]
fn a_failed_desktop_behind_the_lock_screen_still_shows_the_plate() {
    const WINDOW_COLOR: [u8; 4] = [240, 20, 220, 255];

    seeddesk_test_seal::seal_test!();
    let mut session = start(&Snapshot::default());
    session.enable_software_rendering();
    let candidate = session.stage_generation(Bundle {
        desktop: "locked-failure-plate",
        applications: "",
    });
    session.select_canonical(&candidate);
    let launch = open_on(&mut session, 0);
    let mut client = session.connect_launch(&launch);
    let window = client.create_window(&mut session, "Settings", (600, 400), None);
    client.draw_solid(&mut session, window, WINDOW_COLOR);
    let id = session.window_id("Settings");
    session.click(super::probe::middle(session.client_rectangle(id)));
    session.roundtrip(&mut client);
    assert!(
        session
            .render_output("Virtual-1")
            .pixels
            .as_chunks::<4>()
            .0
            .contains(&WINDOW_COLOR),
        "the Settings window's distinctive colour must be visible before locking"
    );

    session.chord(&[keys::LEFT_META], keys::L);
    session.wait_for("Super+L to lock the screen", |session| {
        session.runtime.wayland.desktop_appearance.lock_screen
    });

    session.expect_generation_failures();
    session.spend_automatic_recovery_budget();
    session.kill_generation();
    session.tap(keys::A);
    session.wait_for("locked recovery exhaustion with failure plate", |session| {
        session.runtime.desktop_recovery.is_none()
            && session.generation_failure().is_some()
            && session.runtime.desktop_recovery_state.notice_active()
    });
    assert!(session.runtime.wayland.desktop_appearance.lock_screen);
    assert!(session.runtime.wayland.desktop_power.lock_required);
    assert_eq!(
        session.runtime.wayland.desktop_appearance.scene_plane,
        ScenePlane::Exclusive
    );
    assert_eq!(session.runtime.wayland.focused_window, None);

    let warning = seeddesk_ui::appearance::theme::shell::ShellStatus::ORIGINAL
        .warning
        .premultiplied();
    let critical = seeddesk_ui::appearance::theme::shell::ShellStatus::ORIGINAL
        .critical
        .premultiplied();
    for output_name in ["Virtual-1", "Virtual-2"] {
        let rendered = session.render_output(output_name);
        let width = rendered.identity.width as usize;
        let top_limit = rendered.identity.height as usize / 3;
        assert!(
            color_y_bounds_in(&rendered, warning, 0..width, top_limit).is_some(),
            "{output_name}: failure plate did not compose over the locked screen"
        );
        assert_eq!(
            color_y_bounds_in(&rendered, critical, 0..width, top_limit),
            None,
            "{output_name}: unlocked recovery notice composed over the locked screen"
        );
        assert!(
            !rendered.pixels.as_chunks::<4>().0.contains(&WINDOW_COLOR),
            "{output_name}: client window pixels leaked into the locked failed-desktop frame"
        );
    }

    assert!(
        session
            .runtime
            .test_desktop_capture_pixels(session.layout()[0], true)
            .is_err(),
        "public capture must stay refused and yield no window pixels while locked"
    );

    session.roundtrip(&mut client);
    let typed = client.keys().len();
    session.tap(keys::A);
    session.roundtrip(&mut client);
    assert!(
        client.keys()[typed..].is_empty(),
        "typing behind the locked failed desktop reached a program"
    );
}

#[test]
fn a_failure_before_the_lock_screen_answers_keeps_rendering_blocked() {
    use crate::desktop_protocol::{GpuScene, SceneBox, SceneRect};
    use crate::generation_primitives::builders;

    seeddesk_test_seal::seal_test!();
    let mut session = start(&Snapshot::default());
    session.enable_software_rendering();
    let launch = open_on(&mut session, 0);
    let mut client = session.connect_launch(&launch);
    let window = client.create_window(&mut session, "Settings", (600, 400), None);
    client.draw_solid(&mut session, window, [240, 20, 220, 255]);
    session.render_output("Virtual-1");

    session.expect_generation_failures();
    session.spend_automatic_recovery_budget();

    // Fail the desktop on the Super+L answer itself, before any lock screen
    // has been adopted: `keep_proposed_lock` raises `lock_required` while
    // `lock_screen` stays false.
    session.key(keys::LEFT_META, true);
    let fixture = session
        .directory()
        .join("config/seeddesk/gpu-scene-fixture.json");
    fs::create_dir_all(fixture.parent().unwrap()).unwrap();
    let scene = GpuScene {
        scene_boxes: vec![SceneBox {
            solid_elements_before: u32::MAX,
            value: builders::shaped_box(
                SceneRect {
                    x: 0,
                    y: 0,
                    width: 64 * 1024,
                    height: 64 * 1024,
                },
                [255, 0, 0, 255],
            ),
            clip: Vec::new(),
        }],
        ..GpuScene::default()
    };
    seeddesk_atomic_file::write(
        &fixture,
        serde_json::to_vec(&serde_json::json!({ "scene": scene })).unwrap(),
    )
    .unwrap();
    session.key(keys::L, true);
    session.key(keys::L, false);
    session.key(keys::LEFT_META, false);

    assert!(session.generation_failure().is_some());
    assert!(session.runtime.wayland.desktop_power.lock_required);
    assert!(!session.runtime.wayland.desktop_appearance.lock_screen);
    assert!(
        session.runtime.rendering_blocked_by_lock(),
        "a failed desktop with lock_required before any lock screen answered must stay blocked from rendering"
    );
    assert!(
        session.try_submit_render("Virtual-1", None).is_err(),
        "rendering must remain refused while lock_screen has not been answered"
    );
    let _ = fs::remove_file(&fixture);
}

fn published_typography(session: &HeadlessSession) -> bool {
    let settings = &session.runtime.wayland.desktop_appearance.x_settings;
    settings.get("Gtk/FontName") == Some(&DesktopXSetting::String("DejaVu Serif 10".into()))
        && settings.get("Gdk/UnscaledDPI") == Some(&DesktopXSetting::Integer(96 * 1024 * 130 / 100))
        && settings.get("Xft/DPI")
            == Some(&DesktopXSetting::DeviceScaledInteger(96 * 1024 * 130 / 100))
        && settings.get("Gtk/DecorationLayout")
            == Some(&DesktopXSetting::String(":minimize,maximize,close".into()))
}

#[test]
fn applied_settings_emit_exact_changes_on_activated_private_buses() {
    use crate::dbus::{Message, Value};
    const SERVICE: &str = "org.freedesktop.portal.Desktop";
    const PATH: &str = "/org/freedesktop/portal/desktop";
    const SETTINGS: &str = "org.freedesktop.portal.Settings";
    seeddesk_test_seal::seal_test!();
    let mut session = start(&Snapshot::default());
    let launch = open_on(&mut session, 0);
    // Settings (1280x800) would occlude display 0's background where adoption is read, and closing
    // it at once lets the later press launch a fresh Settings instance.
    let mut first = session.connect_launch(&launch);
    let window = first.create_window(&mut session, "Settings", (1280, 800), None);
    first.close_window(&mut session, window);
    // Startup installs GTK's generated theme asynchronously. Wait for its
    // canonical publication before activating the portal, so its initial
    // installed-setting baseline cannot change during the typography edit.
    let mut initial_theme = None;
    session.wait_for("the startup GTK theme publication", |session| {
        // Give the generation an event to consume the completed worker;
        // merely observing a snapshot leaves the manual clock frozen.
        query(session, &launch);
        initial_theme = match session
            .runtime
            .wayland
            .desktop_appearance
            .x_settings
            .get("Net/ThemeName")
        {
            Some(DesktopXSetting::String(name)) if name.starts_with("SeedDesk-") => {
                Some(name.clone())
            }
            _ => None,
        };
        initial_theme.is_some()
    });
    let bus = session.private_bus(&launch);
    let mut client = bus.client();
    let read = |client: &mut super::bus_client::BusClient, namespace: &str, key: &str| {
        client.call_ok(
            Message::call(SERVICE, PATH, SETTINGS, "ReadOne")
                .with_body(vec![Value::Str(namespace.into()), Value::Str(key.into())]),
        )
    };
    assert_eq!(
        read(&mut client, "org.gnome.desktop.interface", "gtk-theme"),
        vec![Value::Variant(Box::new(Value::Str(initial_theme.unwrap())))]
    );
    assert_eq!(
        read(&mut client, "org.gnome.desktop.interface", "font-name"),
        vec![Value::Variant(Box::new(Value::Str("Sans 10".into())))]
    );
    client.subscribe("type='signal',sender='org.freedesktop.portal.Desktop',path='/org/freedesktop/portal/desktop',interface='org.freedesktop.portal.Settings',member='SettingChanged'");
    let wanted = vec![
        (
            "org.freedesktop.appearance",
            "accent-color",
            Value::Struct(vec![
                Value::Double(184.0 / 255.0),
                Value::Double(157.0 / 255.0),
                Value::Double(246.0 / 255.0),
            ]),
        ),
        (
            "org.gnome.desktop.interface",
            "font-name",
            Value::Str("DejaVu Serif 10".into()),
        ),
        (
            "org.gnome.desktop.interface",
            "monospace-font-name",
            Value::Str("DejaVu Sans Mono Bold 11".into()),
        ),
        (
            "org.gnome.desktop.interface",
            "text-scaling-factor",
            Value::Double(1.3),
        ),
    ];
    let saved = apply(&mut session, &launch, &Snapshot::default(), typography());
    let mut seen = Vec::new();
    session.wait_for(
        "the existing activated portal's four exact changed settings",
        |session| {
            query(session, &launch);
            for signal in client.take_signals(|message| message.is(SETTINGS, "SettingChanged")) {
                assert_eq!(signal.path.as_deref(), Some(PATH));
                let [Value::Str(namespace), Value::Str(key), Value::Variant(value)] =
                    signal.body.as_slice()
                else {
                    panic!("malformed setting signal: {:?}", signal.body)
                };
                let expected = wanted
                    .iter()
                    .find(|(ns, name, _)| *ns == namespace.as_str() && *name == key.as_str())
                    .unwrap_or_else(|| panic!("a different setting changed: {namespace}/{key}"));
                assert_eq!(value.as_ref(), &expected.2);
                let identity = (namespace.clone(), key.clone());
                assert!(
                    !seen.contains(&identity),
                    "a duplicate signal cannot supply a missing setting"
                );
                seen.push(identity);
            }
            seen.len() == wanted.len() && published_typography(session)
        },
    );
    let mut all = wanted;
    all.extend([
        (
            "org.freedesktop.appearance",
            "color-scheme",
            Value::Uint32(1),
        ),
        (
            "org.gnome.desktop.wm.preferences",
            "button-layout",
            Value::Str(":minimize,maximize,close".into()),
        ),
    ]);
    for (namespace, key, value) in &all {
        assert_eq!(
            read(&mut client, namespace, key),
            vec![Value::Variant(Box::new(value.clone()))]
        );
    }
    // A stale mutation is answered terminally. A read barrier on the same
    // portal checks that it still serves the accepted choices, not merely
    // that a signal happened at some earlier point in this process's life.
    assert!(matches!(
        finish(
            &mut session,
            &launch,
            Operation::Apply {
                expected: 0,
                preferences: Preferences::default(),
            }
        ),
        Reply::Unavailable { .. }
    ));
    assert_eq!(query(&mut session, &launch).0, saved);
    for (namespace, key, value) in &all {
        assert_eq!(
            read(&mut client, namespace, key),
            vec![Value::Variant(Box::new(value.clone()))]
        );
    }
    // The actual adoption above starts the shared target-settling interval.
    // A fresh press before it ends must not open an old-geometry target.
    session.secondary_click(middle(session.layout()[1]));
    assert!(Inventory {
        inventory: session.ui_inventory()
    }
    .all(|node| node.label == "Change background")
    .is_empty());
    session.advance(visual::TARGET_SETTLE);
    session.wait_for("the adopted generation targets to settle", |session| {
        let inventory = session.ui_inventory();
        let resources = inventory
            .sources
            .iter()
            .flat_map(|source| &source.nodes)
            .filter_map(|node| match &node.value {
                Some(crate::widget_inspection::WidgetValue::Resource {
                    namespace,
                    identity,
                    incarnation,
                    complete: true,
                }) if namespace == "appearance.adopted" => Some((identity, incarnation)),
                _ => None,
            })
            .collect::<Vec<_>>();
        resources.len() == 2
            && resources.iter().all(|(identity, incarnation)| {
                incarnation.as_str() == "settled"
                    && serde_json::from_str::<Snapshot>(identity).is_ok_and(|value| value == saved)
            })
    });
    let later_launch = open_on(&mut session, 1);
    let later_bus = session.private_bus(&later_launch);
    assert_ne!(bus.address(), later_bus.address());
    let mut later = later_bus.client();
    for (namespace, key, value) in &all {
        assert_eq!(
            read(&mut later, namespace, key),
            vec![Value::Variant(Box::new(value.clone()))]
        );
    }
}

const RED: [u8; 4] = [183, 31, 49, 255];
const GREEN: [u8; 4] = [23, 179, 61, 255];
const BLUE: [u8; 4] = [41, 79, 211, 255];
const YELLOW: [u8; 4] = [213, 179, 29, 255];
const BACKING: [u8; 4] = [7, 13, 19, 255];
type PixelSamples = Vec<(u32, u32, [u8; 4])>;

fn has_pixels(frame: &super::software_rendering::SoftwareFrame, samples: &PixelSamples) -> bool {
    samples
        .iter()
        .all(|(x, y, color)| frame.pixel(*x, *y) == *color)
}

fn wait_pixels(
    session: &mut HeadlessSession,
    launch: &StartedLaunch,
    output: &str,
    samples: &PixelSamples,
) -> super::software_rendering::SoftwareFrame {
    let mut seen = None;
    session.wait_for(
        "the committed background's actual composed pixels",
        |session| {
            query(session, launch);
            let frame = session.render_output(output);
            let matched = has_pixels(&frame, samples);
            seen = Some(frame);
            matched
        },
    );
    seen.unwrap()
}

fn import_quadrants(
    session: &mut HeadlessSession,
    launch: &StartedLaunch,
    reverse: bool,
) -> String {
    let original = session.directory().join("home/quadrants.ppm");
    let mut ppm = b"P6\n256 128\n255\n".to_vec();
    let palette = if reverse {
        [BLUE, YELLOW, RED, GREEN]
    } else {
        [RED, GREEN, BLUE, YELLOW]
    };
    for y in 0..128 {
        for x in 0..256 {
            ppm.extend_from_slice(&palette[usize::from(x >= 128) + 2 * usize::from(y >= 64)][..3]);
        }
    }
    seeddesk_atomic_file::write(&original, ppm).unwrap();
    let Reply::Imported {
        asset,
        width: 256,
        height: 128,
    } = finish(
        session,
        launch,
        Operation::Import {
            path: original.display().to_string(),
        },
    )
    else {
        panic!("quadrant import failed")
    };
    fs::remove_file(original).unwrap();
    asset
}

#[test]
fn background_placements_overrides_and_replaced_assets_require_actual_output_pixels() {
    seeddesk_test_seal::seal_test!();
    let mut session = start(&Snapshot::default());
    session.enable_software_rendering();
    let launch = open_on(&mut session, 0);
    let mut control = session.connect_launch(&launch);
    let window = control.create_window(&mut session, "Settings", (900, 700), None);
    control.close_window(&mut session, window);
    session.move_pointer(Point {
        x: 1270.0,
        y: 790.0,
    });
    let asset = import_quadrants(&mut session, &launch, false);
    let mut saved = Snapshot::default();
    let outputs = [("Virtual-1", 1280_u32, 800_u32), ("Virtual-2", 1920, 1200)];
    let mut previous: Vec<super::software_rendering::SoftwareFrame> = Vec::new();
    for (placement, position) in [
        (Placement::Fill, [0, 500]),
        (Placement::Fill, [1000, 500]),
        (Placement::Fit, [500; 2]),
        (Placement::Center, [500; 2]),
        (Placement::Tile, [500; 2]),
    ] {
        let mut preferences = saved.preferences.clone();
        preferences.apply_to_all(Background::Image {
            asset: asset.clone(),
            placement,
            position,
            backing: [BACKING[0], BACKING[1], BACKING[2]],
        });
        saved = apply(&mut session, &launch, &saved, preferences);
        let mut current = Vec::new();
        for (index, (name, width, height)) in outputs.iter().copied().enumerate() {
            // Literal interior landmarks: this oracle does not invoke the
            // production image sampler it is supposed to hold accountable.
            let samples = match placement {
                Placement::Fill if position[0] == 0 => vec![
                    (width / 2, height / 4, RED),
                    (width / 2, height * 3 / 4, BLUE),
                    (width - 100, height / 4, GREEN),
                ],
                Placement::Fill => vec![
                    (width / 2, height / 4, GREEN),
                    (width / 2, height * 3 / 4, YELLOW),
                ],
                Placement::Fit => vec![
                    (width / 4, 40, BACKING),
                    (width / 4, height / 4, RED),
                    (width * 3 / 4, height * 3 / 4, YELLOW),
                ],
                Placement::Center => vec![
                    (width / 4, height / 4, BACKING),
                    (width / 2 - 100, height / 2 - 40, RED),
                    (width / 2 + 80, height / 2 + 40, YELLOW),
                ],
                Placement::Tile => vec![
                    (48, 160, RED),
                    (176, 160, GREEN),
                    (48, 224, BLUE),
                    (176, 224, YELLOW),
                ],
            };
            if let Some(stale) = previous.get(index) {
                assert!(
                    !has_pixels(stale, &samples),
                    "unchanged pixels satisfied a requested placement"
                );
            }
            let frame = wait_pixels(&mut session, &launch, name, &samples);
            assert_eq!(
                (frame.identity.width, frame.identity.height),
                (width, height)
            );
            current.push(frame);
        }
        previous = current;
    }
    let held = session.submit_render("Virtual-2");
    let mut preferences = saved.preferences.clone();
    preferences
        .outputs
        .insert("Virtual-2".into(), Background::Solid { rgb: [18, 60, 72] });
    saved = apply(&mut session, &launch, &saved, preferences);
    let solid = vec![(48, 160, [18, 60, 72, 255]), (176, 224, [18, 60, 72, 255])];
    session.wait_for(
        "the generation Client to adopt the solid-output policy while the old frame is held",
        |session| {
            session
                .ui_inventory()
                .sources
                .iter()
                .flat_map(|source| &source.nodes)
                .any(|node| {
                    matches!(&node.value, Some(crate::widget_inspection::WidgetValue::Resource {
                namespace, identity, complete: true, ..
            }) if namespace == "appearance.adopted"
                && serde_json::from_str::<Snapshot>(identity).is_ok_and(|value| value == saved))
                })
        },
    );
    let stale = session.complete_render(held);
    assert!(
        !has_pixels(&stale, &solid),
        "an older submitted image became a new policy receipt"
    );
    assert_eq!(stale.pixel(48, 160), RED);
    wait_pixels(&mut session, &launch, "Virtual-2", &solid);
    wait_pixels(
        &mut session,
        &launch,
        "Virtual-1",
        &vec![(48, 160, RED), (176, 224, YELLOW)],
    );

    let replacement = import_quadrants(&mut session, &launch, true);
    assert_ne!(replacement, asset);
    let mut preferences = saved.preferences.clone();
    preferences.apply_to_all(Background::Image {
        asset: replacement,
        placement: Placement::Tile,
        position: [500; 2],
        backing: [7, 13, 19],
    });
    apply(&mut session, &launch, &saved, preferences);
    let changed = vec![(48, 160, BLUE), (176, 224, GREEN)];
    assert!(
        !has_pixels(&previous[0], &changed),
        "the old allocation satisfied the replacement"
    );
    for (name, _, _) in outputs {
        wait_pixels(&mut session, &launch, name, &changed);
    }
}

#[test]
fn seeded_preferences_and_contextual_output_geometry_reach_the_real_service() {
    seeddesk_test_seal::seal_test!();
    let seeded = Snapshot {
        revision: 7,
        preferences: typography(),
        ..Snapshot::default()
    };
    let mut session = start(&seeded);
    assert!(
        published_typography(&session),
        "the first generation ignored saved typography"
    );
    let launch = open_on(&mut session, 1);
    assert!(session.layout()[1].contains(middle(launch.rectangle)));
    let mut control = session.connect_launch(&launch);
    control.create_window(&mut session, "Settings", (900, 700), None);
    session.move_pointer(middle(session.layout()[0]));
    let (current, outputs) = query(&mut session, &launch);
    assert_eq!(current, seeded);
    assert_eq!(outputs, vec![
        Output { name: "Virtual-1".into(), x: 0, y: 0, width: 1280, height: 800,
            pixel_width: 1280, pixel_height: 800, scale_percent: 100, selected: false },
        Output { name: "Virtual-2".into(), x: 1280, y: 100, width: 1280, height: 800,
            pixel_width: 1920, pixel_height: 1200, scale_percent: 150, selected: true },
    ], "the service must use the control window's screen and distinguish physical pixels from layout");
}

#[test]
fn imported_backgrounds_are_owned_and_failed_imports_leave_every_saved_choice_intact() {
    seeddesk_test_seal::seal_test!();
    let mut session = start(&Snapshot::default());
    let launch = open_on(&mut session, 0);
    let previous = query(&mut session, &launch).0;
    let original = session.directory().join("home/background.ppm");
    let mut ppm = b"P6\n4 2\n255\n".to_vec();
    ppm.extend([88, 24, 48].repeat(8));
    seeddesk_atomic_file::write(&original, ppm).expect("the chosen image");
    let imported = finish(
        &mut session,
        &launch,
        Operation::Import {
            path: original.display().to_string(),
        },
    );
    let Reply::Imported {
        asset,
        width,
        height,
    } = imported
    else {
        panic!("the importer did not publish its image: {imported:?}")
    };
    assert_eq!((width, height), (4, 2));
    assert_eq!(
        store(&session).load().unwrap(),
        previous,
        "import is a local preview until Apply"
    );
    let image = Background::Image {
        asset: asset.clone(),
        placement: Placement::Fill,
        position: [500; 2],
        backing: [18, 22, 28],
    };
    let mut choices = previous.preferences.clone();
    choices.apply_to_all(image.clone());
    let shared = apply(&mut session, &launch, &previous, choices.clone());
    fs::remove_file(&original).expect("remove the source after the owned copy was committed");
    let owned = Image::read(&store(&session).directory.join(format!("{asset}.rgba")))
        .expect("the owned image survives its source");
    assert_eq!((owned.width, owned.height), (4, 2));
    assert_eq!(owned.pixels, [88, 24, 48, 255].repeat(8)); // theme-ratchet: content
    assert_eq!(choices.background_for("Virtual-1", false), &image);
    assert_eq!(choices.background_for("Virtual-2", false), &image);

    let failed = finish(
        &mut session,
        &launch,
        Operation::Import {
            path: original.display().to_string(),
        },
    );
    assert!(
        matches!(failed, Reply::Unavailable { .. }),
        "a missing image was accepted: {failed:?}"
    );
    assert_eq!(
        query(&mut session, &launch).0,
        shared,
        "the completed failed import replaced the working background"
    );
    assert_eq!(store(&session).load().unwrap(), shared);
    assert!(Image::read(&store(&session).directory.join(format!("{asset}.rgba"))).is_ok());

    choices
        .outputs
        .insert("Virtual-2".into(), Background::Solid { rgb: [18, 60, 72] });
    choices.lock_background = LockBackground::Independent(Background::BuiltIn);
    let per_screen = apply(&mut session, &launch, &shared, choices);
    let current = query(&mut session, &launch).0;
    assert_eq!(current, per_screen);
    assert_eq!(current.preferences.background, image);
    assert_eq!(current.preferences.outputs.len(), 1);
    assert_eq!(
        current.preferences.background_for("Virtual-1", false),
        &image
    );
    assert_eq!(
        current.preferences.background_for("Virtual-2", false),
        &Background::Solid { rgb: [18, 60, 72] }
    );
    assert_eq!(
        current.preferences.background_for("Virtual-1", true),
        &Background::BuiltIn
    );
    assert_eq!(
        current.preferences.background_for("Virtual-2", true),
        &Background::BuiltIn
    );
    let rejected = finish(
        &mut session,
        &launch,
        Operation::Apply {
            expected: shared.revision,
            preferences: Preferences::default(),
        },
    );
    assert!(
        matches!(rejected, Reply::Unavailable { .. }),
        "a stale draft overwrote the per-screen choice"
    );
    assert_eq!(store(&session).load().unwrap(), per_screen);

    let mut session = session.restart();
    let reopened = open_on(&mut session, 0);
    assert_eq!(
        query(&mut session, &reopened).0,
        per_screen,
        "a fresh broker lost image, per-screen or lock preferences"
    );
    assert!(Image::read(&store(&session).directory.join(format!("{asset}.rgba"))).is_ok());
}

#[test]
fn typography_reaches_existing_and_new_readers_and_survives_reload_and_restart() {
    seeddesk_test_seal::seal_test!();
    let mut session = start(&Snapshot::default());
    let launch = open_on(&mut session, 0);
    let mut control = session.connect_launch(&launch);
    control.create_window(&mut session, "Settings", (900, 700), None);
    let identities = super::display_configuration::identities(&session);
    let mut existing = Client::new(store(&session)).expect("an existing native reader");
    let saved = apply(&mut session, &launch, &Snapshot::default(), typography());
    let mut rebuilt = false;
    session.wait_for(
        "the existing native reader and broker to adopt committed typography",
        |session| {
            existing.poll(crate::clock::behaviour());
            rebuilt |= existing.layout_changed();
            // A synchronized service exchange gives the generation a normal event
            // boundary at which to drain its completed filesystem observation.
            query(session, &launch);
            existing.snapshot() == &saved && published_typography(session)
        },
    );
    assert!(
        rebuilt,
        "the reader adopted typography without rebuilding its layout"
    );
    assert!(existing.settling());
    session.advance(visual::TARGET_SETTLE);
    assert!(existing.poll(crate::clock::behaviour()));
    assert!(
        !existing.settling(),
        "the manual clock must end native target settling"
    );
    assert!(
        !existing.layout_changed(),
        "ending target settling is only a repaint"
    );
    let later = Client::new(store(&session)).expect("a later native reader");
    assert_eq!(later.snapshot(), &saved);
    assert!(
        !later.settling(),
        "a newly laid-out window has no stale targets to settle"
    );

    let candidate = session.stage_generation(Bundle {
        desktop: "appearance-reload",
        applications: "",
    });
    session.select_canonical(&candidate);
    let generation = session.generation_process_id();
    session.press_reload();
    assert_ne!(
        session.generation_process_id(),
        generation,
        "the appearance reload did not activate"
    );
    assert!(session.runtime.wayland.desktop_error.is_none());
    assert_eq!(
        super::display_configuration::identities(&session),
        identities,
        "reload replaced an existing client"
    );
    assert!(published_typography(&session));
    assert_eq!(query(&mut session, &launch).0, saved);
    assert_eq!(store(&session).load().unwrap(), saved);
    drop(control);
    drop(later);
    drop(existing);
    let mut session = session.restart();
    assert!(
        published_typography(&session),
        "the fresh broker started with original typography"
    );
    let reopened = open_on(&mut session, 0);
    assert_eq!(query(&mut session, &reopened).0, saved);
    let restarted_reader =
        Client::new(store(&session)).expect("a native reader in the new session");
    assert_eq!(restarted_reader.snapshot(), &saved);
}

/// Guards that the desktop holds a Poll until the running job finishes: the shared exchange issues
/// one Poll after Pending, reaching Current (Query) and Saved (Apply) against real appearance
/// policy.
#[test]
fn the_shared_exchange_waits_on_one_held_poll_for_each_answer() {
    seeddesk_test_seal::seal_test!();
    let mut session = start(&Snapshot::default());
    let launch = open_on(&mut session, 0);
    let exchange = |session: &mut HeadlessSession, operation: Operation| {
        let mut asked = Vec::new();
        let reply = visual::service::exchange(
            operation,
            |operation| {
                asked.push(serde_json::to_value(&operation).expect("an operation")["kind"].clone());
                Ok::<_, std::convert::Infallible>(ask(session, &launch, operation))
            },
            || true,
        )
        .unwrap_or_else(|never| match never {});
        (reply, asked)
    };
    let (reply, asked) = exchange(&mut session, Operation::Query);
    let Reply::Current { snapshot, .. } = reply else {
        panic!("the query did not reach its snapshot: {reply:?}");
    };
    assert_eq!(asked, ["query", "poll"]);
    let mut preferences = snapshot.preferences.clone();
    preferences.theme = visual::theme::ThemeName::new("paper").unwrap();
    // Publication may briefly hold the write lock; only that refusal is
    // asked again, as Settings does.
    let mut saved = None;
    session.wait_for("the appearance change to be saved", |session| {
        let (reply, asked) = exchange(
            session,
            Operation::Apply {
                expected: snapshot.revision,
                preferences: preferences.clone(),
            },
        );
        match &reply {
            Reply::Unavailable { reason }
                if reason.starts_with("Another appearance change is being saved.") =>
            {
                false
            }
            _ => {
                saved = Some((reply, asked));
                true
            }
        }
    });
    let (reply, asked) = saved.expect("an answer");
    let Reply::Saved { snapshot } = reply else {
        panic!("the change was not saved: {reply:?}");
    };
    assert_eq!(snapshot.preferences.theme.as_str(), "paper");
    assert_eq!(asked, ["apply", "poll"]);
}

/// Guards against Poll slot starvation: the broker caps global waiting service requests, and a
/// newer Poll supersedes the caller's prior held Poll with Pending so other apps remain admitted.
#[test]
fn polls_flooding_for_one_job_leave_room_for_every_other_caller() {
    use seeddesk_core::lock_diagnostics::{CrossProcessLockPurpose, HeldFlock, LockMode};
    seeddesk_test_seal::seal_test!();
    let mut session = start(&Snapshot::default());
    let launch = open_on(&mut session, 0);
    // Its window opens and closes at once, which leaves the later press free
    // to start another Settings for the other caller rather than reach this
    // one.
    let mut first = session.connect_launch(&launch);
    let window = first.create_window(&mut session, "Settings", (1280, 800), None);
    first.close_window(&mut session, window);
    let store = store(&session);
    store.prepare().unwrap();
    // An import waits for the appearance writer, so holding it keeps the
    // import's job running for as long as the test needs.
    let lock = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(store.directory.join("write.lock"))
        .unwrap();
    let writer = HeldFlock::acquire(
        lock,
        LockMode::Exclusive,
        false,
        CrossProcessLockPurpose::AppearancePreferencesWrite,
    )
    .unwrap()
    .expect("the fixture holds the appearance writer");
    let pictures = tempfile::tempdir().unwrap();
    let picture = pictures.path().join("picture.ppm");
    seeddesk_atomic_file::write(&picture, b"P6\n1 1\n255\n\0\0\xff").unwrap();
    let reply = ask(
        &mut session,
        &launch,
        Operation::Import {
            path: picture.to_str().unwrap().to_owned(),
        },
    );
    let Reply::Pending { job } = reply else {
        panic!("the import did not start: {reply:?}");
    };
    let request =
        serde_json::to_vec(&Request::new(Operation::Poll { job })).expect("an appearance request");
    let flood = (0..seeddesk_core::desktop_protocol::MAX_DESKTOP_SERVICE_REQUESTS)
        .map(|_| session.call_desktop_service_as(&launch, &request))
        .collect::<Vec<_>>();
    let (older, [held]) = flood.split_at(flood.len() - 1) else {
        unreachable!("the flood has a newest Poll");
    };
    for call in older {
        let reply: Reply =
            serde_json::from_slice(&session.answer(call)).expect("the appearance service's answer");
        assert!(
            matches!(reply, Reply::Pending { job: asked } if asked == job),
            "{reply:?}"
        );
    }
    assert!(
        !held.answered(),
        "the newest Poll is held while its job is running"
    );

    let other = open_on(&mut session, 1);
    let reply = ask(&mut session, &other, Operation::Query);
    assert!(matches!(reply, Reply::Pending { .. }), "{reply:?}");

    drop(writer);
    let reply: Reply =
        serde_json::from_slice(&session.answer(held)).expect("the appearance service's answer");
    assert!(matches!(reply, Reply::Imported { .. }), "{reply:?}");
}

/// Guards that a held Poll for an in-flight job is answered by the replacement generation with a
/// desktop-reloaded reply rather than hanging until caller timeout.
#[test]
fn a_poll_held_across_a_reload_is_answered_that_the_desktop_was_reloaded() {
    use seeddesk_core::lock_diagnostics::{CrossProcessLockPurpose, HeldFlock, LockMode};
    seeddesk_test_seal::seal_test!();
    let mut session = start(&Snapshot::default());
    let launch = open_on(&mut session, 0);
    let store = store(&session);
    store.prepare().unwrap();
    // An import waits for the appearance writer, so holding it keeps the
    // import's job running for as long as the test needs.
    let lock = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(store.directory.join("write.lock"))
        .unwrap();
    let writer = HeldFlock::acquire(
        lock,
        LockMode::Exclusive,
        false,
        CrossProcessLockPurpose::AppearancePreferencesWrite,
    )
    .unwrap()
    .expect("the fixture holds the appearance writer");
    let pictures = tempfile::tempdir().unwrap();
    let picture = pictures.path().join("picture.ppm");
    seeddesk_atomic_file::write(&picture, b"P6\n1 1\n255\n\0\0\xff").unwrap();
    let reply = ask(
        &mut session,
        &launch,
        Operation::Import {
            path: picture.to_str().unwrap().to_owned(),
        },
    );
    let Reply::Pending { job } = reply else {
        panic!("the import did not start: {reply:?}");
    };
    let request =
        serde_json::to_vec(&Request::new(Operation::Poll { job })).expect("an appearance request");
    let held = session.call_desktop_service_as(&launch, &request);
    assert!(
        !held.answered(),
        "the desktop holds a Poll while its job is running"
    );

    let generation = session.generation_process_id();
    let candidate = session.stage_generation(Bundle {
        desktop: "held-appearance-poll",
        applications: "",
    });
    session.select_canonical(&candidate);
    session.press_reload();
    assert_eq!(session.runtime.active_generation.candidate_id, candidate);
    assert_ne!(session.generation_process_id(), generation);

    let reply: Reply =
        serde_json::from_slice(&session.answer(&held)).expect("the appearance service's answer");
    assert!(
        matches!(&reply, Reply::Unavailable { reason } if reason.starts_with("The desktop was reloaded")),
        "{reply:?}"
    );
    drop(writer);
}
