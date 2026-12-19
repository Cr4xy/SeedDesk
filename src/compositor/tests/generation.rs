use super::*;
use crate::desktop_protocol::{WindowFrame, WireResponse, MAX_XKB_FIELD_BYTES};

#[test]
fn matching_numeric_epochs_cannot_accept_a_different_or_missing_contract_key() {
    let mut manifest = test_manifest("contract-key-test", Vec::new());
    manifest.contract_key = seeddesk_core::desktop_contract::ContractKey::from_digest([0; 32]);
    assert_eq!(
        accepted_generation_manifest(WireResponse::Hello {
            manifest: manifest.clone()
        })
        .unwrap_err()
        .to_string(),
        crate::desktop_protocol::DESKTOP_PROTOCOL_RESTART_REQUIRED
    );
    let mut encoded = serde_json::to_value(manifest).unwrap();
    encoded.as_object_mut().unwrap().remove("contract_key");
    assert!(serde_json::from_value::<GenerationManifest>(encoded).is_err());
}

#[test]
fn pointer_device_events_require_a_compatible_generation_handshake() {
    let mut manifest = test_manifest("pointer-device-handshake-test", Vec::new());
    assert!(accepted_generation_manifest(WireResponse::Hello {
        manifest: manifest.clone(),
    })
    .is_ok());
    // This is the last wire without pointer-device observations. Reject it
    // before an unsolicited device event can reach an older worker.
    manifest.api_version = 47;
    let error = accepted_generation_manifest(WireResponse::Hello { manifest }).unwrap_err();
    assert_eq!(
        error.to_string(),
        crate::desktop_protocol::DESKTOP_PROTOCOL_RESTART_REQUIRED
    );
}

#[test]
fn handshake_rejection_preserves_the_generations_reason() {
    let error = accepted_generation_manifest(WireResponse::Rejected {
        reason: "broker API 16 does not equal required API 15".to_owned(),
    })
    .unwrap_err();

    assert!(error.to_string().starts_with(
        "desktop generation rejected the broker handshake: broker API 16 does not equal required API 15"
    ));
    assert!(error.to_string().contains("Restart SeedDesk"));
    let guidance = crate::desktop_protocol::DESKTOP_PROTOCOL_RESTART_REQUIRED;
    assert_eq!(
        accepted_generation_manifest(WireResponse::Rejected {
            reason: guidance.to_owned(),
        })
        .unwrap_err()
        .to_string(),
        guidance,
        "a current generation's guidance must not be repeated"
    );
}

#[test]
fn handshake_checks_api_and_schema_before_accepting_a_manifest() {
    let manifest = test_manifest("compatible-test-generation", Vec::new());
    assert_eq!(
        accepted_generation_manifest(WireResponse::Hello {
            manifest: manifest.clone(),
        })
        .unwrap(),
        manifest
    );
    // Both variants of the formerly reused identity must be refused. Check
    // each axis independently so an API bump cannot conceal a schema check
    // accidentally being removed.
    for (api_version, state_schema) in [
        (47, DESKTOP_STATE_SCHEMA),
        (48, DESKTOP_STATE_SCHEMA),
        (49, DESKTOP_STATE_SCHEMA),
        (50, DESKTOP_STATE_SCHEMA),
        (51, DESKTOP_STATE_SCHEMA),
        (DESKTOP_API_VERSION, 32),
        (DESKTOP_API_VERSION, 33),
        (DESKTOP_API_VERSION, 34),
        // A schema-only change must reject the preceding opaque-state writer
        // even when that generation speaks the same broker API.
        (DESKTOP_API_VERSION, DESKTOP_STATE_SCHEMA - 1),
    ] {
        let error = accepted_generation_manifest(WireResponse::Hello {
            manifest: GenerationManifest {
                api_version,
                state_schema,
                ..manifest.clone()
            },
        })
        .unwrap_err();
        assert!(error.to_string().contains("Restart SeedDesk"));
        assert!(error.to_string().contains("already current"));
    }
    let error = accepted_generation_manifest(WireResponse::Hello {
        manifest: GenerationManifest {
            build_id: String::new(),
            ..manifest
        },
    })
    .unwrap_err();
    assert!(error.to_string().contains("empty build identity"));
}

#[test]
fn a_generation_cannot_declare_unbounded_or_invalid_recovery_arguments() {
    let manifest = test_manifest("recovery-contract", Vec::new());
    for arguments in [
        Vec::new(),
        vec![String::new()],
        vec!["bad\0argument".into()],
        vec!["x".repeat(257)],
        vec!["argument".into(); 9],
    ] {
        assert!(accepted_generation_manifest(WireResponse::Hello {
            manifest: GenerationManifest {
                recovery_arguments: Some(arguments),
                ..manifest.clone()
            },
        })
        .is_err());
    }
    assert!(accepted_generation_manifest(WireResponse::Hello {
        manifest: GenerationManifest {
            recovery_arguments: Some(vec!["--recover".into()]),
            ..manifest
        },
    })
    .is_ok());
}

/// libxkbcommon is the authority on whether a keyboard exists on this
/// machine, and asking it before the seat is touched is the whole safety of
/// letting a running desktop state one. A layout this machine does not ship
/// has to be refused here, because `set_xkb_config` would otherwise be handed
/// a declaration whose only possible outcome is a keyboard that types nothing.
#[test]
fn a_keyboard_this_machine_cannot_build_is_refused_before_the_seat_hears_of_it() {
    let keyboard = |layout: &str, variant: &str, options: &str| KeyboardPolicy {
        layout: layout.to_owned(),
        variant: variant.to_owned(),
        options: options.to_owned(),
        ..DesktopPolicy::default().keyboard
    };

    assert!(validate_xkb_keyboard(&keyboard("us", "", "")).is_ok());
    assert!(
        validate_xkb_keyboard(&keyboard("de,us", "nodeadkeys,", "grp:alt_shift_toggle")).is_ok(),
        "two layouts and the key that switches between them are one declaration"
    );
    assert!(
        validate_xkb_keyboard(&keyboard("nosuchlayout", "", "")).is_err(),
        "a layout this machine does not have is refused rather than compiled empty"
    );
    assert!(
        validate_xkb_keyboard(&keyboard("de", "nosuchvariant", "")).is_err(),
        "and so is a variant of a layout it does have"
    );
    assert!(
        validate_xkb_keyboard(&keyboard("de(evil); rm -rf", "", "")).is_err(),
        "a layout name is resolved as an include path, so it is a name or nothing"
    );
    assert!(
        validate_xkb_keyboard(&keyboard(&"a".repeat(MAX_XKB_FIELD_BYTES + 1), "", "")).is_err(),
        "the bounded check runs first, so nothing oversized reaches the resolver"
    );
}

/// Runs the same XKB compilation check the broker uses before adopting a generation, catching
/// uncompilable default keyboard policies before activation refusal.
#[test]
fn the_declared_desktop_keyboard_compiles() {
    assert!(validate_xkb_policy(&DesktopPolicy::default()).is_ok());
}

#[test]
fn a_candidate_is_compared_with_the_active_executables_on_the_snapshot_worker() {
    // Reading candidate vs. active executables runs on the snapshot worker because it exceeded the
    // 2s reload transaction budget on loaded guests (full layer, reload-vt); the transaction must
    // never guess since an app-only reload replacing the desktop worker is invalid.
    let directory = tempfile::tempdir().unwrap();
    let active = directory.path().join("active");
    let candidate = directory.path().join("candidate");
    fs::create_dir_all(active.join("applications")).unwrap();
    fs::create_dir_all(candidate.join("applications")).unwrap();
    let desktop_bytes = vec![0x5a_u8; 3 * 64 * 1024 + 17];
    let renderer_bytes = vec![0x3c_u8; 64 * 1024 + 9];
    for root in [&active, &candidate] {
        seeddesk_atomic_file::write(root.join("seeddesk-desktop"), &desktop_bytes).unwrap();
        seeddesk_atomic_file::write(root.join("seeddesk-renderer"), &renderer_bytes).unwrap();
        seeddesk_atomic_file::write(root.join("applications").join("helper"), b"helper").unwrap();
    }
    let snapshot = CandidateSnapshot {
        candidate_id: "b".repeat(64),
        desktop: candidate.join("seeddesk-desktop"),
        renderer_executable: candidate.join("seeddesk-renderer"),
        applications: candidate.join("applications"),
        directory: candidate.clone(),
        renderer_build_id: None,
        application_build_ids: BTreeMap::new(),
        active_comparison: None,
    };
    let helper = active.join("applications").join("helper");
    let artifacts = |running: Option<&Path>| ActiveArtifacts {
        desktop: active.join("seeddesk-desktop"),
        renderer_executable: active.join("seeddesk-renderer"),
        bundled: BTreeMap::from([(
            "helper".to_owned(),
            ("helper".to_owned(), running.map(Path::to_path_buf)),
        )]),
    };
    let generous = OperationDeadline::after(Duration::from_secs(30), "comparison test");
    let compare = |running: Option<&Path>, deadline: &OperationDeadline| {
        compare_candidate_with_active(&snapshot, artifacts(running), Some(deadline))
    };

    let same = compare(Some(&helper), &generous).unwrap();
    assert!(same.same);
    assert_eq!(
        same.active,
        artifacts(Some(&helper)),
        "the answer carries the artifacts it was measured against"
    );
    assert!(
        !compare(None, &generous).unwrap().same,
        "an application the active registry does not run is a difference"
    );
    seeddesk_atomic_file::write(&helper, b"helpeR").unwrap();
    assert!(
        !compare(Some(&helper), &generous).unwrap().same,
        "one changed byte in a bundled application is seen"
    );
    seeddesk_atomic_file::write(&helper, b"helper").unwrap();
    let mut other_renderer = renderer_bytes.clone();
    other_renderer[renderer_bytes.len() - 1] ^= 0xff;
    seeddesk_atomic_file::write(active.join("seeddesk-renderer"), &other_renderer).unwrap();
    assert!(
        !compare(Some(&helper), &generous).unwrap().same,
        "one changed byte in the render daemon is seen"
    );
    seeddesk_atomic_file::write(active.join("seeddesk-renderer"), &renderer_bytes).unwrap();
    let mut other = desktop_bytes.clone();
    other[desktop_bytes.len() - 1] ^= 0xff;
    seeddesk_atomic_file::write(active.join("seeddesk-desktop"), &other).unwrap();
    assert!(
        !compare(Some(&helper), &generous).unwrap().same,
        "one changed byte at the end of the desktop worker is seen"
    );
    seeddesk_atomic_file::write(active.join("seeddesk-desktop"), &desktop_bytes).unwrap();
    fs::remove_file(candidate.join("applications").join("helper")).unwrap();
    assert!(
        !compare(Some(&helper), &generous).unwrap().same,
        "a bundled artifact the candidate does not carry is a difference, not a fault"
    );
    seeddesk_atomic_file::write(candidate.join("applications").join("helper"), b"helper").unwrap();
    assert!(compare(Some(&helper), &generous).unwrap().same);

    let spent = OperationDeadline::after(Duration::ZERO, "comparison test");
    let error = compare(Some(&helper), &spent).unwrap_err();
    assert!(
        format!("{error:#}").contains("exceeded the comparison test deadline"),
        "running out of the snapshot budget fails the preparation instead of guessing: {error:#}"
    );
}

