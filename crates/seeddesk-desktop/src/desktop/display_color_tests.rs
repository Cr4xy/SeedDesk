use super::*;
use seeddesk_core::color::{
    ColorMatrix, CompiledDisplayProfile, SdrGamutMap, SdrImageDescription, SdrPrimaries,
    SdrTransfer, WorkingToDestination, MAX_ICC_BYTES,
};
use seeddesk_core::desktop_protocol::{
    DisplayHardwareCapabilities, DisplayHardwareFact, DisplayMonitorIdentity,
    DisplayMonitorUnknownReason, OutputColorObservation, OutputColorPipelineIdentity,
    OutputColorUnavailableReason, PhysicalDisplayInfo,
};
use std::sync::atomic::AtomicBool;

struct ColorRuntimeGuard;

impl ColorRuntimeGuard {
    fn new() -> Self {
        reset_color_runtime();
        Self
    }
}

impl Drop for ColorRuntimeGuard {
    fn drop(&mut self) {
        reset_color_runtime();
    }
}

fn fp_a() -> String {
    "a".repeat(64)
}

fn desk_with_display(fingerprint: Option<&str>) -> DesktopState {
    let mut state = tests::desk_state();
    state.displays = vec![physical(fingerprint)];
    state
}

fn monitor_binding(
    display: &DesktopDisplay,
    fingerprint: &str,
    profile: &str,
) -> MonitorProfileBinding {
    MonitorProfileBinding {
        connector: display.name.clone(),
        monitor_fingerprint: fingerprint.to_owned(),
        profile: profile.to_owned(),
    }
}

fn first_label(state: &DesktopState) -> String {
    color_application_label(state, Some(&state.displays[0]))
}

fn color_obs(
    prepared: Option<OutputColorPipelineIdentity>,
    presented: Option<OutputColorPipelineIdentity>,
) -> OutputColorObservation {
    OutputColorObservation {
        prepared,
        presented,
        unavailable: None,
    }
}

fn begin_import(state: &mut DesktopState, token: u64) {
    let target = state.displays[0].physical_target().unwrap();
    update_generation_state(state, |generation| {
        let color = &mut generation.display_color;
        color.import_token = token;
        color.import_target = Some(target);
        color.import_busy = true;
    });
}

fn finish_import(state: &mut DesktopState, token: u64, profile: CompiledDisplayProfile) {
    accept_color_profile_completion(
        state,
        token,
        ProfileCompletion::Imported(Ok(Box::new(profile))),
    );
}

fn finish_display_change(state: &mut DesktopState, id: u64, outcome: DisplayChangeOutcome) {
    state.display_change = DisplayChange::Finished { id, outcome };
    settle_color_trial(state);
}

fn pending_display_change(state: &mut DesktopState, id: u64) {
    state.display_change = DisplayChange::Pending {
        id,
        remaining_millis: 15000,
    };
}

fn import_work(path: PathBuf, retained: BTreeSet<String>) -> ProfileWork {
    ProfileWork::Import { path, retained }
}

fn local(day: u8, hour: u8, minute: u8) -> WallClockTime {
    WallClockTime {
        year: 2026,
        month: 10,
        day,
        hour,
        minute,
        second: 0,
    }
}
fn physical(fingerprint: Option<&str>) -> DesktopDisplay {
    let mut display = tests::desk_state().displays.remove(0);
    display.physical = Some(PhysicalDisplayInfo {
        incarnation: 1,
        capability_revision: 2,
        monitor: fingerprint.map_or(
            DisplayMonitorIdentity::Unknown {
                reason: DisplayMonitorUnknownReason::Missing,
            },
            |fingerprint| DisplayMonitorIdentity::Edid {
                fingerprint: fingerprint.to_owned(),
                manufacturer: "SAM".to_owned(),
                product_code: 1,
                serial_number: None,
            },
        ),
        capabilities: DisplayHardwareCapabilities {
            gamma_lut_size: DisplayHardwareFact::Absent,
            degamma_lut_size: DisplayHardwareFact::Absent,
            ctm: DisplayHardwareFact::Absent,
            hdr_output_metadata: DisplayHardwareFact::Absent,
            colorspace: DisplayHardwareFact::Absent,
            max_bpc: DisplayHardwareFact::Absent,
            vrr_capable: DisplayHardwareFact::Absent,
            vrr: DisplayHardwareFact::Absent,
        },
    });
    display
}

// Original generated v2 RGB matrix/TRC fixture, with no third-party bytes.
pub(super) fn profile_bytes() -> Vec<u8> {
    generated_profile(false)
}
fn generated_profile(calibrated: bool) -> Vec<u8> {
    fn fixed(value: f64) -> [u8; 4] {
        ((value * 65536.0).round() as i32).to_be_bytes()
    }
    fn xyz(values: [f64; 3]) -> Vec<u8> {
        let mut bytes = b"XYZ \0\0\0\0".to_vec();
        for value in values {
            bytes.extend(fixed(value));
        }
        bytes
    }
    let mut curve = b"curv\0\0\0\0".to_vec();
    curve.extend(1u32.to_be_bytes());
    curve.extend(563u16.to_be_bytes());
    let mut tags = vec![
        (*b"rXYZ", xyz([0.4124564, 0.2126729, 0.0193339])),
        (*b"gXYZ", xyz([0.3575761, 0.7151522, 0.1191920])),
        (*b"bXYZ", xyz([0.1804375, 0.0721750, 0.9503041])),
        (*b"rTRC", curve.clone()),
        (*b"gTRC", curve.clone()),
        (*b"bTRC", curve),
        (*b"wtpt", xyz([0.95047, 1.0, 1.08883])),
    ];
    if calibrated {
        let mut vcgt = b"vcgt\0\0\0\0".to_vec();
        vcgt.extend(0u32.to_be_bytes());
        vcgt.extend(1u16.to_be_bytes());
        vcgt.extend(3u16.to_be_bytes());
        vcgt.extend(2u16.to_be_bytes());
        for value in [0u16, 16384, 65535] {
            vcgt.extend(value.to_be_bytes());
        }
        tags.push((*b"vcgt", vcgt));
    }
    let mut bytes = vec![0; 132 + 12 * tags.len()];
    bytes[8] = 2;
    bytes[9] = 0x20;
    bytes[12..16].copy_from_slice(b"mntr");
    bytes[16..20].copy_from_slice(b"RGB ");
    bytes[20..24].copy_from_slice(b"XYZ ");
    bytes[36..40].copy_from_slice(b"acsp");
    for (i, white) in [0.9642, 1.0, 0.8249].into_iter().enumerate() {
        bytes[68 + i * 4..72 + i * 4].copy_from_slice(&fixed(white));
    }
    bytes[128..132].copy_from_slice(&(tags.len() as u32).to_be_bytes());
    for (i, (name, payload)) in tags.into_iter().enumerate() {
        while !bytes.len().is_multiple_of(4) {
            bytes.push(0);
        }
        let offset = bytes.len() as u32;
        let index = 132 + i * 12;
        bytes[index..index + 4].copy_from_slice(&name);
        bytes[index + 4..index + 8].copy_from_slice(&offset.to_be_bytes());
        bytes[index + 8..index + 12].copy_from_slice(&(payload.len() as u32).to_be_bytes());
        bytes.extend(payload);
    }
    while !bytes.len().is_multiple_of(4) {
        bytes.push(0);
    }
    let len = bytes.len() as u32;
    bytes[..4].copy_from_slice(&len.to_be_bytes());
    bytes
}

