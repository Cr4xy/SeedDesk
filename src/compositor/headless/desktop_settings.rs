//! Unreadable settings stay protected through ordinary changes and reloads.
use super::*;

const TITLE: &str = "Saved desktop settings could not be read";
fn warnings(session: &mut HeadlessSession) -> Vec<WidgetInventoryNode> {
    session
        .ui_inventory()
        .sources
        .into_iter()
        .flat_map(|source| source.nodes)
        .collect()
}
fn open_warning(session: &mut HeadlessSession) -> WidgetInventoryNode {
    session.wait_for("the saved-settings warning badge", |session| {
        warnings(session)
            .iter()
            .any(|node| node.label.starts_with("Warnings ("))
    });
    let badge = warnings(session)
        .into_iter()
        .find(|node| node.label.starts_with("Warnings ("))
        .unwrap();
    session.click(centre(&badge));
    warnings(session)
        .into_iter()
        .find(|node| node.label == TITLE)
        .expect("the standing Retry warning")
}
fn toggle_full_buttons(session: &mut HeadlessSession) {
    let bar = warnings(session)
        .into_iter()
        .find(|node| node.role == "bar" && node.label == "Menu bar")
        .unwrap();
    session.secondary_click(centre(&bar));
    let row = warnings(session)
        .into_iter()
        .find(|node| node.label == "Full-Size Window Buttons")
        .unwrap();
    session.click(centre(&row));
}

#[test]
fn settings_warning_survives_reload_and_retry_recovers_only_untouched_fields() {
    seeddesk_test_seal::seal_test!();
    let original = br#"{"schema":999,"displays":[],"generation":null}"#.to_vec();
    let mut session =
        HeadlessSession::start_with(HeadlessStart::default_display().store(original.clone()));
    let row = open_warning(&mut session);
    assert!(row.interaction.enabled && row.interaction.supports_press);
    assert!(!warnings(&mut session)
        .iter()
        .any(|node| node.label == "Delete warning"));
    session.tap(keys::ESCAPE);
    toggle_full_buttons(&mut session);
    assert_eq!(
        session.runtime.wayland.desktop_persistent_state["full_window_buttons"],
        true
    );
    assert_eq!(
        fs::read(&session.runtime.desktop_store.path).unwrap(),
        original
    );
    session.reload_canonical_generation("settings-reload", "");
    assert!(session.generation_state()["preferences_read_error"].is_string());
    let row = open_warning(&mut session);
    session.click(centre(&row)); // Still unsupported: reason remains, bytes unchanged.
    session.wait_for("the failed retry to finish", |session| {
        session.runtime.desktop_store.pending_read.is_none()
    });
    assert_eq!(
        fs::read(&session.runtime.desktop_store.path).unwrap(),
        original
    );
    assert!(session.generation_state()["preferences_read_error"].is_string());

    // A kept display from this session beats that display's old file entry;
    // an absent display's configuration comes back untouched.
    let display = session.displays().remove(0);
    let mut kept = DisplayConfiguration {
        adaptive_sync: Default::default(),
        enabled: true,
        name: display.name,
        x: 0,
        y: 0,
        mode: display.mode,
        scale_percent: display.scale_percent,
        primary: display.primary,
        orientation: display.orientation,
        mirror_of: display.mirror_of,
    };
    kept.scale_percent = 125;
    session
        .runtime
        .desktop_store
        .record_displays(&[kept.clone()]);
    let mut absent = kept.clone();
    absent.name = "Away-display".into();
    absent.scale_percent = 150;
    let mut old = kept.clone();
    old.scale_percent = 100;
    let mut file_preferences = session.runtime.wayland.desktop_persistent_state.clone();
    file_preferences["full_window_buttons"] = serde_json::json!(false);
    file_preferences["do_not_disturb"] = serde_json::json!(true);
    file_preferences["hidden_bars"] = serde_json::json!(["Away-display"]);
    let repaired = serde_json::to_vec(&DesktopStoreContents {
        schema: DESKTOP_STORE_SCHEMA,
        displays: vec![old, absent.clone()],
        generation: file_preferences,
    })
    .unwrap();
    seeddesk_atomic_file::write(&session.runtime.desktop_store.path, repaired).unwrap();
    let row = warnings(&mut session)
        .into_iter()
        .find(|node| node.label == TITLE)
        .unwrap();
    session.click(centre(&row));
    session.wait_for("the repaired settings to merge and save", |session| {
        session.generation_state()["preferences_read_error"].is_null()
            && session.stored().is_some_and(|stored| {
                stored["generation"]["full_window_buttons"] == true
                    && stored["generation"]["do_not_disturb"] == true
            })
    });
    assert_eq!(
        session.runtime.desktop_store.display(&kept.name),
        Some(&kept)
    );
    assert_eq!(
        session.runtime.desktop_store.display(&absent.name),
        Some(&absent)
    );
    assert_eq!(
        session.runtime.wayland.desktop_persistent_state["hidden_bars"],
        serde_json::json!(["Away-display"])
    );
    assert!(!warnings(&mut session)
        .iter()
        .any(|node| node.label == TITLE));
}