#[test]
fn catalog_only_reload_never_reuses_a_failed_or_ambiguous_desktop_worker() {
    assert!(desktop_worker_can_refresh_repository_catalog(false, true));
    assert!(!desktop_worker_can_refresh_repository_catalog(true, true));
    assert!(!desktop_worker_can_refresh_repository_catalog(false, false));
    assert!(!desktop_worker_can_refresh_repository_catalog(true, false));
}

/// Records all outputs and windows alongside a rejection so fractional scales (where logical size
/// is not a whole divisor of mode) remain reproducible, unlike a bare rule name.
#[test]
fn a_recorded_failure_shape_names_the_outputs_and_windows_it_was_asked_against() {
    let display =
        |name: &str, mode: DisplayMode, scale_percent: u32, primary: bool| DesktopDisplay {
            adaptive_sync: Default::default(),
            adaptive_sync_state: Default::default(),
            physical: None,
            output_color: None,
            orientation: Default::default(),
            mirror_of: None,
            name: name.to_owned(),
            modes: Vec::new(),
            mode,
            scale_percent,
            primary,
        };
    let terminal = DesktopWindow {
        id: 7,
        rectangle: rect(510, 1070, 900, 600),
        mapped: true,
        application_id: Some("terminal".to_owned()),
        application_instance: None,
        external_parent_handles: Vec::new(),
        client_modal: false,
        launch_context: 0,
        client_connection: 0,
        client_app_id: "org.example.SecretBrowser".to_owned(),
        menu_entries: Vec::new(),
        title: "seeddesk@seed: ~/secret-project".to_owned(),
        decoration: WindowDecoration::Client,
        parent: None,
        arrival: WindowArrival::Launched,
        client_size: None,
        size_limits: WindowSizeLimits::default(),
        presentation: WindowPresentation::default(),
    };
    let unmanaged = DesktopWindow {
        id: 8,
        rectangle: rect(0, 0, 900, 600),
        application_id: None,
        client_app_id: String::new(),
        title: "Untitled Document 1".to_owned(),
        decoration: WindowDecoration::Server,
        presentation: WindowPresentation {
            shown: false,
            maximized: true,
            frame: WindowFrame::top(28),
            ..WindowPresentation::default()
        },
        ..terminal.clone()
    };
    let mut state = DesktopState {
        revision: 1,
        pointer: crate::model::Point { x: 12.25, y: 34.5 },
        outputs: vec![rect(0, 0, 2024, 847), rect(0, 847, 1920, 1080)],
        displays: vec![
            display("card1-DP-1", display_mode(3440, 1440, 165_000), 170, true),
            display("card1-DP-2", display_mode(3840, 2160, 144_000), 200, false),
        ],
        windows: vec![terminal, unmanaged],
        focused_window: Some(8),
        ..keyed_desktop()
    };
    let described = describe_desktop_shape(&state);
    // Each output with the scale it renders at: the same logical rectangle
    // means different device pixels at 170% than at 200%, and which one an
    // element overshot is the whole question.
    assert!(described.contains("2024x847+0+0@170%"), "{described}");
    assert!(described.contains("1920x1080+0+847@200%"), "{described}");
    assert!(
        described.contains("7:900x600+510+1070 mapped terminal"),
        "{described}"
    );
    assert!(
        described.contains("8:900x600+0+0 mapped withheld maximized unmanaged"),
        "{described}"
    );
    assert!(described.contains("focused Some(8)"), "{described}");
    assert!(described.contains("(12.2, 34.5)"), "{described}");
    assert!(described.contains("scene 0 elements"), "{described}");
    // No window title, command line, or path ever reaches the journal
    // through this: the identities it carries are the generation's own.
    assert!(!described.contains('/'), "{described}");
    assert!(
        !described.contains("secret-project") && !described.contains("Untitled Document"),
        "a window title is the user's own content and must stay out of the journal: \
         {described}"
    );
    // Client-declared app IDs are untrusted user content like window titles and stay out of the
    // journal; only the broker-launched program identity is logged.
    assert!(
        !described.contains("SecretBrowser"),
        "a client-declared application identity is the client's own content and must stay \
         out of the journal: {described}"
    );

    // A desktop past the cap says how much it left out rather than
    // printing an unbounded line into the journal.
    let template = state.windows[0].clone();
    state.windows = (0..MAX_DESCRIBED_WINDOWS as u64 + 5)
        .map(|id| DesktopWindow {
            id,
            ..template.clone()
        })
        .collect();
    let described = describe_desktop_shape(&state);
    assert!(described.contains("and 5 more"), "{described}");
    assert_eq!(
        described.matches("mapped terminal").count(),
        MAX_DESCRIBED_WINDOWS,
        "{described}"
    );
}

fn store_in(directory: &Path) -> DesktopStore {
    DesktopStore {
        path: directory.join("desktop.json"),
        writer: std::sync::OnceLock::new(),
        load: DesktopStoreLoad::Missing,
        touched_displays: Default::default(),
        load_notice_pending: false,
        pending_read: None,
        pending_recovery: None,
        recovery_notice_base: None,
        contents: DesktopStoreContents {
            schema: DESKTOP_STORE_SCHEMA,
            ..DesktopStoreContents::default()
        },
    }
}

fn mode_at(refresh_mhz: i32) -> DisplayMode {
    display_mode(1920, 1080, refresh_mhz)
}

#[test]
fn the_store_hands_the_next_session_both_halves_of_the_arrangement() {
    let directory = tempfile::tempdir().unwrap();
    let mut store = store_in(directory.path());
    store.record_displays(&[stored_display("card0-DP-1", mode_at(144_000), 150)]);
    store.contents.generation = serde_json::json!({ "hidden_bars": ["card0-DP-2"] });
    store.save().unwrap();

    let reopened = read_desktop_store(&store.path).into_contents();
    assert_eq!(reopened, store.contents);
    assert_eq!(
        reopened
            .displays
            .iter()
            .find(|display| display.name == "card0-DP-1")
            .map(|display| display.scale_percent),
        Some(150)
    );
    assert_eq!(
        fs::metadata(&store.path).unwrap().permissions().mode() & 0o777,
        0o600,
        "the desktop's arrangement stays readable only by the broker"
    );
}

#[test]
fn a_configuration_replaces_its_own_display_and_leaves_the_absent_ones() {
    let directory = tempfile::tempdir().unwrap();
    let mut store = store_in(directory.path());
    store.record_displays(&[
        stored_display("card0-DP-1", mode_at(60_000), 100),
        stored_display("card0-HDMI-A-1", mode_at(60_000), 125),
    ]);
    // The second monitor is away, so the next configuration covers only the
    // first one. Its arrangement must survive being unplugged.
    store.record_displays(&[stored_display("card0-DP-1", mode_at(144_000), 175)]);
    assert_eq!(store.contents.displays.len(), 2);
    assert_eq!(store.display("card0-DP-1").unwrap().mode, mode_at(144_000));
    assert_eq!(store.display("card0-DP-1").unwrap().scale_percent, 175);
    assert_eq!(store.display("card0-HDMI-A-1").unwrap().scale_percent, 125);
}

#[test]
fn a_store_this_broker_cannot_read_starts_an_unarranged_desktop() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("desktop.json");
    let empty = DesktopStoreContents {
        schema: DESKTOP_STORE_SCHEMA,
        ..DesktopStoreContents::default()
    };
    assert_eq!(
        read_desktop_store(&path).into_contents(),
        empty,
        "a machine that has never arranged a desktop has no store at all"
    );
    for unusable in [
        "not json at all".to_owned(),
        serde_json::json!({ "displays": [] }).to_string(),
        serde_json::json!({ "schema": DESKTOP_STORE_SCHEMA + 1, "displays": [] }).to_string(),
    ] {
        seeddesk_atomic_file::write(&path, unusable.as_bytes()).unwrap();
        assert_eq!(
            read_desktop_store(&path).into_contents(),
            empty,
            "accepted {unusable:?}"
        );
    }
}

#[test]
fn saving_the_store_never_leaves_a_half_written_desktop_behind() {
    let directory = tempfile::tempdir().unwrap();
    let mut store = store_in(directory.path());
    store.record_displays(&[stored_display("card0-DP-1", mode_at(60_000), 100)]);
    store.save().unwrap();
    store.record_displays(&[stored_display("card0-DP-1", mode_at(144_000), 200)]);
    store.save().unwrap();
    let entries = fs::read_dir(directory.path())
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .collect::<Vec<_>>();
    assert_eq!(
        entries,
        vec![OsString::from("desktop.json")],
        "every write is installed by rename and leaves no temporary behind"
    );
    assert_eq!(
        read_desktop_store(&store.path).into_contents().displays[0].mode,
        mode_at(144_000)
    );
}

#[test]
fn wall_clock_ticks_align_to_the_next_whole_second() {
    let at = |seconds: u64, nanos: u32| {
        UNIX_EPOCH + Duration::from_secs(seconds) + Duration::from_nanos(u64::from(nanos))
    };
    assert_eq!(
        duration_until_next_wall_second(at(12, 300_000_000)),
        Duration::from_nanos(700_000_000) + WALL_SECOND_TICK_MARGIN
    );
    assert_eq!(
        duration_until_next_wall_second(at(12, 999_999_999)),
        Duration::from_nanos(1) + WALL_SECOND_TICK_MARGIN
    );
    assert_eq!(
        duration_until_next_wall_second(at(12, 0)),
        Duration::from_secs(1) + WALL_SECOND_TICK_MARGIN,
        "a tick landing on the exact boundary waits a full second, not none"
    );
    assert_eq!(
        duration_until_next_wall_second(UNIX_EPOCH - Duration::from_secs(1)),
        Duration::from_secs(1),
        "a pre-epoch clock still ticks instead of stalling the source"
    );
}