#[test]
fn schedules_cover_boundaries_overnight_midnight_and_civil_jumps() {
    let mut prefs = DisplayColorPreferences {
        mode: NightLightMode::Scheduled,
        ..Default::default()
    };
    for (hour, minute, active) in [
        (19, 59, false),
        (20, 0, true),
        (23, 59, true),
        (0, 0, true),
        (6, 59, true),
        (7, 0, false),
    ] {
        assert_eq!(prefs.effective(Some(local(14, hour, minute)), None), active);
    }
    prefs.start_minute = 8 * 60;
    prefs.end_minute = 17 * 60;
    for (hour, active) in [
        (7, false),
        (8, true),
        (16, true),
        (17, false),
        (23, false),
        (0, false),
    ] {
        assert_eq!(prefs.effective(Some(local(14, hour, 0)), None), active);
    }
    prefs.end_minute = prefs.start_minute;
    assert!(prefs.validate().is_err());
    prefs.mode = NightLightMode::Off;
    assert!(!prefs.effective(Some(local(14, 23, 0)), None));
    prefs.mode = NightLightMode::Manual;
    assert!(prefs.effective(None, None));
}

#[test]
fn temporary_override_expires_at_boundary_and_does_not_extend_across_clock_jumps() {
    let prefs = DisplayColorPreferences {
        mode: NightLightMode::Scheduled,
        ..Default::default()
    };
    let temporary = NightLightOverride::until_boundary(&prefs, local(14, 22, 0), false);
    assert!(!prefs.effective(Some(local(15, 0, 0)), Some(&temporary)));
    assert!(!prefs.effective(Some(local(15, 6, 59)), Some(&temporary)));
    assert!(!temporary.valid_at(local(15, 7, 0)));
    assert!(!temporary.valid_at(local(16, 22, 0)));
    assert!(!temporary.valid_at(local(14, 21, 0)));
    assert!(prefs.effective(Some(local(16, 22, 0)), Some(&temporary)));
    let day_override = NightLightOverride::until_boundary(&prefs, local(14, 10, 0), true);
    assert!(prefs.effective(Some(local(14, 19, 59)), Some(&day_override)));
    assert!(!day_override.valid_at(local(14, 20, 0)));
}

#[test]
fn off_preserves_exact_pixels_and_bindings_never_follow_a_replacement_monitor() {
    let fingerprint = fp_a();
    let display = physical(Some(&fingerprint));
    let mut prefs = DisplayColorPreferences::default();
    let empty = BTreeMap::new();
    assert!(
        color_declarations(&prefs, &[], std::slice::from_ref(&display), false, &empty)
            .unwrap()
            .is_empty()
    );
    let profile = CompiledDisplayProfile::from_icc(&profile_bytes()).unwrap();
    let reference = profile.fingerprint().to_owned();
    let profiles = BTreeMap::from([(reference.clone(), profile.clone())]);
    prefs
        .profiles
        .push(monitor_binding(&display, &fingerprint, &reference));
    let declaration = color_declarations(
        &prefs,
        &[],
        std::slice::from_ref(&display),
        false,
        &profiles,
    )
    .unwrap()
    .remove(0);
    assert_eq!(declaration.encoding, *profile.image_description());
    assert_eq!(declaration.linear_adjustment, ColorMatrix::identity());
    let mut replacement = display.clone();
    replacement.physical.as_mut().unwrap().monitor = DisplayMonitorIdentity::Unknown {
        reason: DisplayMonitorUnknownReason::Missing,
    };
    assert!(color_declarations(
        &prefs,
        &[],
        std::slice::from_ref(&replacement),
        false,
        &profiles
    )
    .unwrap()
    .is_empty());
    let session = vec![SessionProfileBinding {
        target: replacement.physical_target().unwrap(),
        profile: reference,
    }];
    assert_eq!(
        color_declarations(
            &prefs,
            &session,
            std::slice::from_ref(&replacement),
            false,
            &profiles
        )
        .unwrap()
        .len(),
        1
    );
    replacement.physical.as_mut().unwrap().incarnation += 1;
    assert!(color_declarations(
        &prefs,
        &session,
        std::slice::from_ref(&replacement),
        false,
        &profiles
    )
    .unwrap()
    .is_empty());
    replacement.physical.as_mut().unwrap().monitor = DisplayMonitorIdentity::Edid {
        fingerprint: "b".repeat(64),
        manufacturer: "SAM".into(),
        product_code: 1,
        serial_number: None,
    };
    assert!(
        color_declarations(&prefs, &session, &[replacement], false, &profiles)
            .unwrap()
            .is_empty()
    );
    let tinted = color_declarations(&prefs, &[], &[display], true, &profiles).unwrap();
    assert_eq!(tinted[0].encoding, *profile.image_description());
    assert_ne!(tinted[0].linear_adjustment, ColorMatrix::identity());
}