#[test]
fn retry_rejects_damaged_opaque_preferences_without_unlocking_or_overwriting() {
    seeddesk_test_seal::seal_test!();
    let mut session = HeadlessSession::start_with(
        HeadlessStart::default_display()
            .store(br#"{"schema":999,"displays":[],"generation":null}"#.to_vec()),
    );
    let row = open_warning(&mut session);
    let damaged = br#"{"schema":2,"displays":[],"generation":{"hidden_bars":42}}"#.to_vec();
    seeddesk_atomic_file::write(&session.runtime.desktop_store.path, &damaged).unwrap();
    session.click(centre(&row));
    session.wait_for("the opaque settings to be refused", |session| {
        session.runtime.desktop_store.pending_read.is_none()
            && session.runtime.desktop_store.pending_recovery.is_none()
    });
    assert_eq!(
        session.generation_state()["preferences_read_error"],
        "The file is damaged."
    );
    assert!(matches!(
        session.runtime.desktop_store.load,
        DesktopStoreLoad::Unreadable(_)
    ));
    assert_eq!(
        fs::read(&session.runtime.desktop_store.path).unwrap(),
        damaged
    );
    session.tap(keys::ESCAPE);
    toggle_full_buttons(&mut session);
    assert_eq!(
        fs::read(&session.runtime.desktop_store.path).unwrap(),
        damaged
    );
    assert!(open_warning(&mut session).interaction.supports_press);
}

#[test]
fn delayed_second_retry_and_read_reply_cannot_revert_session_edits_or_save_twice() {
    seeddesk_test_seal::seal_test!();
    use std::sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    };
    let mut session = HeadlessSession::start_with(
        HeadlessStart::default_display()
            .store(br#"{"schema":999,"displays":[],"generation":null}"#.to_vec()),
    );
    let writes = Arc::new(AtomicUsize::new(0));
    let count = writes.clone();
    session.runtime.desktop_store.observe_writes(move || {
        count.fetch_add(1, Ordering::SeqCst);
    });
    let _ = open_warning(&mut session);
    session.tap(keys::ESCAPE);
    toggle_full_buttons(&mut session);
    let mut file_preferences = session.runtime.wayland.desktop_persistent_state.clone();
    file_preferences["full_window_buttons"] = serde_json::json!(false);
    file_preferences["do_not_disturb"] = serde_json::json!(true);
    let loaded = DesktopStoreContents {
        schema: DESKTOP_STORE_SCHEMA,
        generation: file_preferences.clone(),
        ..Default::default()
    };
    seeddesk_atomic_file::write(
        &session.runtime.desktop_store.path,
        serde_json::to_vec(&loaded).unwrap(),
    )
    .unwrap();
    let (first, receipt) = std::sync::mpsc::channel();
    session.runtime.desktop_store.pending_read = Some(receipt);
    let row = open_warning(&mut session);
    session.click(centre(&row));
    session.click(centre(&row));
    first
        .send(DesktopStoreLoad::Loaded(loaded.clone()))
        .unwrap();
    session.wait_for("one merged recovery save", |session| {
        session.generation_state()["preferences_read_error"].is_null()
            && session.stored().is_some_and(|stored| {
                stored["generation"]["full_window_buttons"] == true
                    && stored["generation"]["do_not_disturb"] == true
            })
    });
    assert_eq!(writes.load(Ordering::SeqCst), 1);
    // A read admitted by the older implementation can answer after recovery.
    // Neither its store completion nor its already queued generation event has authority now.
    let (late, receipt) = std::sync::mpsc::channel();
    session.runtime.desktop_store.pending_read = Some(receipt);
    late.send(DesktopStoreLoad::Loaded(loaded)).unwrap();
    session.settle();
    session
        .runtime
        .dispatch_desktop_event(DesktopEvent::PersistentStateRead {
            state: Some(file_preferences),
            error: None,
        });
    session.settle();
    assert_eq!(
        session.runtime.wayland.desktop_persistent_state["full_window_buttons"],
        true
    );
    assert_eq!(
        session.stored().unwrap()["generation"]["full_window_buttons"],
        true
    );
    assert_eq!(writes.load(Ordering::SeqCst), 1);
}

#[test]
fn recovered_mouse_preferences_reach_the_connected_virtual_device() {
    seeddesk_test_seal::seal_test!();
    let mut session = HeadlessSession::start_with(
        HeadlessStart::default_display()
            .store(br#"{"schema":999,"displays":[],"generation":null}"#.to_vec()),
    );
    let mouse = VirtualDevice::mouse("Recovery Mouse")
        .usb(0x1234, 1)
        .property("ID_SERIAL_SHORT", "RECOVERY-MOUSE")
        .property("ID_USB_INTERFACE_NUM", "00");
    session.plug("recovery-mouse", &mouse);
    let key = serde_json::to_string(&serde_json::json!([
        "mouse",
        0x1234,
        1,
        "usb",
        "00",
        "serial",
        "RECOVERY-MOUSE"
    ]))
    .unwrap();
    let chosen = crate::desktop_protocol::PointerSettings {
        speed: Some(0.75),
        left_handed: Some(true),
        natural_scroll: Some(true),
        ..Default::default()
    };
    let mut preferences = serde_json::json!({"hidden_bars": []});
    preferences["mouse_devices"] = serde_json::json!({(key.clone()):chosen});
    let loaded = DesktopStoreContents {
        schema: DESKTOP_STORE_SCHEMA,
        generation: preferences,
        ..Default::default()
    };
    seeddesk_atomic_file::write(
        &session.runtime.desktop_store.path,
        serde_json::to_vec(&loaded).unwrap(),
    )
    .unwrap();
    let row = open_warning(&mut session);
    session.click(centre(&row));
    session.wait_for("the mouse preferences recovery", |session| {
        session.generation_state()["preferences_read_error"].is_null()
    });
    assert_eq!(
        session.runtime.wayland.desktop_persistent_state["mouse_devices"][&key],
        serde_json::to_value(&chosen).unwrap(),
        "the recovery must retain the device's saved choice"
    );
    session.settle_input();
    assert_eq!(mouse.settings().speed, chosen.speed);
    assert_eq!(mouse.settings().left_handed, chosen.left_handed);
    assert_eq!(mouse.settings().natural_scroll, chosen.natural_scroll);
}

#[test]
fn a_failed_worker_restore_redelivers_the_original_saved_settings_reason() {
    seeddesk_test_seal::seal_test!();
    let mut session = HeadlessSession::start_with(
        HeadlessStart::default_display()
            .store(br#"{"schema":999,"displays":[],"generation":null}"#.to_vec()),
    );
    let _ = open_warning(&mut session);
    session.tap(keys::ESCAPE);
    let original = session.generation_state()["preferences_read_error"].clone();
    assert!(original.is_string());
    session.runtime.restart_failed_desktop_worker().unwrap();
    session.wait_for("the original file reason after restore", |session| {
        session.generation_state()["preferences_read_error"] == original
    });
    let _ = open_warning(&mut session);
    assert_eq!(
        session.generation_state()["preferences_read_error"],
        original
    );
}

#[test]
fn a_crash_during_settings_recovery_allows_retry_and_preserves_pre_crash_edits() {
    seeddesk_test_seal::seal_test!();
    let original = br#"{"schema":999,"displays":[],"generation":null}"#.to_vec();
    let mut session = HeadlessSession::start_with(HeadlessStart::default_display().store(original));
    let _ = open_warning(&mut session);
    let base = session
        .runtime
        .desktop_store
        .recovery_notice_base
        .clone()
        .expect("the first load notice retains its base");
    let reason = session.generation_state()["preferences_read_error"].clone();
    session.tap(keys::ESCAPE);
    toggle_full_buttons(&mut session);
    let mut file = session.runtime.wayland.desktop_persistent_state.clone();
    file["full_window_buttons"] = serde_json::json!(false);
    file["do_not_disturb"] = serde_json::json!(true);
    let loaded = DesktopStoreContents {
        schema: DESKTOP_STORE_SCHEMA,
        generation: file,
        ..Default::default()
    };
    seeddesk_atomic_file::write(
        &session.runtime.desktop_store.path,
        serde_json::to_vec(&loaded).unwrap(),
    )
    .unwrap();
    let staged = session
        .runtime
        .desktop_store
        .stage_recovery(DesktopStoreLoad::Loaded(loaded.clone()));
    session
        .runtime
        .dispatch_desktop_event(DesktopEvent::PersistentStateRead {
            state: staged,
            error: None,
        });
    // No loop turn can adopt this answer before the actual worker is killed.
    session.expect_generation_failures();
    session.kill_generation();
    let before = session.runtime.wayland.desktop_snapshot();
    session.runtime.desktop_generation_failed(
        &before,
        "persistent_state_read",
        anyhow!("the recovery worker was killed"),
    );
    session.runtime.restart_failed_desktop_worker().unwrap();
    assert!(session.runtime.desktop_store.pending_recovery.is_none());
    assert_eq!(
        session.runtime.desktop_store.recovery_notice_base.as_ref(),
        Some(&base)
    );
    let row = open_warning(&mut session);
    assert_eq!(session.generation_state()["preferences_read_error"], reason);
    assert_eq!(
        session.runtime.wayland.desktop_persistent_state["full_window_buttons"],
        true
    );
    // Change an untouched file choice after the abandoned stage. Only an actual
    // reread can adopt this second choice; reusing the staged result cannot.
    let mut reread = loaded;
    reread.generation["hidden_bars"] = serde_json::json!(["Away-after-crash"]);
    seeddesk_atomic_file::write(
        &session.runtime.desktop_store.path,
        serde_json::to_vec(&reread).unwrap(),
    )
    .unwrap();
    session.click(centre(&row));
    session.wait_for(
        "a fresh recovery and merged save after the worker crash",
        |session| {
            if !session.generation_state()["preferences_read_error"].is_null() {
                return false;
            }
            let current = &session.runtime.wayland.desktop_persistent_state;
            assert_eq!(
                current["full_window_buttons"], true,
                "recovery must preserve the pre-crash edit before saving"
            );
            assert_eq!(current["do_not_disturb"], true);
            assert_eq!(
                current["hidden_bars"],
                serde_json::json!(["Away-after-crash"]),
                "Retry must reread rather than reuse the discarded stage"
            );
            // The input file already carries the untouched choices. Only the
            // merged edit proves that the asynchronous atomic save has committed.
            session.stored().is_some_and(|stored| {
                stored["generation"]["full_window_buttons"] == true
                    && stored["generation"]["do_not_disturb"] == true
                    && stored["generation"]["hidden_bars"]
                        == serde_json::json!(["Away-after-crash"])
            })
        },
    );
    let saved = session.stored().unwrap();
    assert_eq!(saved["generation"]["full_window_buttons"], true);
    assert_eq!(saved["generation"]["do_not_disturb"], true);
    assert!(session.runtime.desktop_store.recovery_notice_base.is_none());
}

const BACKGROUND_WARNING_TITLE: &str = "Background work protection is unavailable";

fn write_valid_background_group_contract(group: &Path) {
    let control = crate::resource_control::BackgroundWorkControl::available_for_test();
    fs::create_dir_all(group.join(crate::resource_control::BACKGROUND_WORK_ENROLLED_LEAF)).unwrap();
    seeddesk_atomic_file::write(group.join("cpu.max"), "max 100000\n").unwrap();
    seeddesk_atomic_file::write(
        group.join("cpu.idle"),
        format!("{}\n", crate::resource_control::BACKGROUND_WORK_CPU_IDLE),
    )
    .unwrap();
    seeddesk_atomic_file::write(
        group.join("cpuset.cpus.effective"),
        format!("{}\n", control.cpus.background_cpu_list()),
    )
    .unwrap();
    seeddesk_atomic_file::write(
        group.join("io.weight"),
        format!(
            "default {}\n",
            crate::resource_control::BACKGROUND_WORK_IO_WEIGHT
        ),
    )
    .unwrap();
    seeddesk_atomic_file::write(
        group.join("memory.high"),
        format!("{}\n", control.memory_high),
    )
    .unwrap();
    seeddesk_atomic_file::write(group.join("cgroup.procs"), "").unwrap();
    seeddesk_atomic_file::write(
        group
            .join(crate::resource_control::BACKGROUND_WORK_ENROLLED_LEAF)
            .join("cgroup.procs"),
        "",
    )
    .unwrap();
}

#[test]
fn missing_background_group_starts_desktop_with_persistent_notice_and_recovers_on_retry() {
    seeddesk_test_seal::seal_test!();
    let fixture = tempfile::tempdir().unwrap();
    let group = fixture.path().join("seeddesk-background-work.service");

    let mut session =
        HeadlessSession::start_with(HeadlessStart::default_display().background_work_group(&group));
    assert!(
        session
            .runtime
            .wayland
            .desktop_background_work_unavailable
            .is_some(),
        "broker must record explicit BackgroundWorkUnavailable state"
    );
    let status_path = session
        .runtime
        .application_runtime_root
        .join(crate::resource_control::BACKGROUND_WORK_STATUS_NAME);
    let status = crate::resource_control::read_background_work_status_at(&status_path)
        .unwrap()
        .expect("broker publishes live background-work status");
    assert!(!status.available);
    assert!(status.reason.is_some());
    let refusal = crate::resource_control::require_background_work_for_heavy_job_at(
        Some(&status_path),
        "chat gate",
    )
    .unwrap_err();
    assert!(
        format!("{refusal:#}").contains("background work protection is unavailable"),
        "{refusal:#}"
    );

    session.wait_for("the background-work warning badge", |session| {
        warnings(session)
            .iter()
            .any(|node| node.label.starts_with("Warnings ("))
    });
    let badge = warnings(&mut session)
        .into_iter()
        .find(|node| node.label.starts_with("Warnings ("))
        .unwrap();
    session.click(centre(&badge));
    let row = warnings(&mut session)
        .into_iter()
        .find(|node| node.label == BACKGROUND_WARNING_TITLE)
        .expect("persistent background-work warning row");
    assert!(row.interaction.enabled && row.interaction.supports_press);
    assert!(!warnings(&mut session)
        .iter()
        .any(|node| node.label == "Delete warning"));

    session.tap(keys::ESCAPE);
    toggle_full_buttons(&mut session);
    assert_eq!(
        session.runtime.wayland.desktop_persistent_state["full_window_buttons"],
        true
    );
    session.reload_canonical_generation("background-reload", "");
    assert!(session
        .runtime
        .wayland
        .desktop_background_work_unavailable
        .is_some());
    let badge = warnings(&mut session)
        .into_iter()
        .find(|node| node.label.starts_with("Warnings ("))
        .unwrap();
    session.click(centre(&badge));
    let row = warnings(&mut session)
        .into_iter()
        .find(|node| node.label == BACKGROUND_WARNING_TITLE)
        .expect("warning must survive generation reload");

    session.click(centre(&row));
    session.wait_for("failed background-work retry to finish", |session| {
        !session.runtime.background_work.is_retrying()
    });
    assert!(session
        .runtime
        .wayland
        .desktop_background_work_unavailable
        .is_some());
    assert!(
        !crate::resource_control::read_background_work_status_at(&status_path)
            .unwrap()
            .unwrap()
            .available
    );

    write_valid_background_group_contract(&group);
    let row = warnings(&mut session)
        .into_iter()
        .find(|node| node.label == BACKGROUND_WARNING_TITLE)
        .expect("warning still visible before recovery retry");
    session.click(centre(&row));
    session.wait_for("background-work recovery after Retry", |session| {
        session
            .runtime
            .wayland
            .desktop_background_work_unavailable
            .is_none()
    });
    let recovered = crate::resource_control::read_background_work_status_at(&status_path)
        .unwrap()
        .expect("broker updates live status file on recovery");
    assert!(recovered.available);
    assert_eq!(recovered.reason, None);
    crate::resource_control::require_background_work_for_heavy_job_at(
        Some(&status_path),
        "chat gate",
    )
    .unwrap();
    session.wait_for(
        "recovered background-work warning to clear from UI",
        |session| {
            !warnings(session)
                .iter()
                .any(|node| node.label == BACKGROUND_WARNING_TITLE)
        },
    );
    crate::privileged_service::set_background_group_available(true);
}