/// Clock ticks aim past the next second boundary rather than landing on it so wall-clock drift
/// under the monotonic timer cannot double-show or skip a second (wait stays under 2s from any
/// phase).
#[test]
fn every_second_gets_exactly_one_tick_that_falls_inside_it() {
    let at = |seconds: u64, nanos: u32| {
        UNIX_EPOCH + Duration::from_secs(seconds) + Duration::from_nanos(u64::from(nanos))
    };
    for nanos in [0, 1, 999_999, 300_000_000, 999_000_000, 999_999_999] {
        let now = at(12, nanos);
        let next = now + duration_until_next_wall_second(now);
        assert!(
            next > at(13, 0),
            "a tick reading .{nanos:09} must aim past the crossing, not at it"
        );
        assert!(
            next < at(14, 0),
            "a tick reading .{nanos:09} must not skip second 13"
        );
        assert_eq!(
            epoch_seconds(now),
            Some(12),
            "a tick reading .{nanos:09} shows the second it fell in"
        );
        assert_eq!(
            epoch_seconds(next),
            Some(13),
            "the tick it schedules shows the very next second"
        );
    }
    assert_eq!(
        epoch_seconds(UNIX_EPOCH - Duration::from_nanos(1)),
        None,
        "a pre-epoch reading names no second instead of a fabricated one"
    );
}

/// Wake-up deadlines only move earlier: re-arming on every repeated generation response would push
/// the deadline out on every pointer event and starve animations.
#[test]
fn a_repeated_wake_up_request_never_pushes_its_own_deadline_out() {
    let now = crate::clock::behaviour();
    let frame = 16_000;
    let WakeRearm::Arm(deadline) = wake_rearm(None, Some(frame), now) else {
        panic!("the first request must arm a timer");
    };
    assert_eq!(deadline, now + Duration::from_micros(frame));
    for after_micros in [1, 4_000, frame] {
        assert_eq!(
            wake_rearm(
                Some(deadline),
                Some(frame),
                now + Duration::from_micros(after_micros)
            ),
            WakeRearm::Keep,
            "a request no earlier than the pending wake-up must keep it"
        );
    }
    assert_eq!(
        wake_rearm(Some(deadline), None, now),
        WakeRearm::Cancel,
        "a desktop that stopped animating must stop being woken"
    );
    assert_eq!(
        wake_rearm(None, None, now),
        WakeRearm::Cancel,
        "an idle desktop asks for nothing and holds no timer"
    );
    // Only a genuinely earlier deadline replaces the pending one: a
    // desktop starting a second, faster animation must not have to wait
    // out the slower one it already asked for.
    let sooner = now + Duration::from_micros(1_000);
    assert_eq!(
        wake_rearm(Some(deadline), Some(1_000), sooner),
        WakeRearm::Arm(sooner + Duration::from_micros(1_000))
    );
}

#[test]
fn an_expired_desktop_wake_waits_for_queued_input_and_remains_cancelable() {
    for released in [false, true] {
        let mut event_loop = EventLoop::<()>::try_new().unwrap();
        let handle = event_loop.handle();
        let deadline = crate::clock::behaviour();
        let mut pending = Some(PendingDesktopWake::register(&handle, deadline).unwrap());
        assert!(PendingDesktopWake::take_due(&mut pending).is_none());
        event_loop.dispatch(Some(Duration::ZERO), &mut ()).unwrap();
        assert!(pending.as_ref().unwrap().due.get());

        // The press and release can straddle input drains while both precede
        // this expired timer's dispatch. The release's adopted state cancels
        // repeat before any generation wake is delivered; a held key keeps it.
        let request = if released { None } else { Some(600_000) };
        match wake_rearm(Some(deadline), request, crate::clock::behaviour()) {
            WakeRearm::Cancel => pending.take().unwrap().cancel(&handle),
            WakeRearm::Keep => {}
            WakeRearm::Arm(_) => panic!("an expired wake cannot move later"),
        }
        assert_eq!(
            PendingDesktopWake::take_due(&mut pending).is_some(),
            !released
        );
        assert!(PendingDesktopWake::take_due(&mut pending).is_none());

        // Canceling an expired timer must also leave subsequent registrations
        // usable, rather than removing a stale event-loop token.
        let mut next =
            Some(PendingDesktopWake::register(&handle, crate::clock::behaviour()).unwrap());
        event_loop.dispatch(Some(Duration::ZERO), &mut ()).unwrap();
        assert!(PendingDesktopWake::take_due(&mut next).is_some());
    }
}

/// Under the harness's mocked clock no loop timer is armed: a wake-up is due
/// exactly when the clock has been moved to its deadline, real time having no
/// timer to fire, and cancelling one removes nothing from the loop.
#[test]
fn a_mocked_clock_wake_is_due_only_once_that_clock_reaches_it() {
    seeddesk_test_seal::seal_test!();
    let directory = tempfile::tempdir().unwrap();
    let clock = crate::clock::harness::HarnessClock::install(directory.path());
    let mut event_loop = EventLoop::<()>::try_new().unwrap();
    let handle = event_loop.handle();
    assert!(!crate::clock::behaviour_is_real());
    let deadline = crate::clock::behaviour() + Duration::from_millis(500);
    let mut pending = Some(PendingDesktopWake::register(&handle, deadline).unwrap());
    assert!(
        pending.as_ref().is_some_and(|wake| wake.timer.is_none()),
        "a loop timer counting real time was armed for a wake-up on the mocked clock"
    );
    event_loop.dispatch(Some(Duration::ZERO), &mut ()).unwrap();
    assert!(PendingDesktopWake::take_due(&mut pending).is_none());
    clock.advance(Duration::from_millis(499));
    assert!(PendingDesktopWake::take_due(&mut pending).is_none());
    clock.advance(Duration::from_millis(1));
    assert!(PendingDesktopWake::take_due(&mut pending).is_some());
    assert_eq!(clock.elapsed(), Duration::from_millis(500));

    let cancelled = PendingDesktopWake::register(&handle, crate::clock::behaviour()).unwrap();
    cancelled.cancel(&handle);
    event_loop.dispatch(Some(Duration::ZERO), &mut ()).unwrap();
}

/// One desktop, as the broker snapshots one to answer a key against: no
/// wake-up, because a wake-up lives in the broker's timer rather than in
/// the desktop it was asked about.
pub(crate) fn keyed_desktop() -> DesktopState {
    DesktopState {
        schema: DESKTOP_STATE_SCHEMA,
        display_change: DisplayChange::Idle,
        revision: 12,
        repository_catalog_id: String::new(),
        pointer: crate::model::Point { x: 640.0, y: 360.0 },
        pointer_cursor: PointerCursor::Default,
        active_drag: None,
        activity: Default::default(),
        keyboard: Default::default(),
        input_routing: Default::default(),
        power: Default::default(),
        idle_inhibitors: Vec::new(),
        remote_input: Vec::new(),
        outputs: vec![rect(0, 0, 1920, 1080)],
        displays: Vec::new(),
        disabled_displays: Vec::new(),
        windows: Vec::new(),
        inlays: Vec::new(),
        layer_surfaces: Vec::new(),
        focused_layer_surface: None,
        desktop_tools: Default::default(),
        open_path_links: Vec::new(),
        captures: Vec::new(),
        clipboard_history: Vec::new(),
        service_sockets: Vec::new(),
        application_session_control: ApplicationSessionControl::default(),
        focused_window: None,
        target_geometry: Default::default(),
        theme_access: None,
        keyboard_hold: None,
        claimed_pointer_buttons: Vec::new(),
        claimed_swipe_fingers: Vec::new(),
        pointer_hold: None,
        pointer_borrowed: false,
        input_access: Default::default(),
        keyboard_delivery: None,
        keyboard_delivery_state: Default::default(),
        appearance: DesktopAppearance::default(),
        scene: Vec::new(),
        scene_rasters: Vec::new(),
        scene_id: scene_identity(&[]),
        scene_splice: None,
        scene_raster_splice: None,
        capture_scene: Vec::new(),
        capture_scene_rasters: Vec::new(),
        capture_scene_id: scene_identity(&[]),
        capture_scene_splice: None,
        capture_scene_raster_splice: None,
        capture_scene_plane: ScenePlane::Chrome,
        background: Vec::new(),
        background_rasters: Vec::new(),
        background_id: scene_identity(&[]),
        background_splice: None,
        background_raster_splice: None,
        generation_state: serde_json::Value::Null,
        prepared_executables: Vec::new(),
        background_work_unavailable: None,
        persistent_state: serde_json::Value::Null,
        wake_after_micros: None,
    }
}

/// A key release may alter only the wake-up field of an otherwise unchanged DesktopState; dropping
/// that restatement leaves the old repeat timer armed so the next keypress inherits elapsed repeat
/// time and immediately double-types.
#[test]
fn a_key_that_leaves_the_desktop_alone_still_restates_its_wake_up() {
    let before = keyed_desktop();
    let asking = DesktopState {
        wake_after_micros: Some(600_000),
        ..before.clone()
    };
    let outcome = PendingKeyOutcome::of(&before, asking, DesktopAction::None).unwrap();
    assert!(
        outcome.state.is_none(),
        "a desktop that only asked to be woken has not moved, and adopting it would \
         reconfigure windows and the seat's pointer for a keystroke that changed neither"
    );
    assert_eq!(
        outcome.wake_after_micros,
        Some(600_000),
        "the wake-up a key answer asked for must reach the timer whether or not the \
         desktop above it moved"
    );
    let letting_go = PendingKeyOutcome::of(&before, before.clone(), DesktopAction::None).unwrap();
    assert!(letting_go.state.is_none());
    assert_eq!(
        letting_go.wake_after_micros, None,
        "a key that ended the one thing this desktop was being woken for must end the \
         wake-up with it"
    );
    // A desktop that really moved still travels whole, with the wake-up it
    // asked for inside it: adopting that state is what aims the timer.
    let typed = DesktopState {
        focused_window: Some(3),
        wake_after_micros: Some(600_000),
        ..before.clone()
    };
    let outcome = PendingKeyOutcome::of(&before, typed.clone(), DesktopAction::None).unwrap();
    assert_eq!(outcome.state, Some(typed));
    assert_eq!(outcome.wake_after_micros, Some(600_000));
}

#[test]
fn tm_conversion_produces_civil_wall_clock_fields() {
    let mut tm = unsafe { std::mem::zeroed::<libc::tm>() };
    tm.tm_year = 126;
    tm.tm_mon = 7;
    tm.tm_mday = 4;
    tm.tm_hour = 17;
    tm.tm_min = 5;
    tm.tm_sec = 60;
    assert_eq!(
        wall_clock_time_from_tm(&tm),
        Some(WallClockTime {
            year: 2026,
            month: 8,
            day: 4,
            hour: 17,
            minute: 5,
            second: 60,
        }),
        "libc's 1900-based year, 0-based month, and leap second must map through"
    );
    tm.tm_hour = -1;
    assert_eq!(
        wall_clock_time_from_tm(&tm),
        None,
        "a nonsensical broken-down time is dropped instead of delivered"
    );
}