#[test]
fn bounded_import_rejects_invalid_nonregular_oversized_and_cancelled_files() {
    let directory = tempfile::tempdir().unwrap();
    let cancel = AtomicBool::new(false);
    let source = directory.path().join("profile.icc");
    let root = directory.path().join("store");
    seeddesk_atomic_file::write(&source, b"broken ICC").unwrap();
    assert!(matches!(
        run_profile_work(&root, import_work(source.clone(), BTreeSet::new()), &cancel),
        ProfileCompletion::Imported(Err(_))
    ));
    assert!(!root.exists());
    assert!(bounded_profile_read(directory.path(), &cancel).is_err());
    seeddesk_atomic_file::write(&source, vec![0; MAX_ICC_BYTES + 1]).unwrap();
    assert!(bounded_profile_read(&source, &cancel)
        .unwrap_err()
        .contains("4 MiB"));
    let cancelled = AtomicBool::new(true);
    assert!(bounded_profile_read(&source, &cancelled)
        .unwrap_err()
        .contains("cancelled"));
    seeddesk_atomic_file::write(&source, profile_bytes()).unwrap();
    let ProfileCompletion::Imported(Ok(profile)) =
        run_profile_work(&root, import_work(source, BTreeSet::new()), &cancel)
    else {
        panic!("valid fixture must import")
    };
    let stored = root.join(format!("{}.icc", profile.fingerprint()));
    assert_eq!(std::fs::read(&stored).unwrap(), profile_bytes());
    let load = || {
        let ProfileCompletion::Loaded(results) = run_profile_work(
            &root,
            ProfileWork::Load {
                references: BTreeSet::from([profile.fingerprint().to_owned()]),
            },
            &cancel,
        ) else {
            panic!("load")
        };
        results
    };
    assert_eq!(load()[0].1.as_ref().unwrap(), profile.as_ref());
    seeddesk_atomic_file::write(&stored, b"changed").unwrap();
    assert!(load()[0].1.is_err());
}

#[test]
fn preferences_preserve_unknown_fields_and_keep_compiled_resources_out_of_reload_state() {
    let mut value = serde_json::to_value(PersistentState::default()).unwrap();
    value["display_color"] = serde_json::json!({"future_setting":42});
    value["future_desktop"] = serde_json::json!("keep");
    let persistent: PersistentState = serde_json::from_value(value).unwrap();
    assert_eq!(persistent.display_color.mode, NightLightMode::Off);
    let restored = serde_json::to_value(&persistent).unwrap();
    assert_eq!(restored["display_color"]["future_setting"], 42);
    assert_eq!(restored["future_desktop"], "keep");
    assert!(serde_json::to_vec(&persistent.display_color).unwrap().len() < 1024);
    assert_eq!(
        bounded_profile_description(&format!("{}\n", "é".repeat(200))).len(),
        256
    );
}

#[test]
fn settings_profile_picker_requires_its_authenticated_ticket_and_stages_only_one_current_target() {
    use seeddesk_core::desktop_protocol::{DesktopServiceProcess, DesktopServiceRequestSource};
    let _guard = ColorRuntimeGuard::new();
    let mut explorer = tests::catalog_app(FILE_EXPLORER_APPLICATION_ID, 1000, 640);
    explorer.open_path = true;
    let _catalog = tests::hold_catalog(vec![explorer]);
    let mut state = desk_with_display(Some(&fp_a()));
    let settings = open_settings(&state, 0).unwrap();
    update_generation_state(&mut state, |generation| {
        generation.settings = Some(settings);
        generation.display_color.settings_page = true;
    });
    let layout = settings_layout(settings_output(&state).unwrap().1).unwrap();
    state.pointer = rectangle_middle(color_profile_buttons(&layout).0);
    let accepted = state.persistent_state.encode();
    let DesktopAction::LaunchApplication {
        application_id,
        parameters,
        ..
    } = handle_settings_press(&mut state, PRIMARY_POINTER_BUTTON)
    else {
        panic!("Display Settings launches the existing File Explorer picker");
    };
    assert_eq!(application_id, FILE_EXPLORER_APPLICATION_ID);
    let ticket = String::from_utf8(parameters[DESKTOP_REQUEST_PARAMETER].clone()).unwrap();
    let chooser = generation_state(&state)
        .portal_file_chooser
        .clone()
        .unwrap();
    assert_eq!(chooser.asker, FileQuestionAsker::DisplayColor);
    assert_eq!(chooser.broker_request, 0);
    assert_eq!(chooser.request_handle, COLOR_PROFILE_QUESTION_HANDLE);
    assert_eq!(chooser.request.filters[0].rules[0].pattern, "*.icc");
    assert!(
        !display_settings_targets(&state, &layout)
            .iter()
            .find(|(_, label, _, _)| label == "Apply color settings")
            .unwrap()
            .3
    );
    validate_private_state(&state).unwrap();
    update_generation_state(&mut state, |generation| {
        generation.portal_file_chooser.as_mut().unwrap().asker = FileQuestionAsker::Portal;
    });
    assert!(validate_private_state(&state).is_err());
    update_generation_state(&mut state, |generation| {
        generation.portal_file_chooser = Some(chooser);
    });
    let helper = DesktopApplicationInstance::Launch { serial: 90 };
    let call = |state: &mut DesktopState, instance, ticket: &str, operation| {
        handle_desktop_service_request(
            state,
            900,
            DesktopServiceRequestSource::Application,
            FILE_EXPLORER_APPLICATION_ID.to_owned(),
            instance,
            DesktopServiceOrigin {
                installed_program: Default::default(),
                confined_application: None,
                peer: DesktopServiceProcess {
                    pid: 909,
                    start_ticks: 1,
                    program: "File Explorer".to_owned(),
                },
                delegated: None,
                bus_application_id: None,
                service_context: Default::default(),
            },
            serde_json::to_vec(&serde_json::json!({
                "service": "file_chooser", "version": 1, "ticket": ticket, "operation": operation,
            }))
            .unwrap(),
            false,
        )
    };
    call(
        &mut state,
        helper,
        "wrong-ticket",
        serde_json::json!({"operation": "claim"}),
    );
    assert!(generation_state(&state)
        .portal_file_chooser
        .as_ref()
        .unwrap()
        .window
        .is_none());
    call(
        &mut state,
        helper,
        &ticket,
        serde_json::json!({"operation": "claim"}),
    );
    assert_eq!(
        generation_state(&state)
            .portal_file_chooser
            .as_ref()
            .unwrap()
            .window,
        Some(helper)
    );
    let selection = serde_json::json!({
        "operation": "choose", "paths": [b"/tmp/selected.icc".to_vec()],
        "choices": [], "filter": 0, "replacing": [],
    });
    call(
        &mut state,
        DesktopApplicationInstance::Launch { serial: 91 },
        &ticket,
        selection.clone(),
    );
    assert!(!generation_state(&state).display_color.import_busy);
    call(&mut state, helper, &ticket, selection);
    assert!(generation_state(&state).portal_file_chooser.is_none());
    assert!(generation_state(&state).display_color.import_busy);
    assert_eq!(
        generation_state(&state).display_color.import_target,
        state.displays[0].physical_target()
    );
    assert_eq!(state.persistent_state, accepted);
    cancel_color_import(&mut state);
}

#[test]
fn missing_profile_keeps_exact_accepted_pixels_through_reload_failure() {
    let _guard = ColorRuntimeGuard::new();
    let fingerprint = fp_a();
    let display = physical(Some(&fingerprint));
    let profile = CompiledDisplayProfile::from_icc(&profile_bytes()).unwrap();
    let reference = profile.fingerprint().to_owned();
    let prefs = DisplayColorPreferences {
        profiles: vec![monitor_binding(&display, &fingerprint, &reference)],
        ..Default::default()
    };
    assert!(color_declarations(
        &prefs,
        &[],
        std::slice::from_ref(&display),
        false,
        &BTreeMap::new()
    )
    .is_err());
    let accepted = color_declarations(
        &prefs,
        &[],
        std::slice::from_ref(&display),
        false,
        &BTreeMap::from([(reference.clone(), profile)]),
    )
    .unwrap();
    let mut state = tests::desk_state();
    state.displays = vec![display];
    state.appearance.output_colors = accepted.clone();
    update_persistent_state(&mut state, |persistent| persistent.display_color = prefs);
    let saved = state.persistent_state.encode();
    settle_color_policy(&mut state);
    assert_eq!(color_output_declarations(&state), accepted);
    accept_color_profile_completion(
        &mut state,
        0,
        ProfileCompletion::Loaded(vec![(
            reference,
            Err("Saved profile is unreadable.".to_owned()),
        )]),
    );
    settle_color_policy(&mut state);
    assert_eq!(color_output_declarations(&state), accepted);
    assert!(generation_state(&state)
        .display_color
        .notice
        .as_deref()
        .unwrap()
        .contains("not ready"));
    assert_eq!(state.persistent_state, saved);
    state.displays[0].physical.as_mut().unwrap().incarnation += 1;
    settle_color_policy(&mut state);
    assert!(color_output_declarations(&state).is_empty());
}

#[test]
fn worker_completion_cancellation_and_disconnect_have_distinct_outcomes() {
    let directory = tempfile::tempdir().unwrap();
    let source = directory.path().join("source.icc");
    seeddesk_atomic_file::write(&source, profile_bytes()).unwrap();
    let mut job = ProfileJob::start(
        1,
        directory.path().join("store"),
        import_work(source.clone(), BTreeSet::new()),
    )
    .unwrap();
    job.join_for_test();
    assert!(matches!(
        job.take(),
        Some(ProfileCompletion::Imported(Ok(_)))
    ));
    let mut cancelled = ProfileJob::start(
        2,
        directory.path().join("store"),
        import_work(source, BTreeSet::new()),
    )
    .unwrap();
    cancelled.cancel();
    cancelled.join_for_test();
    assert!(cancelled.take().is_none());
    let mut stopped = ProfileJob::disconnected_for_test(3);
    assert!(matches!(stopped.take(), Some(ProfileCompletion::Failed(_))));
    let _guard = ColorRuntimeGuard::new();
    let mut state = tests::desk_state();
    update_generation_state(&mut state, |generation| {
        generation.display_color.import_busy = true;
        generation.display_color.import_token = 3;
    });
    accept_color_profile_completion(
        &mut state,
        3,
        ProfileCompletion::Failed("Reader stopped.".to_owned()),
    );
    assert!(!generation_state(&state).display_color.import_busy);
    assert_eq!(
        generation_state(&state).display_color.notice.as_deref(),
        Some("Reader stopped.")
    );
    let (waiting, release) = ProfileJob::waiting_for_test(4);
    hold_color_job_for_test(waiting);
    cancel_color_import(&mut state);
    settle_color_policy(&mut state);
    assert_eq!(color_job_token_for_test(), Some(4));
    release.send(()).unwrap();
    finish_color_job_for_test();
    assert!(color_job_token_for_test().is_none());
}

#[test]
fn failed_and_cancelled_imports_preserve_every_accepted_and_trial_asset() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path().join("store");
    std::fs::create_dir(&root).unwrap();
    let accepted = fp_a();
    let trial = "b".repeat(64);
    for reference in [&accepted, &trial] {
        seeddesk_atomic_file::write(root.join(format!("{reference}.icc")), profile_bytes())
            .unwrap();
    }
    let source = directory.path().join("new.icc");
    seeddesk_atomic_file::write(&source, b"unsupported").unwrap();
    let retained = BTreeSet::from([accepted.clone(), trial.clone()]);
    assert!(matches!(
        run_profile_work(
            &root,
            import_work(source.clone(), retained.clone()),
            &AtomicBool::new(false)
        ),
        ProfileCompletion::Imported(Err(_))
    ));
    seeddesk_atomic_file::write(&source, profile_bytes()).unwrap();
    assert!(matches!(
        run_profile_work(&root, import_work(source, retained), &AtomicBool::new(true)),
        ProfileCompletion::Imported(Err(_))
    ));
    for reference in [&accepted, &trial] {
        assert_eq!(
            std::fs::read(root.join(format!("{reference}.icc"))).unwrap(),
            profile_bytes()
        );
    }
    let mut state = tests::desk_state();
    update_persistent_state(&mut state, |persistent| {
        persistent
            .display_color
            .profiles
            .push(MonitorProfileBinding {
                connector: "disconnected".to_owned(),
                monitor_fingerprint: "c".repeat(64),
                profile: accepted.clone(),
            })
    });
    update_generation_state(&mut state, |generation| {
        generation.display_color.trial = Some(ColorTrial {
            previous_id: 0,
            id: Some(9),
            session: Vec::new(),
            temporary: None,
            retained: BTreeSet::from([trial.clone()]),
        })
    });
    assert_eq!(color_references(&state), BTreeSet::from([accepted, trial]));
    finish_display_change(&mut state, 9, DisplayChangeOutcome::Reverted);
    assert!(generation_state(&state).display_color.trial.is_none());
    assert_eq!(std::fs::read_dir(root).unwrap().count(), 2);
}