#[test]
fn wayland_repeat_info_comes_from_generation_policy() {
    assert_eq!(
        wayland_repeat_info(KeyRepeatPolicy::Disabled).unwrap(),
        (0, 0)
    );
    assert_eq!(
        wayland_repeat_info(KeyRepeatPolicy::Enabled {
            delay_millis: 600,
            rate_hz: 25,
        })
        .unwrap(),
        (600, 25)
    );
    assert!(wayland_repeat_info(KeyRepeatPolicy::Enabled {
        delay_millis: 600,
        rate_hz: 0,
    })
    .is_err());
}

struct CatalogFixture {
    catalog: GenerationCatalog,
    candidate_id: String,
    bundle: PathBuf,
    applications: PathBuf,
    snapshots: PathBuf,
    root: tempfile::TempDir,
}

impl CatalogFixture {
    #[track_caller]
    fn with_id(candidate_id: String) -> Self {
        let root = tempfile::tempdir().unwrap();
        let catalog_directory = root.path().join("bundles");
        let bundle = catalog_directory.join(&candidate_id);
        let applications = bundle.join("applications");
        fs::create_dir_all(&applications).unwrap();
        let snapshots = root.path().join("snapshots");
        fs::create_dir(&snapshots).unwrap();
        let catalog = GenerationCatalog {
            directory: OpenOptions::new()
                .read(true)
                .custom_flags(libc::O_DIRECTORY)
                .open(catalog_directory)
                .unwrap(),
            canonical_ref: root.path().join("canonical"),
            control_socket: root.path().join("control.sock"),
            snapshot_directory: snapshots.clone(),
        };
        Self {
            catalog,
            candidate_id,
            bundle,
            applications,
            snapshots,
            root,
        }
    }

    #[track_caller]
    fn new() -> Self {
        Self::with_id("a".repeat(64))
    }

    #[track_caller]
    fn write_executables(&self, desktop: &[u8], renderer: &[u8]) {
        write_mode(&self.bundle.join("seeddesk-desktop"), desktop, 0o500);
        write_mode(&self.bundle.join("seeddesk-renderer"), renderer, 0o500);
    }

    #[track_caller]
    fn snapshot_candidate(&self) -> anyhow::Result<CandidateSnapshot> {
        self.catalog
            .snapshot(&GenerationTarget::Candidate(self.candidate_id.clone()))
    }

    #[track_caller]
    fn snapshot_count(&self) -> usize {
        fs::read_dir(&self.snapshots).unwrap().count()
    }
}

#[test]
fn canonical_and_preview_targets_snapshot_only_content_addressed_bundles() {
    let desktop_bytes = b"candidate";
    let renderer_bytes = b"renderer";
    let candidate_id = generation_content_id(BTreeMap::from([
        (
            "seeddesk-desktop".to_owned(),
            (
                u64::try_from(desktop_bytes.len()).unwrap(),
                Sha256::digest(desktop_bytes).into(),
            ),
        ),
        (
            "seeddesk-renderer".to_owned(),
            (
                u64::try_from(renderer_bytes.len()).unwrap(),
                Sha256::digest(renderer_bytes).into(),
            ),
        ),
    ]))
    .unwrap();
    assert_eq!(
        candidate_id,
        "7b2e2d08373eff65b5ca08114e4e4e4776e1ff01589ba691d124c26607c9fcc9"
    );
    let fixture = CatalogFixture::with_id(candidate_id.clone());
    fixture.write_executables(desktop_bytes, renderer_bytes);
    seeddesk_atomic_file::write(&fixture.catalog.canonical_ref, format!("{candidate_id}\n"))
        .unwrap();

    let canonical = fixture
        .catalog
        .snapshot(&GenerationTarget::Canonical)
        .unwrap();
    let worker_catalog = fixture.catalog.try_clone().unwrap();
    let worker_candidate_id = candidate_id.clone();
    let preview = thread::spawn(move || {
        let deadline = OperationDeadline::after(Duration::from_secs(60), "test snapshot");
        worker_catalog.snapshot_with_deadline(
            &GenerationTarget::Candidate(worker_candidate_id),
            Some(&deadline),
        )
    })
    .join()
    .unwrap()
    .unwrap();
    assert_eq!(canonical.candidate_id, candidate_id);
    assert_eq!(preview.candidate_id, candidate_id);
    assert_eq!(fs::read(&canonical.desktop).unwrap(), desktop_bytes);
    assert_eq!(fs::read(&preview.desktop).unwrap(), desktop_bytes);
    assert_eq!(
        fs::read(&canonical.renderer_executable).unwrap(),
        renderer_bytes
    );
    assert_eq!(
        fs::read(&preview.renderer_executable).unwrap(),
        renderer_bytes
    );
    assert!(fixture
        .catalog
        .snapshot(&GenerationTarget::Candidate("../canonical".to_owned()))
        .is_err());
}

#[test]
fn rejected_candidate_snapshot_removes_its_partial_root_copy() {
    let fixture = CatalogFixture::new();
    fixture.write_executables(b"not-the-named-content", b"renderer");
    assert!(fixture.snapshot_candidate().is_err());
    assert_eq!(fixture.snapshot_count(), 0);
}

#[test]
fn candidate_snapshot_rejects_excess_application_entries_before_copying() {
    let fixture = CatalogFixture::new();
    fixture.write_executables(b"desktop", b"renderer");
    for index in 0..=MAX_APPLICATIONS {
        write_mode(
            &fixture.applications.join(format!("app-{index}")),
            b"app",
            0o500,
        );
    }

    let error = fixture.snapshot_candidate().unwrap_err();
    assert!(format!("{error:#}").contains("entry limit"));
    assert_eq!(fixture.snapshot_count(), 0);
}

#[test]
fn candidate_snapshot_rejects_per_file_and_aggregate_size_excess() {
    #[track_caller]
    fn fixture_with_sizes(sizes: &[u64]) -> CatalogFixture {
        let fixture = CatalogFixture::new();
        let create_sized = |path: &Path, size: u64| {
            #[allow(clippy::disallowed_methods)]
            // atomic-write: exempt builds the fixture before anything reads it
            File::create(path).unwrap().set_len(size).unwrap();
            fs::set_permissions(path, fs::Permissions::from_mode(0o500)).unwrap();
        };
        create_sized(&fixture.bundle.join("seeddesk-desktop"), sizes[0]);
        write_mode(
            &fixture.bundle.join("seeddesk-renderer"),
            b"renderer",
            0o500,
        );
        for (index, size) in sizes.iter().copied().enumerate().skip(1) {
            create_sized(&fixture.applications.join(format!("app-{index}")), size);
        }
        fixture
    }

    let fixture = fixture_with_sizes(&[MAX_GENERATION_ARTIFACT_BYTES + 1]);
    let error = fixture.snapshot_candidate().unwrap_err();
    assert!(format!("{error:#}").contains("artifact limit"));

    let fixture = fixture_with_sizes(&[MAX_GENERATION_ARTIFACT_BYTES; 5]);
    let error = fixture.snapshot_candidate().unwrap_err();
    assert!(format!("{error:#}").contains("aggregate limit"));
}

#[test]
fn canonical_reference_rejects_symlinks_and_unterminated_ids() {
    let root = tempfile::tempdir().unwrap();
    let reference = root.path().join("canonical");
    let candidate_id = "a".repeat(64);
    seeddesk_atomic_file::write(&reference, &candidate_id).unwrap();
    assert!(read_canonical_generation(&reference).is_err());

    let target = root.path().join("target");
    seeddesk_atomic_file::write(&target, format!("{candidate_id}\n")).unwrap();
    fs::remove_file(&reference).unwrap();
    std::os::unix::fs::symlink(&target, &reference).unwrap();
    assert!(read_canonical_generation(&reference).is_err());
}

#[test]
fn canonical_reference_and_catalog_artifacts_reject_fifos_without_blocking() {
    let fixture = CatalogFixture::new();
    let canonical_fifo = fixture.root.path().join("canonical-fifo");
    make_fifo(&canonical_fifo);
    let error = read_canonical_generation(&canonical_fifo).unwrap_err();
    assert!(format!("{error:#}").contains("bounded regular file"));

    make_fifo(&fixture.bundle.join("seeddesk-desktop"));
    write_mode(
        &fixture.bundle.join("seeddesk-renderer"),
        b"renderer",
        0o500,
    );
    let error = fixture.snapshot_candidate().unwrap_err();
    assert!(format!("{error:#}").contains("executable regular file"));
    assert_eq!(fixture.snapshot_count(), 0);
}

#[test]
fn physical_canonical_reload_cannot_be_replaced_by_a_candidate() {
    let canonical = GenerationTarget::Canonical;
    let first_candidate = GenerationTarget::Candidate("a".repeat(64));
    let second_candidate = GenerationTarget::Candidate("b".repeat(64));

    assert!(!reload_target_can_replace(&canonical, &first_candidate));
    assert!(reload_target_can_replace(&first_candidate, &canonical));
    assert!(reload_target_can_replace(
        &first_candidate,
        &second_candidate
    ));
    assert!(reload_target_can_replace(&canonical, &canonical));
}

#[test]
fn generation_control_connections_are_globally_bounded_and_reusable() {
    let active = Arc::new(AtomicUsize::new(0));
    let permits = (0..MAX_GENERATION_CONTROL_CONNECTIONS)
        .map(|_| {
            acquire_generation_control_connection(&active)
                .expect("a connection below the global limit gets a permit")
        })
        .collect::<Vec<_>>();
    assert_eq!(
        active.load(Ordering::Acquire),
        MAX_GENERATION_CONTROL_CONNECTIONS
    );
    assert!(acquire_generation_control_connection(&active).is_none());

    drop(permits);
    assert_eq!(active.load(Ordering::Acquire), 0);
    assert!(acquire_generation_control_connection(&active).is_some());
}