#[test]
fn color_controls_fit_minimum_panel_and_trial_disables_actual_handlers() {
    let _guard = ColorRuntimeGuard::new();
    let mut state = desk_with_display(Some(&fp_a()));
    let settings = open_settings(&state, 0).unwrap();
    update_generation_state(&mut state, |generation| {
        generation.settings = Some(settings.clone());
        generation.display_color.settings_page = true;
    });
    let layout = settings_layout(ShellOutput::sized(Rect {
        x: 0,
        y: 0,
        width: 640,
        height: 480,
    }))
    .unwrap();
    for (target, _, _, _) in display_settings_targets(&state, &layout) {
        assert!(target.x >= layout.panel.x && target.right() <= layout.panel.right());
        assert!(target.y >= layout.panel.y && target.bottom() <= layout.panel.bottom());
    }
    state.pointer = rectangle_middle(stepper_boxes(layout.arrangement).2);
    let saved = state.persistent_state.encode();
    let actual = settings_layout(settings_output(&state).unwrap().1).unwrap();
    state.pointer = rectangle_middle(stepper_boxes(actual.arrangement).2);
    handle_settings_press(&mut state, PRIMARY_POINTER_BUTTON);
    let mut elements = Vec::new();
    push_settings(
        &mut elements,
        OutputGrid::of(&state, 0),
        settings_output(&state).unwrap().1,
        &state,
        &settings,
        true,
    );
    assert!(!elements.is_empty());
    assert_eq!(
        color_preferences_for_ui(&state).mode,
        NightLightMode::Manual
    );
    assert_eq!(state.persistent_state, saved);
    pending_display_change(&mut state, 7);
    let draft = generation_state(&state).display_color.draft.clone();
    state.pointer = rectangle_middle(stepper_boxes(layout.arrangement).2);
    handle_color_settings_press(&mut state, &layout, &settings);
    assert_eq!(generation_state(&state).display_color.draft, draft);
    assert!(display_settings_targets(&state, &layout)
        .iter()
        .filter(|(_, label, _, _)| label == "Apply color settings" || label == "Import ICC profile")
        .all(|(_, _, _, enabled)| !enabled));
    state.display_change = DisplayChange::Idle;
    state.pointer = rectangle_middle(stepper_boxes(layout.bar_edge).2);
    handle_color_settings_press(&mut state, &layout, &settings);
    assert_eq!(color_preferences_for_ui(&state).start_minute, 21 * 60);
    begin_import(&mut state, 17);
    assert!(display_settings_targets(&state, &layout)
        .iter()
        .filter(|(_, label, _, _)| label == "Apply color settings")
        .all(|(_, _, _, enabled)| !enabled));
    state.pointer = rectangle_middle(layout.apply);
    assert!(matches!(
        handle_color_settings_press(&mut state, &layout, &settings),
        DesktopAction::None
    ));
    state.pointer = rectangle_middle(color_profile_buttons(&layout).1);
    handle_color_settings_press(&mut state, &layout, &settings);
    assert!(!generation_state(&state).display_color.import_busy);
    finish_import(
        &mut state,
        17,
        CompiledDisplayProfile::from_icc(&profile_bytes()).unwrap(),
    );
    assert!(color_preferences_for_ui(&state).profiles.is_empty());
}

#[test]
fn schedule_ticks_publish_only_changed_declarations_and_never_write_preferences() {
    let _guard = ColorRuntimeGuard::new();
    let mut state = desk_with_display(Some(&fp_a()));
    update_persistent_state(&mut state, |persistent| {
        persistent.display_color.mode = NightLightMode::Scheduled
    });
    let saved = state.persistent_state.encode();
    for time in [
        local(14, 19, 59),
        local(14, 20, 0),
        local(15, 0, 0),
        local(15, 6, 59),
        local(15, 7, 0),
        local(14, 23, 0),
    ] {
        update_generation_state(&mut state, |generation| generation.clock = Some(time));
        settle_color_policy(&mut state);
        let declarations = color_output_declarations(&state);
        assert_eq!(
            !declarations.is_empty(),
            persistent_state(&state).display_color.scheduled_at(time)
        );
        settle_color_policy(&mut state);
        assert_eq!(color_output_declarations(&state), declarations);
        assert_eq!(state.persistent_state, saved);
    }
}

#[test]
fn profile_store_respects_absolute_xdg_data_home_and_session_fallback() {
    assert_eq!(
        profile_store_path(Path::new("/session"), Some(OsStr::new("/data"))),
        PathBuf::from("/data/seeddesk/display-profiles")
    );
    assert_eq!(
        profile_store_path(Path::new("/session"), Some(OsStr::new("relative"))),
        PathBuf::from("/session/.local/share/seeddesk/display-profiles")
    );
    assert_eq!(
        profile_store_path(Path::new("/session"), None),
        PathBuf::from("/session/.local/share/seeddesk/display-profiles")
    );
}

#[test]
fn profile_tint_precedes_encoding_and_calibration_is_external_once() {
    let uncalibrated = CompiledDisplayProfile::from_icc(&generated_profile(false)).unwrap();
    let calibrated = CompiledDisplayProfile::from_icc(&generated_profile(true)).unwrap();
    assert_ne!(uncalibrated.fingerprint(), calibrated.fingerprint());
    assert_eq!(
        uncalibrated.image_description(),
        calibrated.image_description()
    );
    let nominal_icc = uncalibrated.image_description().generated_icc().unwrap();
    let fingerprint = fp_a();
    let display = physical(Some(&fingerprint));
    for profile in [uncalibrated, calibrated] {
        let mut prefs = DisplayColorPreferences {
            profiles: vec![monitor_binding(
                &display,
                &fingerprint,
                profile.fingerprint(),
            )],
            ..Default::default()
        };
        let profiles = BTreeMap::from([(profile.fingerprint().to_owned(), profile.clone())]);
        for (active, kelvin) in [(false, 4000), (true, 2000), (true, 4000), (true, 6500)] {
            prefs.kelvin = kelvin;
            let declaration = color_declarations(
                &prefs,
                &[],
                std::slice::from_ref(&display),
                active,
                &profiles,
            )
            .unwrap()
            .remove(0);
            assert_eq!(declaration.encoding, *profile.image_description());
            assert_eq!(
                declaration.encoding.generated_icc().unwrap().as_bytes(),
                nominal_icc.as_bytes()
            );
            let adjustment = if active {
                night_light_adjustment(kelvin).unwrap()
            } else {
                ColorMatrix::identity()
            };
            assert_eq!(declaration.linear_adjustment, adjustment);
            assert_eq!(declaration.calibration.as_ref(), profile.calibration());
            let encoded =
                WorkingToDestination::new(profile.image_description(), SdrGamutMap::Perceptual)
                    .unwrap()
                    .with_linear_adjustment(adjustment)
                    .unwrap()
                    .encode_linear_rgb([0.3, 0.5, 0.7])
                    .unwrap();
            let expected = std::array::from_fn(|i| {
                profile
                    .calibration()
                    .map_or(encoded[i], |curves| curves[i].sample(encoded[i]).unwrap())
            });
            assert_eq!(
                declaration.apply_linear_rgb([0.3, 0.5, 0.7]).unwrap(),
                expected
            );
        }
    }
}

#[test]
fn nominal_srgb_is_explicit_and_6500_kelvin_is_not_off() {
    let display = physical(None);
    let prefs = DisplayColorPreferences {
        kelvin: 6500,
        ..Default::default()
    };
    let declaration = color_declarations(
        &prefs,
        &[],
        std::slice::from_ref(&display),
        true,
        &BTreeMap::new(),
    )
    .unwrap()
    .remove(0);
    assert_eq!(
        declaration.encoding,
        SdrImageDescription::named(SdrPrimaries::Srgb, SdrTransfer::CompoundPower24)
    );
    assert_eq!(
        declaration.linear_adjustment,
        night_light_adjustment(6500).unwrap()
    );
    assert_ne!(declaration.linear_adjustment, ColorMatrix::identity());
    assert!(!declaration.is_identity());
    assert!(
        color_declarations(&prefs, &[], &[display], false, &BTreeMap::new())
            .unwrap()
            .is_empty()
    );
}

#[test]
fn color_apply_freezes_profile_temperature_and_temporary_choices_until_keep() {
    let _guard = ColorRuntimeGuard::new();
    let mut state = desk_with_display(None);
    let settings = open_settings(&state, 0).unwrap();
    let saved = state.persistent_state.encode();
    update_generation_state(&mut state, |generation| {
        generation.settings = Some(settings);
        generation.display_color.settings_page = true;
        generation.clock = Some(local(14, 22, 0));
        generation.display_color.draft = Some(DisplayColorPreferences {
            mode: NightLightMode::Manual,
            kelvin: 3500,
            ..Default::default()
        });
        generation.display_color.draft_override = Some(TemporaryColorChoice::Off);
    });
    let accepted = state.appearance.output_colors.clone();
    let DesktopAction::ConfigureDisplays {
        output_colors: Some(candidate),
        persistent_state: proposed,
        ..
    } = apply_color_settings(&mut state)
    else {
        panic!("color Apply")
    };
    assert!(candidate.is_empty()); // Temporary Off is exact, even with Manual.
    assert_eq!(state.appearance.output_colors, accepted);
    assert_eq!(state.persistent_state, saved);
    pending_display_change(&mut state, 11);
    settle_color_trial(&mut state);
    update_generation_state(&mut state, |generation| {
        generation.display_color.draft.as_mut().unwrap().kelvin = 5500
    });
    assert_eq!(proposed["display_color"]["kelvin"], 3500);
    assert!(matches!(
        apply_color_settings(&mut state),
        DesktopAction::None
    ));
    state.persistent_state = proposed.into();
    finish_display_change(&mut state, 11, DisplayChangeOutcome::Kept);
    assert_eq!(persistent_state(&state).display_color.kelvin, 3500);
    assert!(
        !generation_state(&state)
            .display_color
            .temporary
            .as_ref()
            .unwrap()
            .enabled
    );
    assert!(generation_state(&state).display_color.draft.is_none());
}

#[test]
fn color_save_failure_keeps_accepted_preferences_and_marks_rollback_for_the_prompt() {
    let _guard = ColorRuntimeGuard::new();
    let mut state = desk_with_display(Some(&fp_a()));
    let saved = state.persistent_state.encode();
    update_generation_state(&mut state, |generation| {
        generation.display_color.draft = Some(DisplayColorPreferences {
            mode: NightLightMode::Manual,
            ..Default::default()
        })
    });
    assert!(matches!(
        apply_color_settings(&mut state),
        DesktopAction::ConfigureDisplays { .. }
    ));
    pending_display_change(&mut state, 12);
    settle_color_trial(&mut state);
    finish_display_change(&mut state, 12, DisplayChangeOutcome::SaveFailed);
    assert_eq!(state.persistent_state, saved);
    assert_eq!(generation_state(&state).display_color.save_failed_id, 12);
    assert!(generation_state(&state).display_color.trial.is_none());
    assert!(generation_state(&state).display_color.draft.is_some());
}

#[test]
fn color_status_requires_presentation_and_keeps_hardware_failure_explicit() {
    let mut state = desk_with_display(None);
    state.displays[0].output_color = Some(color_obs(
        Some(OutputColorPipelineIdentity::Unadjusted),
        None,
    ));
    assert!(first_label(&state).contains("not confirmed"));
    state.displays[0].output_color.as_mut().unwrap().presented =
        Some(OutputColorPipelineIdentity::Unadjusted);
    assert!(first_label(&state).contains("were presented"));
    state.displays[0].output_color.as_mut().unwrap().unavailable =
        Some(OutputColorUnavailableReason::HardwareStateUnknown);
    assert!(first_label(&state).contains("unknown"));
}

#[test]
fn unidentified_monitor_import_is_session_only_and_late_replacement_results_are_discarded() {
    let _guard = ColorRuntimeGuard::new();
    let mut state = desk_with_display(None);
    let profile = CompiledDisplayProfile::from_icc(&profile_bytes()).unwrap();
    let target = state.displays[0].physical_target().unwrap();
    let saved = state.persistent_state.encode();
    begin_import(&mut state, 31);
    finish_import(&mut state, 31, profile.clone());
    assert_eq!(state.persistent_state, saved);
    assert!(color_preferences_for_ui(&state).profiles.is_empty());
    assert_eq!(
        generation_state(&state)
            .display_color
            .draft_session_profiles
            .as_ref()
            .unwrap()[0]
            .target,
        target
    );
    let DesktopAction::ConfigureDisplays {
        output_colors: Some(candidate),
        persistent_state: proposed,
        ..
    } = apply_color_settings(&mut state)
    else {
        panic!("session profile Apply")
    };
    assert_eq!(candidate[0].encoding, *profile.image_description());
    assert_eq!(candidate[0].linear_adjustment, ColorMatrix::identity());
    assert!(proposed["display_color"]["profiles"]
        .as_array()
        .unwrap()
        .is_empty());
    state.persistent_state = proposed.into();
    finish_display_change(&mut state, 13, DisplayChangeOutcome::Kept);
    assert_eq!(
        generation_state(&state)
            .display_color
            .session_profiles
            .len(),
        1
    );
    state.displays[0]
        .physical
        .as_mut()
        .unwrap()
        .capability_revision += 1;
    settle_color_policy(&mut state);
    assert!(generation_state(&state)
        .display_color
        .session_profiles
        .is_empty());
    update_generation_state(&mut state, |generation| {
        let color = &mut generation.display_color;
        color.import_token = 32;
        color.import_target = Some(target);
        color.import_busy = true;
    });
    finish_import(&mut state, 32, profile.clone());
    assert!(generation_state(&state)
        .display_color
        .draft_session_profiles
        .is_none());
    assert!(!generation_state(&state).display_color.import_busy);
    let binding = SessionProfileBinding {
        target: state.displays[0].physical_target().unwrap(),
        profile: profile.fingerprint().to_owned(),
    };
    update_generation_state(&mut state, |generation| {
        generation.display_color.draft_session_profiles = Some(vec![binding]);
    });
    state.displays[0].physical.as_mut().unwrap().incarnation += 1;
    settle_color_policy(&mut state);
    assert!(generation_state(&state)
        .display_color
        .draft_session_profiles
        .as_ref()
        .unwrap()
        .is_empty());
    assert!(color_references(&state).is_empty());
}