#[test]
fn idle_inhibitor_connections_are_bounded_globally_and_per_launch() {
    let active = Arc::new(AtomicUsize::new(0));
    let permits = (0..MAX_IDLE_INHIBITOR_CONNECTIONS)
        .map(|_| {
            acquire_idle_inhibitor_connection(&active)
                .expect("a connection below the global limit gets a permit")
        })
        .collect::<Vec<_>>();
    assert!(acquire_idle_inhibitor_connection(&active).is_none());
    drop(permits);
    assert_eq!(active.load(Ordering::Acquire), 0);

    let launch = 41;
    let connections = (0..MAX_IDLE_INHIBITOR_CONNECTIONS_PER_LAUNCH)
        .map(|index| {
            (
                u64::try_from(index).unwrap(),
                ApplicationIdleInhibitorConnection {
                    application_id: "reader".to_owned(),
                    launch_pid: launch,
                    count: 0,
                },
            )
        })
        .collect::<BTreeMap<_, _>>();
    assert!(!application_launch_may_open_idle_inhibitor_connection(
        &connections,
        launch
    ));
    assert!(application_launch_may_open_idle_inhibitor_connection(
        &connections,
        launch + 1
    ));
}

/// An enclosing broker deadline cuts off a request write unconditionally, whereas the protocol
/// timeout measures silence since the last byte moved (see
/// a_progressing_exchange_is_bounded_by_silence_rather_than_by_its_size).
#[test]
fn desktop_protocol_request_writes_time_out_when_a_candidate_stops_reading() {
    let mut child = Command::new("/usr/bin/sleep")
        .arg("infinity")
        .stdin(Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = child.stdin.take().unwrap();
    let payload = vec![b'x'; 256 * 1024];
    let error = write_protocol_line(
        &mut input,
        &payload,
        &mut ExchangeDeadline::new(Some(
            GENERATION_RESPONSE.deadline(Duration::from_millis(25)),
        )),
    )
    .unwrap_err();
    let _ = child.kill();
    let _ = child.wait();
    assert!(format!("{error:#}").contains("timed out"));
}

/// Retiring a large working exchange breaks session input until Super+W, so the protocol timeout
/// runs from last progress while only the overall ceiling and outer operation deadline run from
/// start.
#[test]
fn a_progressing_exchange_is_bounded_by_silence_rather_than_by_its_size() {
    let started = GENERATION_RESPONSE.now();
    let mut deadline = ExchangeDeadline::new(None);
    let first = deadline.expires_at();
    assert!(first > started, "a fresh exchange has time to answer");
    deadline.progressed();
    assert!(
        deadline.expires_at() > first,
        "bytes crossing the pipe must buy the peer more time"
    );
    // However long it keeps progressing, one exchange cannot outlast the
    // ceiling: a desktop that cannot finish one is not answering input.
    for _ in 0..1000 {
        deadline.progressed();
    }
    assert!(
        deadline.expires_at() <= started + GENERATION_EXCHANGE_CEILING,
        "progress must not push one exchange past its ceiling"
    );
    let outer = GENERATION_RESPONSE.deadline(Duration::from_millis(5));
    let mut protected = ExchangeDeadline::new(Some(outer));
    protected.progressed();
    assert_eq!(protected.expires_at(), outer);
}

#[test]
fn controlled_activation_cancellation_and_start_are_atomic() {
    let cancelled = AtomicU8::new(CONTROL_RELOAD_PENDING);
    assert!(cancel_pending_control_reload(&cancelled));
    assert!(!start_pending_control_reload(&cancelled));
    assert_eq!(cancelled.load(Ordering::Acquire), CONTROL_RELOAD_CANCELLED);

    let started = AtomicU8::new(CONTROL_RELOAD_PENDING);
    assert!(start_pending_control_reload(&started));
    assert!(!cancel_pending_control_reload(&started));
    assert_eq!(started.load(Ordering::Acquire), CONTROL_RELOAD_STARTED);
}

#[test]
fn a_cancelled_preparation_cannot_be_finished_or_answered_later() {
    let lifecycle = Arc::new(AtomicU8::new(CONTROL_RELOAD_PENDING));
    assert!(cancel_pending_control_reload(&lifecycle));
    let (sender, receiver) = mpsc::sync_channel(1);

    finish_controlled_reload(
        ControlledReloadResponse {
            sender,
            lifecycle: Arc::clone(&lifecycle),
        },
        GenerationControlResponse::Rejected {
            version: GENERATION_CONTROL_VERSION,
            reason: "late result".to_owned(),
        },
    );

    assert_eq!(lifecycle.load(Ordering::Acquire), CONTROL_RELOAD_CANCELLED);
    assert!(matches!(
        receiver.try_recv(),
        Err(mpsc::TryRecvError::Disconnected)
    ));
}

#[test]
fn snapshot_and_swap_bounds_fit_inside_the_control_request_window() {
    assert!(
        MAX_GENERATION_SNAPSHOT_DURATION + MAX_RELOAD_TRANSACTION_DURATION
            < GENERATION_CONTROL_IO_TIMEOUT
    );
}

#[test]
fn active_confirmation_is_a_candidate_and_token_compare_and_swap_guard() {
    let candidate_id = "a".repeat(64);
    let active = ActiveGenerationIdentity {
        candidate_id: candidate_id.clone(),
        build_id: "test-build".to_owned(),
        activation_token: "550e8400-e29b-41d4-a716-446655440000".to_owned(),
        renderer_executable: PathBuf::from("/active/seeddesk-renderer"),
    };
    assert!(matches!(
        confirm_active_identity(
            &active,
            &candidate_id,
            "550e8400-e29b-41d4-a716-446655440000",
            false,
        ),
        GenerationControlResponse::Confirmed { .. }
    ));
    assert!(matches!(
        confirm_active_identity(
            &active,
            &candidate_id,
            "550e8400-e29b-41d4-a716-446655440001",
            false,
        ),
        GenerationControlResponse::Rejected { .. }
    ));
    assert!(matches!(
        confirm_active_identity(
            &active,
            &candidate_id,
            "550e8400-e29b-41d4-a716-446655440000",
            true,
        ),
        GenerationControlResponse::Rejected { reason, .. }
            if reason.contains("reload is armed")
    ));
}

#[test]
fn bundled_replacement_confirmation_compares_the_whole_committed_identity() {
    let request_id = "b".repeat(64);
    let token = "550e8400-e29b-41d4-a716-446655440000";
    let active = ActiveBundledApplicationReplacement {
        request_id: request_id.clone(),
        build_id: "exact-build".to_owned(),
        applications: vec!["other-tool".to_owned(), "standing-tool".to_owned()],
        activation_token: token.to_owned(),
    };
    let applications = active.applications.clone();
    assert!(matches!(
        confirm_bundled_replacement_identity(
            Some(&active),
            &request_id,
            "exact-build",
            &applications,
            token,
            false,
        ),
        GenerationControlResponse::BundledApplicationsConfirmed {
            request_id: confirmed,
            build_id,
            applications: confirmed_applications,
            activation_token,
            ..
        } if confirmed == request_id
            && build_id == "exact-build"
            && confirmed_applications == applications
            && activation_token == token
    ));

    assert!(matches!(
        confirm_bundled_replacement_identity(
            None,
            &request_id,
            "exact-build",
            &applications,
            token,
            false,
        ),
        GenerationControlResponse::Rejected { .. }
    ));
    for (description, other_request, other_build, other_applications, other_token) in [
        (
            "another request",
            &"c".repeat(64),
            "exact-build",
            &applications,
            token,
        ),
        (
            "another build",
            &request_id,
            "other-build",
            &applications,
            token,
        ),
        (
            "another application set",
            &request_id,
            "exact-build",
            &vec!["standing-tool".to_owned()],
            token,
        ),
        (
            "another token",
            &request_id,
            "exact-build",
            &applications,
            "550e8400-e29b-41d4-a716-446655440001",
        ),
    ] {
        assert!(
            matches!(
                confirm_bundled_replacement_identity(
                    Some(&active),
                    other_request,
                    other_build,
                    other_applications,
                    other_token,
                    false,
                ),
                GenerationControlResponse::Rejected { .. }
            ),
            "{description} was confirmed as the committed replacement"
        );
    }

    // A registry a pending reload is about to replace cannot honestly be
    // reported as one a caller may still act on.
    assert!(matches!(
        confirm_bundled_replacement_identity(
            Some(&active),
            &request_id,
            "exact-build",
            &applications,
            token,
            true,
        ),
        GenerationControlResponse::Rejected { reason, .. }
            if reason.contains("reload is armed")
    ));

    // The set has one wire form, so the same IDs in another order or
    // repeated are not the identity that was recorded.
    assert!(sorted_unique_application_ids(&applications));
    assert!(sorted_unique_application_ids(&["only".to_owned()]));
    assert!(!sorted_unique_application_ids(&[
        "standing-tool".to_owned(),
        "other-tool".to_owned()
    ]));
    assert!(!sorted_unique_application_ids(&[
        "other-tool".to_owned(),
        "other-tool".to_owned()
    ]));
}

#[test]
fn generation_control_wire_accepts_exact_commands_and_rejects_extensions() {
    #[track_caller]
    fn decode(raw: &str) -> GenerationControlCommand {
        serde_json::from_str::<GenerationControlRequest>(raw)
            .unwrap()
            .command
    }
    #[track_caller]
    fn reject(raw: &str) {
        assert!(
            serde_json::from_str::<GenerationControlRequest>(raw).is_err(),
            "expected generation control wire rejection for: {raw}"
        );
    }
    let candidate_id = "a".repeat(64);
    assert!(matches!(
        decode(&format!(
            r#"{{"version":7,"command":"activate_bundle","candidate_id":"{candidate_id}"}}"#
        )),
        GenerationControlCommand::ActivateBundle {
            candidate_id: decoded
        } if decoded == candidate_id
    ));
    reject(&format!(
        r#"{{"version":7,"command":"activate_bundle","candidate_id":"{candidate_id}","unexpected":true}}"#
    ));
    let direct = format!(
        r#"{{"version":7,"command":"activate_applications","preview_id":"{candidate_id}","build_id":"exact-build","catalog":"/workspace/target/catalog.json","applications":{{"changed-app":"/workspace/target/release/seeddesk-app-changed-app"}},"removed":["old-app"]}}"#
    );
    assert!(matches!(
        decode(&direct),
        GenerationControlCommand::ActivateApplications {
            preview_id,
            build_id,
            catalog,
            applications,
            removed,
        } if preview_id == candidate_id
            && build_id == "exact-build"
            && catalog == Path::new("/workspace/target/catalog.json")
            && applications.contains_key("changed-app")
            && removed.contains("old-app")
    ));
    // A preview of several builds, exactly as the controller's own wire test
    // encodes it, and nothing beside its fields.
    let builds = r#"{"version":7,"command":"activate_application_builds","preview_id":"0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef","build_id":"preview-build","catalogs":{"build-one":"/workspace/target/builds/build-one.json","build-two":"/workspace/target/builds/build-two.json"},"applications":{"first-app":"/workspace/target/release/seeddesk-app-first-app","second-app":"/workspace/target/release/seeddesk-app-second-app"},"removed":["old-app"]}"#;
    assert!(matches!(
        decode(builds),
        GenerationControlCommand::ActivateApplicationBuilds {
            preview_id,
            build_id,
            catalogs,
            applications,
            removed,
        } if preview_id == "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef"
            && build_id == "preview-build"
            && catalogs["build-one"] == Path::new("/workspace/target/builds/build-one.json")
            && catalogs["build-two"] == Path::new("/workspace/target/builds/build-two.json")
            && applications.len() == 2
            && removed.contains("old-app")
    ));
    reject(&builds.replace(
        r#""removed":["old-app"]"#,
        r#""removed":["old-app"],"catalog":"/workspace/target/catalog.json""#,
    ));
    // The replacement request matches v3; the version bumped because the reply gained a field,
    // ensuring an older controller receives an explicit refusal rather than a decode error.
    let replacement = format!(
        r#"{{"version":7,"command":"replace_bundled_applications","request_id":"{candidate_id}","build_id":"exact-build","applications":{{"standing-tool":"/var/lib/seeddesk/incoming/standing-tool"}}}}"#
    );
    assert!(matches!(
        decode(&replacement),
        GenerationControlCommand::ReplaceBundledApplications {
            request_id,
            build_id,
            applications,
        } if request_id == candidate_id
            && build_id == "exact-build"
            && applications["standing-tool"]
                == Path::new("/var/lib/seeddesk/incoming/standing-tool")
    ));
    reject(&format!(
        r#"{{"version":7,"command":"replace_bundled_applications","request_id":"{candidate_id}","build_id":"exact-build","applications":{{}},"catalog":"/workspace/catalog.json"}}"#
    ));
    assert!(serde_json::from_str::<GenerationControlRequest>(&format!(
        r#"{{"version":{future_version},"command":"replace_bundled_applications","request_id":"{candidate_id}","build_id":"exact-build","applications":{{}}}}"#,
        future_version = GENERATION_CONTROL_VERSION + 1,
    ))
    .is_ok_and(|request| request.version != GENERATION_CONTROL_VERSION));
    let activation_token = "550e8400-e29b-41d4-a716-446655440000";
    assert_eq!(
        serde_json::to_value(GenerationControlResponse::ApplicationsReplaced {
            version: GENERATION_CONTROL_VERSION,
            request_id: candidate_id.clone(),
            build_id: "exact-build".to_owned(),
            applications: vec!["standing-tool".to_owned()],
            activation_token: activation_token.to_owned(),
        })
        .unwrap(),
        serde_json::json!({
            "status": "applications_replaced",
            "version": GENERATION_CONTROL_VERSION,
            "request_id": candidate_id,
            "build_id": "exact-build",
            "applications": ["standing-tool"],
            "activation_token": activation_token,
        })
    );

    let confirmation = format!(
        r#"{{"version":7,"command":"confirm_bundled_applications","request_id":"{candidate_id}","build_id":"exact-build","applications":["other-tool","standing-tool"],"activation_token":"{activation_token}"}}"#
    );
    assert!(matches!(
        decode(&confirmation),
        GenerationControlCommand::ConfirmBundledApplications {
            request_id,
            build_id,
            applications,
            activation_token: decoded_token,
        } if request_id == candidate_id
            && build_id == "exact-build"
            && applications == vec!["other-tool".to_owned(), "standing-tool".to_owned()]
            && decoded_token == activation_token
    ));
    reject(&format!(
        r#"{{"version":7,"command":"confirm_bundled_applications","request_id":"{candidate_id}","build_id":"exact-build","applications":["standing-tool"],"activation_token":"{activation_token}","catalog":"/workspace/catalog.json"}}"#
    ));
    assert_eq!(
        serde_json::to_value(GenerationControlResponse::BundledApplicationsConfirmed {
            version: GENERATION_CONTROL_VERSION,
            request_id: candidate_id.clone(),
            build_id: "exact-build".to_owned(),
            applications: vec!["standing-tool".to_owned()],
            activation_token: activation_token.to_owned(),
        })
        .unwrap(),
        serde_json::json!({
            "status": "bundled_applications_confirmed",
            "version": GENERATION_CONTROL_VERSION,
            "request_id": candidate_id,
            "build_id": "exact-build",
            "applications": ["standing-tool"],
            "activation_token": activation_token,
        })
    );

    assert!(matches!(
        decode(r#"{"version":7,"command":"broker_identity"}"#),
        GenerationControlCommand::BrokerIdentity {}
    ));
    reject(r#"{"version":7,"command":"broker_identity","unexpected":true}"#);
    assert!(matches!(
        decode(r#"{"version":7,"command":"observe_desktop"}"#),
        GenerationControlCommand::ObserveDesktop {}
    ));
    reject(r#"{"version":7,"command":"observe_desktop","include_titles":true}"#);
    assert!(matches!(
        decode(r#"{"version":7,"command":"ui_inventory"}"#),
        GenerationControlCommand::UiInventory {}
    ));
    reject(r#"{"version":7,"command":"ui_inventory","include_pixels":true}"#);
    // Two numbers and nothing else: a request that raises how often the
    // content-free record is written can carry no other instruction.
    assert!(matches!(
        decode(
            r#"{"version":7,"command":"capture_performance","interval_seconds":1,"window_seconds":60}"#
        ),
        GenerationControlCommand::CapturePerformance {
            interval_seconds: 1,
            window_seconds: 60,
        }
    ));
    reject(
        r#"{"version":7,"command":"capture_performance","interval_seconds":1,"window_seconds":60,"directory":"/tmp"}"#,
    );
    reject(r#"{"version":7,"command":"capture_performance","interval_seconds":1}"#);
}

#[test]
fn broker_identity_response_serializes_with_stable_wire_shape() {
    let encoded = serde_json::to_value(GenerationControlResponse::Identity {
        version: GENERATION_CONTROL_VERSION,
        build_id: "b".repeat(40),
    })
    .unwrap();
    assert_eq!(
        encoded,
        serde_json::json!({
            "status": "identity",
            "version": GENERATION_CONTROL_VERSION,
            "build_id": "b".repeat(40),
        })
    );
}

#[test]
fn desktop_observation_response_has_a_bounded_content_free_wire_shape() {
    let response = GenerationControlResponse::Observed {
        version: GENERATION_CONTROL_VERSION,
        observation: DesktopObservation {
            input: None,
            schema: DESKTOP_OBSERVATION_SCHEMA,
            sequence: 8,
            scene_revision: Some(5),
            session_id: "550e8400-e29b-41d4-a716-446655440000".to_owned(),
            broker_build_id: "broker-build".to_owned(),
            desktop_build_id: "desktop-build".to_owned(),
            launches_total: 1,
            launches_complete: true,
            windows_total: 1,
            windows_complete: true,
            outputs: vec![ObservedOutput {
                index: 0,
                name: "Virtual-1".to_owned(),
                geometry: rect(0, 0, 1280, 720),
                scale_percent: 100,
                primary: true,
                rendering: None,
            }],
            launches: vec![ObservedLaunch {
                serial: 4,
                application_id: "terminal".to_owned(),
                process: Some(ObservedProcess {
                    pid: 42,
                    start_ticks: 9001,
                }),
            }],
            windows: vec![ObservedWindow {
                id: 7,
                application_id: Some("terminal".to_owned()),
                launch_serial: Some(4),
                client_process: Some(ObservedProcess {
                    pid: 43,
                    start_ticks: 9002,
                }),
                mapped: true,
                shown: true,
                focused: true,
                geometry: rect(20, 30, 900, 600),
                output: Some(0),
                maximized: false,
                fullscreen: false,
            }],
        },
    };
    let encoded = serde_json::to_value(response).unwrap();
    assert_eq!(encoded["status"], "observed");
    assert_eq!(encoded["version"], GENERATION_CONTROL_VERSION);
    assert_eq!(encoded["observation"]["schema"], DESKTOP_OBSERVATION_SCHEMA);
    let window = &encoded["observation"]["windows"][0];
    assert_eq!(window["application_id"], "terminal");
    assert_eq!(window["client_process"]["pid"], 43);
    assert_eq!(window["client_process"]["start_ticks"], 9002);
    assert_eq!(window["geometry"]["width"], 900);
    assert!(window.get("title").is_none());
    assert!(window.get("client_app_id").is_none());
    assert!(window.get("controls").is_none());
    assert!(window.get("role").is_none());
}

#[test]
fn civil_clock_jumps_never_install_a_wall_time_deadline() {
    for clock in [
        UNIX_EPOCH - Duration::from_secs(1),
        UNIX_EPOCH,
        UNIX_EPOCH + Duration::from_secs(2_000_000_000),
        UNIX_EPOCH + Duration::from_secs(100_000),
    ] {
        let before = crate::clock::behaviour();
        let next = next_wall_second_deadline(clock);
        let after = crate::clock::behaviour();
        assert!(next > before);
        assert!(next <= after + Duration::from_secs(1) + WALL_SECOND_TICK_MARGIN);
    }
}

#[test]
fn keyboard_devices_share_one_press_until_the_last_matching_release() {
    let mut held = HashMap::new();
    let key = Keycode::new(66);
    let mut transition =
        |device: &str, state: KeyState| record_keyboard_transition(&mut held, device, key, state);
    assert!(transition("first", KeyState::Pressed));
    assert!(!transition("first", KeyState::Pressed));
    assert!(!transition("second", KeyState::Pressed));
    assert!(!transition("first", KeyState::Released));
    assert!(!transition("unrelated", KeyState::Released));
    assert!(transition("second", KeyState::Released));
    assert!(!transition("second", KeyState::Released));
    assert!(transition("first", KeyState::Pressed));
}

#[test]
fn keyboard_timestamps_survive_clock_wrap_and_synthetic_releases() {
    assert_eq!(
        extend_keyboard_timestamp(u64::from(u32::MAX) - 3, 2),
        u64::from(u32::MAX) + 3
    );
    assert_eq!(extend_keyboard_timestamp(55, 0), 55);
    assert_eq!(extend_keyboard_timestamp(55, 54), 55);
    assert_eq!(
        extend_keyboard_timestamp(0, u32::MAX - 1),
        u64::from(u32::MAX) - 1
    );
}

#[test]
fn asynchronous_preference_saves_and_display_confirmation_have_one_order() {
    let directory = tempfile::tempdir().unwrap();
    let mut store = store_in(directory.path());
    store.contents.generation = serde_json::json!({"mouse_devices": {"one": {"speed":0.4}}});
    let first = store.contents.generation.clone();
    store.save_later().unwrap();
    store.contents.generation = serde_json::json!({"mouse_devices": {"one": {"speed":0.7}}});
    store.record_displays(&[stored_display("card0-DP-1", mode_at(144_000), 150)]);
    store.save().unwrap();
    assert_eq!(
        read_desktop_store(&store.path).into_contents(),
        store.contents
    );
    assert_eq!(
        store.saved(),
        vec![DesktopStoreResult {
            request: None,
            state: first,
            error: None,
        }]
    );
}

#[test]
fn failed_asynchronous_preferences_produce_a_receipt_without_clobbering_the_store() {
    let directory = tempfile::tempdir().unwrap();
    let store = store_in(directory.path());
    store.save().unwrap();
    let before = fs::read(&store.path).unwrap();
    // A regular file cannot be a store directory; this fails even under root.
    let mut failing = store_in(&store.path);
    failing.contents.generation = serde_json::json!({"new":true});
    failing.save_later().unwrap();
    assert!(failing.save().is_err()); // ordered fence behind the asynchronous write
    let receipts = failing.saved();
    assert_eq!(receipts.len(), 1);
    assert!(receipts[0]
        .error
        .as_ref()
        .unwrap()
        .contains("could not be saved"));
    assert_eq!(fs::read(&store.path).unwrap(), before);
}

const ASKED_WORKER: Option<u32> = Some(1927);

/// One collection at a time is only an honest rule while every collection
/// ends. These prove the four endings the generation does not drive.
fn collecting_ui_inventory(
    deadline: Instant,
) -> (
    Option<PendingControlledUiInventory>,
    Arc<()>,
    mpsc::Receiver<GenerationControlResponse>,
) {
    let (response, answers) = mpsc::sync_channel(1);
    let reader = Arc::new(());
    let collecting = PendingControlledUiInventory {
        request: 7,
        sources_total: 1,
        sources_complete: true,
        windows: Vec::new(),
        response,
        reader: Arc::downgrade(&reader),
        deadline,
        worker: ASKED_WORKER,
    };
    (Some(collecting), reader, answers)
}

#[track_caller]
fn ui_inventory_refusal(answers: &mpsc::Receiver<GenerationControlResponse>) -> String {
    match answers.try_recv() {
        Ok(GenerationControlResponse::Rejected { reason, .. }) => reason,
        other => panic!("expected one refusal, got {:?}", other.is_ok()),
    }
}

/// When a reader closes or is killed, its pending collection must end immediately so the
/// single-slot lock does not refuse all later reads for the rest of the session.
#[test]
fn a_ui_inventory_collection_whose_reader_vanished_cannot_refuse_the_next_one() {
    let far = UI_INVENTORY_COLLECTION.deadline(MAX_UI_INVENTORY_COLLECTION);
    let (mut pending, reader, _answers) = collecting_ui_inventory(far);
    assert_eq!(
        retire_finished_ui_inventory(
            &mut pending,
            UI_INVENTORY_COLLECTION.now(),
            true,
            ASKED_WORKER
        ),
        None,
        "a reader that is still waiting keeps the collection it asked for"
    );
    assert!(pending.is_some());

    drop(reader);
    assert_eq!(
        retire_finished_ui_inventory(
            &mut pending,
            UI_INVENTORY_COLLECTION.now(),
            true,
            ASKED_WORKER
        ),
        Some(UiInventoryRetirement::ReaderGone)
    );
    assert!(
        pending.is_none(),
        "the next reader meets a free collection slot"
    );
}

/// The reader that is told is told what really happened. "Another collection
/// is in progress" would send it looking for a concurrent caller instead of
/// for the generation that never answered.
#[test]
fn an_expired_ui_inventory_collection_names_the_expiry_to_the_reader_it_kept() {
    let started = UI_INVENTORY_COLLECTION.now();
    let (mut pending, _reader, answers) =
        collecting_ui_inventory(started + MAX_UI_INVENTORY_COLLECTION);
    assert_eq!(
        retire_finished_ui_inventory(
            &mut pending,
            started + MAX_UI_INVENTORY_COLLECTION - Duration::from_millis(1),
            true,
            ASKED_WORKER,
        ),
        None,
        "a collection inside its own bound is still being collected"
    );

    assert_eq!(
        retire_finished_ui_inventory(
            &mut pending,
            started + MAX_UI_INVENTORY_COLLECTION,
            true,
            ASKED_WORKER,
        ),
        Some(UiInventoryRetirement::Expired)
    );
    assert!(pending.is_none());
    let reason = ui_inventory_refusal(&answers);
    assert!(
        reason.contains("did not answer")
            && reason.contains(&MAX_UI_INVENTORY_COLLECTION.as_secs().to_string()),
        "the refusal names the expiry and its bound: {reason}"
    );
}

#[test]
fn a_generation_that_stopped_answering_ends_its_ui_inventory_collection() {
    let (mut pending, _reader, answers) =
        collecting_ui_inventory(UI_INVENTORY_COLLECTION.deadline(MAX_UI_INVENTORY_COLLECTION));
    assert_eq!(
        retire_finished_ui_inventory(
            &mut pending,
            UI_INVENTORY_COLLECTION.now(),
            false,
            ASKED_WORKER
        ),
        Some(UiInventoryRetirement::GenerationUnavailable)
    );
    assert!(pending.is_none());
    let reason = ui_inventory_refusal(&answers);
    assert!(
        reason.contains("could not collect") && reason.contains("stopped answering"),
        "the refusal names the generation rather than a rival reader: {reason}"
    );
}

/// Guards a display-confirmation bug: display-revert recovery clears the dead worker's failure
/// before retirement checks run, which would orphan a pending collection until timeout unless
/// tracked by worker identity.
#[test]
fn a_collection_sent_to_a_replaced_worker_ends_when_the_recovered_one_stands() {
    let (mut pending, _reader, answers) =
        collecting_ui_inventory(UI_INVENTORY_COLLECTION.deadline(MAX_UI_INVENTORY_COLLECTION));
    assert_eq!(
        retire_finished_ui_inventory(
            &mut pending,
            UI_INVENTORY_COLLECTION.now(),
            true,
            Some(5684)
        ),
        Some(UiInventoryRetirement::WorkerReplaced)
    );
    assert!(pending.is_none());
    let reason = ui_inventory_refusal(&answers);
    assert!(
        reason.contains("could not collect") && reason.contains("replaced"),
        "the refusal names the replaced worker rather than a rival reader: {reason}"
    );
}

/// The collection's own bound has to fall inside the window the control
/// client waits in, or the reader meets its socket timeout before it ever
/// learns why nothing came back.
#[test]
fn the_ui_inventory_collection_bound_fits_inside_the_control_request_window() {
    assert!(MAX_UI_INVENTORY_COLLECTION < GENERATION_CONTROL_IO_TIMEOUT);
}

#[test]
fn a_finished_request_is_not_a_hangup_but_a_closed_reader_is() {
    let (reader, broker) = UnixStream::pair().unwrap();
    assert!(!connection_hung_up(&broker));
    reader.shutdown(Shutdown::Write).unwrap();
    assert!(
        !connection_hung_up(&broker),
        "end-of-file on the request says nothing about the reader waiting for the answer"
    );
    drop(reader);
    assert!(connection_hung_up(&broker));
}

/// Coupled to tests/vm/vm_acceptance/interactive.py: the VM harness retries on the two wait strings
/// and fails on others, so rewording refusals breaks gate retries or causes endless loops.
#[test]
fn the_semantic_inventory_refusals_keep_the_wording_the_harness_reads() {
    // Must match tests/vm/vm_acceptance/interactive.py, which keys retry vs. failure off these
    // prefixes.
    const BUSY: &str = "another semantic UI inventory is already being collected";
    const EXPIRED: &str =
        "the active desktop generation did not answer this semantic UI inventory within";
    const FAULTED: &str = "the active desktop generation could not collect semantic UI inventory";

    assert!(
        ui_inventory_busy_reason().starts_with(BUSY),
        "the busy refusal is repeated on and must keep saying so"
    );
    assert!(
        UiInventoryRetirement::Expired.reason().starts_with(EXPIRED),
        "the expiry is the busy refusal's own last moment and is repeated on too"
    );
    assert!(
        UiInventoryRetirement::GenerationUnavailable
            .reason()
            .starts_with(FAULTED),
        "a desktop that stopped answering is a fault, and the layer reports it at once"
    );
    assert!(
        UiInventoryRetirement::WorkerReplaced
            .reason()
            .starts_with(FAULTED),
        "a worker replaced mid-collection is the same fault, reported at once"
    );
}

#[test]
fn final_inventory_prefix_fitting_matches_trailing_pops_with_logarithmic_probes() {
    use crate::widget_inspection::*;
    let node = WidgetInventoryNode {
        control_id: None,
        value: None,
        parent: None,
        label: "quoted \" Ω".into(),
        role: "label".into(),
        interaction: WidgetInteractionState {
            interactive: false,
            enabled: false,
            supports_press: false,
            focused: None,
            checked: None,
            selected: None,
            expanded: None,
        },
        sources: vec![WidgetSource::at(
            "fixture-build",
            "fixture/source.rs",
            1,
            1,
            WidgetSourcePurpose::Definition,
        )],
        region: WidgetRegion::logical(rect(0, 0, 10, 10)),
    };
    let mut sources = (0..4)
        .map(|index| UiInventorySource {
            authentication: None,
            application_id: if index == 0 {
                "seeddesk-desktop".into()
            } else {
                format!("fixture-{index}")
            },
            window: (index != 0).then_some(index),
            status: UiInventorySourceStatus::Complete,
            build_id: Some("fixture-build".into()),
            nodes_total: Some(128),
            nodes_complete: true,
            nodes: (0..128)
                .map(|number| {
                    let mut node = node.clone();
                    if index < 2 {
                        node.control_id = Some(format!("field-{number}"));
                        node.role = "text-field".into();
                        node.value = Some(WidgetValue::Text {
                            text: "escaped \" Ω\n".repeat(100),
                            complete: true,
                            selection: None,
                        });
                    }
                    node
                })
                .collect(),
        })
        .collect::<Vec<_>>();
    sources.push(UiInventorySource {
        authentication: None,
        application_id: "unsupported".into(),
        window: Some(10),
        status: UiInventorySourceStatus::Unsupported,
        build_id: None,
        nodes_total: None,
        nodes_complete: false,
        nodes: vec![],
    });
    let inventory = UiInventory {
        schema: UI_INVENTORY_SCHEMA,
        sequence: 1,
        session_id: "12345678-1234-4234-8234-123456789abc".into(),
        broker_build_id: "fixture-build".into(),
        desktop_build_id: "fixture-build".into(),
        ui_revision: "0".repeat(64),
        sources_total: sources.len(),
        sources_complete: true,
        complete: false,
        sources,
    };
    let full = fit_ui_inventory(
        inventory.clone(),
        MAX_GENERATION_CONTROL_MESSAGE_BYTES,
        || {},
    )
    .unwrap();
    let (_, exact) = measure_ui_inventory(full.clone()).unwrap();
    assert_eq!(
        fit_ui_inventory(full.clone(), exact, || panic!(
            "the pre-truncated exact fit needs no search"
        ))
        .unwrap(),
        full
    );
    for budget in [exact, exact - 1, exact / 2, 4096] {
        let mut probes = 0;
        let fitted = fit_ui_inventory(inventory.clone(), budget, || probes += 1).unwrap();
        assert!(probes <= 10, "{probes} probes for 512 nodes");
        let mut reference = inventory.clone();
        loop {
            inventory_completeness(&mut reference);
            reference.ui_revision = ui_inventory_revision(
                &reference.desktop_build_id,
                reference.sources_total,
                reference.sources_complete,
                &reference.sources,
            )
            .unwrap();
            if measure_ui_inventory(reference.clone()).unwrap().1 <= budget {
                break;
            }
            let source = reference
                .sources
                .iter_mut()
                .rev()
                .find(|source| !source.nodes.is_empty())
                .unwrap();
            source.nodes.pop();
            source.nodes_complete = false;
            source.status = UiInventorySourceStatus::Truncated;
        }
        assert_eq!(fitted, reference);
    }
    let mut empty = inventory;
    truncate_ui_inventory_nodes(&mut empty.sources, 0);
    let empty = fit_ui_inventory(empty, MAX_GENERATION_CONTROL_MESSAGE_BYTES, || {
        panic!("already fits")
    })
    .unwrap();
    assert!(empty.sources.iter().all(|source| source.nodes.is_empty()));
    assert_eq!(
        empty.sources.last().unwrap().status,
        UiInventorySourceStatus::Unsupported
    );
    assert!(fit_ui_inventory(empty, 1, || {})
        .unwrap_err()
        .to_string()
        .contains("metadata"));
}

#[test]
fn scoped_preview_requests_decode_an_exact_fence_and_reject_duplicate_authorities() {
    let request = serde_json::json!({
        "version":GENERATION_CONTROL_VERSION,"command":"activate_scoped_applications",
        "preview_id":"a".repeat(64),"build_id":"target-build",
        "catalogs":{"app-build":"/build/catalog.json"},"applications":{"hello":"/build/hello"},"removed":[],
        "expected_user_applications":{"hello":{"state":"installed","build_id":"installed-build","build_inputs":null}},
        "expected_active_generation":{"candidate_id":"b".repeat(64),"build_id":"desktop-build","activation_token":"550e8400-e29b-41d4-a716-446655440000"},
    });
    let decoded: GenerationControlRequest = serde_json::from_value(request.clone()).unwrap();
    assert!(matches!(
        decoded.command,
        GenerationControlCommand::ActivateScopedApplications {
            expected_active_generation: Some(_),
            ..
        }
    ));
    for field in ["candidate_id", "build_id", "activation_token"] {
        let mut partial = request.clone();
        partial["expected_active_generation"]
            .as_object_mut()
            .unwrap()
            .remove(field);
        assert!(serde_json::from_value::<GenerationControlRequest>(partial).is_err());
    }
    let encoded = request.to_string();
    let repeated = encoded.replace("\"hello\":{\"build_id\":\"installed-build\",\"build_inputs\":null,\"state\":\"installed\"}","\"hello\":{\"state\":\"absent\"},\"hello\":{\"state\":\"absent\"}");
    assert_ne!(repeated, encoded);
    assert!(serde_json::from_str::<GenerationControlRequest>(&repeated).is_err());
    let repeated = encoded.replace("\"removed\":[]", "\"removed\":[\"gone\",\"gone\"]");
    assert!(serde_json::from_str::<GenerationControlRequest>(&repeated).is_err());
}

/// Truncation at RUNNING_WORKER_THREADS_MAX_BYTES must back up to a UTF-8 char boundary (including
/// 3-byte U+FFFD from lossy non-UTF-8 symlinks) so slicing cannot panic and abort the broker, while
/// preserving overflow counts and fd0/fd1.
#[test]
fn running_worker_threads_truncates_multi_byte_and_lossy_link_targets_at_char_boundaries() {
    let write_task = |proc_pid: &Path, tid: u32, syscall: &str| {
        let task = proc_pid.join("task").join(tid.to_string());
        fs::create_dir_all(&task).unwrap();
        seeddesk_atomic_file::write(task.join("stat"), format!("{tid} (display-profile) S 1\n"))
            .unwrap();
        seeddesk_atomic_file::write(task.join("wchan"), "vfs_read\n").unwrap();
        seeddesk_atomic_file::write(task.join("stack"), "[<0>] vfs_read+0x1/0x2\n").unwrap();
        seeddesk_atomic_file::write(task.join("syscall"), syscall).unwrap();
    };
    let build_proc = |target: &OsStr, extra_threads: u32| -> (tempfile::TempDir, String) {
        let dir = tempfile::tempdir().unwrap();
        let proc_pid = dir.path();
        fs::create_dir_all(proc_pid.join("fd")).unwrap();
        // First thread carries a ~2 KiB ASCII target so the second thread's
        // target can cross `RUNNING_WORKER_THREADS_MAX_BYTES` while staying
        // well below Linux's PATH_MAX symlink limit.
        let filler = format!("/{}", "a".repeat(2000));
        std::os::unix::fs::symlink(&filler, proc_pid.join("fd/6")).unwrap();
        std::os::unix::fs::symlink(target, proc_pid.join("fd/7")).unwrap();
        std::os::unix::fs::symlink("pipe:[111]", proc_pid.join("fd/0")).unwrap();
        std::os::unix::fs::symlink("pipe:[222]", proc_pid.join("fd/1")).unwrap();
        write_task(proc_pid, 100, "0 0x6 0x0 0x1000\n");
        write_task(proc_pid, 101, "0 0x7 0x0 0x1000\n");
        for index in 0..extra_threads {
            write_task(proc_pid, 200 + index, "running\n");
        }
        let output = running_worker_threads_in(proc_pid);
        (dir, output)
    };

    let (_baseline_dir, baseline) = build_proc(OsStr::new("MARKER"), 0);
    let target_start = baseline.find("MARKER").unwrap();
    assert!(target_start < RUNNING_WORKER_THREADS_MAX_BYTES);

    for ch in ['é', '€', '😀'] {
        let width = ch.len_utf8();
        for inside in 1..=width {
            let char_start = RUNNING_WORKER_THREADS_MAX_BYTES - inside;
            let pad = char_start - target_start;
            let target = format!("/{}{ch}tail", "p".repeat(pad - 1));
            let (_dir, output) = build_proc(OsStr::new(&target), 15);
            let expected_suffix = "+1 more fd0=pipe:[111] fd1=pipe:[222]";
            let prefix = output
                .strip_suffix(expected_suffix)
                .expect("overflow count and protocol pipe targets remain appended");
            if inside < width {
                assert_eq!(
                    prefix.len(),
                    char_start,
                    "cut inside {width}-byte char at offset {inside} must step back to {char_start}"
                );
                assert!(!prefix.contains(ch));
            } else {
                assert_eq!(
                    prefix.len(),
                    RUNNING_WORKER_THREADS_MAX_BYTES,
                    "a {width}-byte char ending exactly at the byte cap must be preserved"
                );
                assert!(prefix.ends_with(ch));
            }
        }
    }

    for inside in 1..'\u{FFFD}'.len_utf8() {
        let dir = tempfile::tempdir().unwrap();
        let proc_pid = dir.path();
        fs::create_dir_all(proc_pid.join("fd")).unwrap();
        std::os::unix::fs::symlink("pipe:[111]", proc_pid.join("fd/0")).unwrap();
        std::os::unix::fs::symlink("pipe:[222]", proc_pid.join("fd/1")).unwrap();
        write_task(proc_pid, 100, "17 0x7 0x0 0x1000\n");

        let single_prefix = "100:S:vfs_read:vfs_read+0x1/0x2:pread64(fd 7 -> ".len();
        let replacement_start = RUNNING_WORKER_THREADS_MAX_BYTES - inside;
        let bytes_needed = replacement_start - single_prefix;
        let replacement_count = bytes_needed / 3;
        let ascii_pad = bytes_needed % 3;
        let mut raw = Vec::with_capacity(ascii_pad + replacement_count + 4);
        raw.extend(std::iter::repeat_n(b'x', ascii_pad));
        raw.extend(std::iter::repeat_n(0xFFu8, replacement_count + 4));
        std::os::unix::fs::symlink(OsString::from_vec(raw), proc_pid.join("fd/7")).unwrap();

        let output = running_worker_threads_in(proc_pid);
        let prefix = output
            .strip_suffix(" fd0=pipe:[111] fd1=pipe:[222]")
            .expect("protocol pipe targets remain appended");
        assert_eq!(
            prefix.len(),
            replacement_start,
            "cut inside U+FFFD at offset {inside} must step back to {replacement_start}"
        );
        assert_eq!(
            prefix.matches('\u{FFFD}').count(),
            replacement_count,
            "the straddling U+FFFD must be dropped cleanly"
        );
    }
}

#[test]
fn candidate_requires_renderer_reload_detects_binary_and_build_id_changes() {
    use std::path::Path;

    let active = Path::new("/run/seeddesk/gen-1/seeddesk-renderer");
    let same = Path::new("/run/seeddesk/gen-1/seeddesk-renderer");
    let newer = Path::new("/run/seeddesk/gen-2/seeddesk-renderer");

    assert!(!candidate_requires_renderer_reload(
        active,
        Some("renderer-v1"),
        same,
        Some("renderer-v1"),
    ));
    assert!(!candidate_requires_renderer_reload(
        active,
        Some("renderer-v1"),
        same,
        None,
    ));
    assert!(candidate_requires_renderer_reload(
        active,
        Some("renderer-v1"),
        newer,
        Some("renderer-v1"),
    ));
    assert!(candidate_requires_renderer_reload(
        active,
        Some("renderer-v1"),
        same,
        Some("renderer-v2"),
    ));
    assert!(!candidate_requires_renderer_reload(
        active,
        Some("renderer-v1"),
        Path::new(""),
        Some("renderer-v2"),
    ));
}