#[test]
fn real_clock_events_publish_schedule_changes_without_repeating_or_saving_preferences() {
    fn saves(action: &DesktopAction) -> bool {
        match action {
            DesktopAction::SavePersistentState { .. } => true,
            DesktopAction::Batch { actions } => actions.iter().any(saves),
            _ => false,
        }
    }
    let _guard = ColorRuntimeGuard::new();
    let mut state = desk_with_display(Some(&fp_a()));
    update_persistent_state(&mut state, |persistent| {
        persistent.display_color.mode = NightLightMode::Scheduled
    });
    let saved = state.persistent_state.encode();
    for time in [
        local(14, 19, 59),
        local(14, 20, 0),
        local(14, 20, 1),
        local(15, 0, 0),
        local(15, 7, 0),
    ] {
        let before = state.clone();
        let DesktopResponse::Updated {
            state: next,
            action,
            ..
        } = handle_request(
            BrokerRequest::Event {
                state,
                event: DesktopEvent::Clock { time },
            },
            &DesktopPolicy::default(),
        )
        else {
            panic!("clock request")
        };
        assert_eq!(next.persistent_state, saved);
        assert!(!saves(&action));
        assert_eq!(
            !next.appearance.output_colors.is_empty(),
            persistent_state(&next).display_color.scheduled_at(time)
        );
        let delta = DesktopChanges::request(&before, &next);
        assert_eq!(
            delta.output_colors.is_some(),
            before.appearance.output_colors != next.appearance.output_colors
        );
        state = next;
    }
}

#[test]
fn status_identity_hashes_once_per_immutable_declaration_and_reuses_all_other_reads() {
    let _guard = ColorRuntimeGuard::new();
    let mut state = desk_with_display(Some(&fp_a()));
    let prefs = DisplayColorPreferences {
        mode: NightLightMode::Manual,
        ..Default::default()
    };
    let declarations =
        color_declarations(&prefs, &[], &state.displays, true, &BTreeMap::new()).unwrap();
    let identity = declarations[0].pipeline_identity();
    state.appearance.output_colors = declarations;
    state.displays[0].output_color = Some(color_obs(Some(identity.clone()), Some(identity)));
    for minute in 0..60 {
        state.pointer.x = f64::from(minute);
        update_generation_state(&mut state, |generation| {
            generation.clock = Some(local(14, 22, minute))
        });
        assert!(first_label(&state).contains("were presented"));
    }
    assert_eq!(color_identity_hashes_for_test(), 1);
    let color = &mut state.appearance.output_colors[0];
    color.encoding = SdrImageDescription::from_matrix_trc(color.encoding.matrix_trc());
    color.calibration = Some(std::array::from_fn(|_| {
        seeddesk_core::color::TransferCurve::identity()
    }));
    color.profile = Some(
        seeddesk_core::desktop_protocol::DisplayColorProfileIdentity {
            fingerprint: "c".repeat(64),
            description: "metadata only".into(),
        },
    );
    assert!(first_label(&state).contains("were presented"));
    assert_eq!(color_identity_hashes_for_test(), 1);
    let changed = DisplayColorPreferences {
        kelvin: 3500,
        ..prefs
    };
    state.appearance.output_colors =
        color_declarations(&changed, &[], &state.displays, true, &BTreeMap::new()).unwrap();
    assert!(first_label(&state).contains("not confirmed"));
    assert_eq!(color_identity_hashes_for_test(), 2);
    let _ = first_label(&state);
    assert_eq!(color_identity_hashes_for_test(), 2);
}

#[test]
fn missing_profile_status_claims_retained_settings_only_with_exact_completed_evidence() {
    let _guard = ColorRuntimeGuard::new();
    let mut state = desk_with_display(Some(&fp_a()));
    let profile = CompiledDisplayProfile::from_icc(&profile_bytes()).unwrap();
    let prefs = DisplayColorPreferences {
        profiles: vec![monitor_binding(
            &state.displays[0],
            &fp_a(),
            profile.fingerprint(),
        )],
        ..Default::default()
    };
    update_persistent_state(&mut state, |persistent| {
        persistent.display_color = prefs.clone()
    });
    // Even a completed unadjusted startup frame proves no retained profile.
    state.displays[0].output_color = Some(color_obs(
        Some(OutputColorPipelineIdentity::Unadjusted),
        Some(OutputColorPipelineIdentity::Unadjusted),
    ));
    assert!(first_label(&state).contains("not confirmed"));
    state.appearance.output_colors = color_declarations(
        &prefs,
        &[],
        &state.displays,
        false,
        &BTreeMap::from([(profile.fingerprint().to_owned(), profile)]),
    )
    .unwrap();
    let identity = state.appearance.output_colors[0].pipeline_identity();
    state.displays[0].output_color = Some(color_obs(Some(identity.clone()), None));
    assert!(first_label(&state).contains("not confirmed"));
    state.displays[0].output_color.as_mut().unwrap().presented = Some(identity);
    assert!(first_label(&state).contains("previous confirmed settings remain"));
    state.displays[0].physical.as_mut().unwrap().incarnation += 1;
    assert!(first_label(&state).contains("not confirmed"));
}

#[test]
fn importing_a_ninth_binding_keeps_the_valid_draft_and_cache_within_bounds() {
    let _guard = ColorRuntimeGuard::new();
    let mut state = desk_with_display(Some(&fp_a()));
    let profile = CompiledDisplayProfile::from_icc(&profile_bytes()).unwrap();
    let draft = DisplayColorPreferences {
        profiles: (0..MAX_DISPLAY_PROFILES)
            .map(|index| MonitorProfileBinding {
                connector: format!("saved-{index}"),
                monitor_fingerprint: format!("{index:064x}"),
                profile: profile.fingerprint().to_owned(),
            })
            .collect(),
        ..Default::default()
    };
    update_generation_state(&mut state, |generation| {
        generation.display_color.draft = Some(draft.clone());
    });
    begin_import(&mut state, 44);
    finish_import(&mut state, 44, profile);
    assert_eq!(color_preferences_for_ui(&state), draft);
    assert!(!generation_state(&state).display_color.import_busy);
    validate_display_color_state(&state).unwrap();
}

#[test]
fn restore_clears_interrupted_import_without_losing_drafts_or_replacing_a_live_reader() {
    let _guard = ColorRuntimeGuard::new();
    let mut state = desk_with_display(Some(&fp_a()));
    let saved = state.persistent_state.encode();
    let draft = DisplayColorPreferences {
        mode: NightLightMode::Manual,
        kelvin: 3500,
        ..Default::default()
    };
    update_generation_state(&mut state, |generation| {
        generation.display_color.draft = Some(draft.clone());
    });
    begin_import(&mut state, 51);
    let (job, release) = ProfileJob::waiting_for_test(51);
    hold_color_job_for_test(job);
    restore_color_policy(&mut state);
    assert!(!generation_state(&state).display_color.import_busy);
    assert!(generation_state(&state)
        .display_color
        .import_target
        .is_none());
    assert_eq!(generation_state(&state).display_color.draft, Some(draft));
    assert_eq!(state.persistent_state, saved);
    assert_eq!(color_job_token_for_test(), Some(51));
    release.send(()).unwrap();
    finish_color_job_for_test();
}

#[test]
fn save_failure_live_confirmation_requires_every_current_output_and_no_unavailable_reason() {
    let mut state = desk_with_display(None);
    assert!(!color_live_configuration_confirmed(&state));
    state.displays[0].output_color = Some(color_obs(
        Some(OutputColorPipelineIdentity::Unadjusted),
        None,
    ));
    assert!(!color_live_configuration_confirmed(&state));
    state.displays[0].output_color.as_mut().unwrap().presented =
        Some(OutputColorPipelineIdentity::Unadjusted);
    assert!(color_live_configuration_confirmed(&state));
    state.displays[0].output_color.as_mut().unwrap().unavailable =
        Some(OutputColorUnavailableReason::HardwareStateUnknown);
    assert!(!color_live_configuration_confirmed(&state));
    state.displays.clear();
    assert!(!color_live_configuration_confirmed(&state));
}

#[test]
fn night_light_keeps_reference_white_warm_through_perceptual_mapping() {
    let display = physical(None);
    for kelvin in [2000, 4000, 6500] {
        let prefs = DisplayColorPreferences {
            kelvin,
            ..Default::default()
        };
        let declaration = color_declarations(
            &prefs,
            &[],
            std::slice::from_ref(&display),
            true,
            &BTreeMap::new(),
        )
        .unwrap()
        .remove(0);
        let white = declaration.apply_linear_rgb([1.0; 3]).unwrap();
        assert!(
            white[0] > white[2],
            "{kelvin} K lost its warm white: {white:?}"
        );
        assert!(white.iter().all(|v| (0.0..=1.0).contains(v)));
        if kelvin == 4000 {
            // Independent Bradford/Planckian white, common peak normalization,
            // then analytic sRGB encode gives [255,211,165]. This must not
            // collapse to neutral [255,255,255] at the gamut boundary.
            for (actual, expected) in white.into_iter().zip([255.0, 211.0, 165.0]) {
                assert!((actual * 255.0 - expected).abs() <= 1.0);
            }
        }
    }
}

#[test]
fn color_page_uses_connector_identity_and_refuses_off_connector_hardware_edits() {
    let _guard = ColorRuntimeGuard::new();
    let mut state = desk_with_display(Some(&fp_a()));
    let mut disabled = state.displays[0].clone();
    disabled.name.push_str("-off");
    disabled.primary = false;
    disabled.physical.as_mut().unwrap().incarnation += 1;
    state.disabled_displays.push(disabled);
    let mut settings = open_settings(&state, 0).unwrap();
    settings.connectors.swap(0, 1);
    settings.displays.swap(0, 1);
    settings.selected = 0;
    update_generation_state(&mut state, |generation| {
        generation.settings = Some(settings.clone());
        generation.display_color.settings_page = true;
    });
    let layout = settings_layout(settings_output(&state).unwrap().1).unwrap();
    let saved = state.persistent_state.encode();
    let before = color_preferences_for_ui(&state);
    for enabled_draft in [false, true] {
        update_settings(&mut state, |settings| {
            settings.displays[0].enabled = enabled_draft
        });
        let settings = settings_state(&state).unwrap();
        assert!(display_settings_targets(&state, &layout)
            .iter()
            .filter(|(_, label, _, _)| [
                "Night Light",
                "Import ICC profile",
                "Apply color settings"
            ]
            .contains(&label.as_str()))
            .all(|(_, _, _, enabled)| !enabled));
        for control in [
            stepper_boxes(layout.arrangement).2,
            color_profile_buttons(&layout).0,
            layout.apply,
        ] {
            state.pointer = rectangle_middle(control);
            assert_eq!(
                handle_color_settings_press(&mut state, &layout, &settings),
                DesktopAction::None
            );
            assert_eq!(color_preferences_for_ui(&state), before);
            assert!(generation_state(&state).portal_file_chooser.is_none());
        }
    }
    // The active display is now complete-draft slot 1, not active-output slot 1.
    update_settings(&mut state, |settings| settings.selected = 1);
    let settings = settings_state(&state).unwrap();
    state.pointer = rectangle_middle(stepper_boxes(layout.arrangement).2);
    assert_eq!(
        handle_color_settings_press(&mut state, &layout, &settings),
        DesktopAction::None
    );
    assert_eq!(
        color_preferences_for_ui(&state).mode,
        NightLightMode::Manual
    );
    assert_eq!(state.persistent_state, saved);
}
