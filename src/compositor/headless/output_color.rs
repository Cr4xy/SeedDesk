//! Actual Mesa pixels and accepted physical color state, on one manual clock.
use super::generations::process_exists;
use super::probe::Probe;
use super::software_rendering::SoftwareFrame;
use super::*;
use crate::desktop_protocol::{OutputColorDeclaration, OutputColorPipelineIdentity};
use seeddesk_core::color::{
    ColorMatrix, SdrColorTransform, SdrImageDescription, SdrPrimaries, SdrTransfer, TransferCurve,
};

const OUTPUT: &str = "Virtual-1";

fn start() -> HeadlessSession {
    let mut session = HeadlessSession::start_software(OUTPUT, 800, 600);
    known_monitor(&mut session, 0);
    // Replacing native monitor facts retires the prior target, including Off.
    // Mirror the topology path's cold preparation before selecting its new era.
    session.runtime.prepare_output_colors(&[], None).unwrap();
    session
        .runtime
        .adopt_output_colors(&[], session.runtime.wayland.state_revision);
    session
}

fn known_monitor(session: &mut HeadlessSession, index: u32) {
    let capabilities = session.displays()[index as usize]
        .physical
        .as_ref()
        .unwrap()
        .capabilities
        .clone();
    session.set_physical_display_facts(
        index,
        crate::desktop_protocol::DisplayMonitorIdentity::Edid {
            fingerprint: format!("{index:064x}"),
            manufacturer: "TST".into(),
            product_code: 1,
            serial_number: Some(index + 1),
        },
        capabilities,
    );
    session.runtime.update_desktop_environment();
}

const POLICY_WINDOW: &str = "Policy color pixels";
const POLICY_PIXEL: [u8; 4] = [171, 63, 211, 255]; // theme-ratchet: content — independent client pixel fixture

fn manual_adjustment() -> ColorMatrix {
    let matrix = seeddesk_core::color::temperature_white_point(4000.0).unwrap();
    let peak = matrix
        .iter()
        .map(|row| row.iter().sum::<f64>())
        .fold(1.0, f64::max);
    ColorMatrix::from_linear(matrix.map(|row| row.map(|value| value / peak))).unwrap()
}

fn manual_transform() -> SdrColorTransform {
    SdrColorTransform::from_linear_matrix(manual_adjustment().linear()).unwrap()
}

fn policy_session() -> (HeadlessSession, Probe) {
    let mut session =
        HeadlessSession::start_with(HeadlessStart::single(OUTPUT, 800, 600).capture_logs());
    session.enable_software_rendering();
    known_monitor(&mut session, 0);
    let (mut client, window) = session.open_window(POLICY_WINDOW, (700, 450));
    client.draw_solid(&mut session, window, POLICY_PIXEL);
    session.move_pointer(point(790.0, 590.0));
    // Seed accepted opaque preferences without a save action. The actual worker
    // must derive, return and adopt the transform on its ordinary event path.
    if session.runtime.wayland.desktop_persistent_state.is_null() {
        session.runtime.wayland.desktop_persistent_state = serde_json::json!({"hidden_bars": []});
    }
    session.runtime.wayland.desktop_persistent_state["display_color"] =
        serde_json::json!({"mode": "manual", "kelvin": 4000});
    session.runtime.desktop_store.contents.generation =
        session.runtime.wayland.desktop_persistent_state.clone();
    session.runtime.reconcile_active_desktop_state().unwrap();
    let answered = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        session.await_desktop_answers();
    }));
    if let Err(error) = answered {
        eprintln!(
            "color policy worker fixture failed:\n{}",
            session.captured_logs()
        );
        std::panic::resume_unwind(error);
    }
    assert_manual_policy(&session);
    let frame = session.render_output(OUTPUT);
    assert_policy_pixel(&frame, true);
    (session, client)
}

fn assert_manual_policy(session: &HeadlessSession) -> OutputColorPipelineIdentity {
    let colors = &session.runtime.wayland.desktop_appearance.output_colors;
    assert_eq!(
        colors.len(),
        1,
        "the real policy did not select Manual color"
    );
    assert_eq!(
        colors[0].encoding,
        SdrImageDescription::named(SdrPrimaries::Srgb, SdrTransfer::CompoundPower24)
    );
    assert_eq!(colors[0].linear_adjustment, manual_adjustment());
    assert_eq!(colors[0].legacy_transform().unwrap(), manual_transform());
    assert_eq!(colors[0].calibration, None);
    assert_eq!(colors[0].profile, None);
    assert!(colors[0].target.matches_display(&session.displays()[0]));
    assert_eq!(
        session.runtime.wayland.desktop_persistent_state["display_color"]["mode"],
        "manual"
    );
    colors[0].pipeline_identity()
}

fn assert_policy_pixel(frame: &SoftwareFrame, manual: bool) {
    let expected = if manual {
        let rgb = manual_transform()
            .apply_rgb(std::array::from_fn(|c| f32::from(POLICY_PIXEL[c]) / 255.0))
            .unwrap();
        [rgb[0], rgb[1], rgb[2]].map(|v| (v * 255.0).round() as u8)
    } else {
        POLICY_PIXEL[..3].try_into().unwrap()
    };
    let matching = frame
        .pixels
        .as_chunks::<4>()
        .0
        .iter()
        .filter(|pixel| pixel[3] == 255 && (0..3).all(|c| pixel[c].abs_diff(expected[c]) <= 1))
        .count();
    assert!(
        matching > 50,
        "actual output lacks the client color {expected:?}"
    );
}

type PolicyCaptures = ((u32, u32, Vec<u8>), (u32, u32, Vec<u8>));

fn policy_window_capture(session: &mut HeadlessSession) -> PolicyCaptures {
    let id = session.window_id(POLICY_WINDOW);
    let region = session.client_rectangle(id);
    (
        session.runtime.window_capture_pixels(id, region).unwrap(),
        session
            .runtime
            .test_desktop_capture_pixels(region, true)
            .unwrap(),
    )
}

fn assert_policy_scene(session: &mut HeadlessSession, manual: bool) {
    let state_revision = session.runtime.wayland.state_revision;
    let scene_revision = session.runtime.wayland.desktop_scene_revision;
    let target = session.displays()[0].physical_target();
    let identity = if manual {
        assert_manual_policy(session)
    } else {
        OutputColorPipelineIdentity::Unadjusted
    };
    let observation = session.displays()[0].output_color.clone().unwrap();
    assert_eq!(observation.prepared, Some(identity.clone()));
    assert_eq!(observation.unavailable, None);
    let canonical = session.canonical_output_pixels(OUTPUT);
    assert_eq!(canonical.state_revision, state_revision);
    assert_eq!(canonical.scene_revision, scene_revision);
    assert_eq!(canonical.target, target);
    // An isolated reference draw cannot publish a color or frame completion.
    assert_eq!(session.displays()[0].output_color, Some(observation));
    let actual = session.render_output(OUTPUT);
    assert_eq!(actual.identity.state_revision, state_revision);
    assert_eq!(actual.identity.scene_revision, scene_revision);
    assert_eq!(session.displays()[0].physical_target(), target);
    assert_eq!(actual.identity.width, canonical.width);
    assert_eq!(actual.identity.height, canonical.height);
    assert_eq!(actual.identity.rectangle, canonical.grid.rectangle);
    assert_eq!(actual.identity.scale_percent, canonical.grid.scale_percent);
    assert_eq!(
        session.displays()[0]
            .output_color
            .as_ref()
            .unwrap()
            .presented,
        Some(identity)
    );
    let transform = manual_transform();
    // The real confirmation UI dims the client. Compare its current composed
    // opaque pixels instead of expecting the undimmed client through the veil.
    // This inset is outside the fixture's cursor at the output's bottom right.
    let mut changed = 0;
    for y in 80..160 {
        for x in 40..160 {
            let index = ((y * 800 + x) * 4) as usize;
            let rgb = std::array::from_fn(|c| f32::from(canonical.pixels[index + c]) / 255.0);
            let expected = if manual {
                transform.apply_rgb(rgb).unwrap()
            } else {
                rgb
            };
            let expected = expected.map(|v| (v * 255.0).round() as u8);
            for (c, &value) in expected.iter().enumerate() {
                assert!(
                    actual.pixels[index + c].abs_diff(value) <= 1,
                    "current policy scene at({x},{y}) channel{c}: {} != {}",
                    actual.pixels[index + c],
                    value
                );
                changed += usize::from(value.abs_diff(canonical.pixels[index + c]) > 1);
            }
        }
    }
    if manual {
        assert!(
            changed > 50,
            "the scene patch did not exercise the selected color transform"
        );
    }
}

fn policy_off_trial(session: &mut HeadlessSession) -> u64 {
    let mut proposed = session.runtime.wayland.desktop_persistent_state.clone();
    proposed["display_color"]["mode"] = serde_json::json!("off");
    let config = session.display_configurations();
    session
        .runtime
        .begin_display_trial_with_colors(&config, Some(&[]), 15, proposed);
    session.settle();
    assert!(session
        .runtime
        .wayland
        .desktop_appearance
        .output_colors
        .is_empty());
    assert_policy_scene(session, false);
    match session.display_change() {
        DisplayChange::Pending { id, .. } => id,
        outcome => panic!("the real worker did not retain the frozen trial: {outcome:?}"),
    }
}

#[test]
fn policy_manual_color_vt_resume_rebases_known_monitor_and_retires_old_completion() {
    seeddesk_test_seal::seal_test!();
    let (mut session, _client) = policy_session();
    let identity = assert_manual_policy(&session);
    let target = session.displays()[0].physical_target().unwrap();
    let capture = policy_window_capture(&mut session);
    let now = session.clock.elapsed();
    let worker = session.generation_process_id();
    let pending = session.submit_render(OUTPUT);
    session.switch_away(2);
    assert!(session.runtime.input_suspended);
    assert_eq!(
        session.runtime.model.session(),
        crate::model::SessionState::Inactive
    );
    assert!(session
        .runtime
        .virtual_outputs
        .values()
        .all(|surface| !surface.sdr_baseline_owned));
    session.runtime.reconcile_active_desktop_state().unwrap();
    session.await_desktop_answers();
    assert_eq!(session.generation_process_id(), worker);
    assert_eq!(session.generation_failure(), None);
    let paused = session.displays()[0].output_color.clone().unwrap();
    assert_eq!(paused.prepared, None);
    assert_eq!(paused.presented, None);
    assert_eq!(
        paused.unavailable,
        Some(crate::desktop_protocol::OutputColorUnavailableReason::HardwareStateUnknown)
    );
    assert_eq!(
        session.displays()[0]
            .output_color
            .as_ref()
            .unwrap()
            .presented,
        None
    );
    session.switch_back();
    let current = session.displays()[0].physical_target().unwrap();
    assert_ne!(current.incarnation, target.incarnation);
    assert_eq!(current.monitor_fingerprint, target.monitor_fingerprint);
    assert_eq!(assert_manual_policy(&session), identity);
    assert!(session.try_complete_render(pending).is_err());
    let observation = session.displays()[0].output_color.clone().unwrap();
    assert_eq!(observation.prepared, Some(identity.clone()));
    assert_eq!(observation.presented, None);
    let resumed = session.render_output(OUTPUT);
    assert_policy_pixel(&resumed, true);
    assert_eq!(
        session.displays()[0]
            .output_color
            .as_ref()
            .unwrap()
            .presented,
        Some(identity)
    );
    assert_eq!(policy_window_capture(&mut session), capture);
    assert_eq!(session.clock.elapsed(), now);
}

#[test]
fn policy_pending_color_vt_resume_restores_accepted_manual_preferences_and_pixels() {
    seeddesk_test_seal::seal_test!();
    let (mut session, _client) = policy_session();
    let identity = assert_manual_policy(&session);
    let preferences = session.runtime.wayland.desktop_persistent_state.clone();
    let capture = policy_window_capture(&mut session);
    let stored = session.stored();
    let id = policy_off_trial(&mut session);
    let pending = session.submit_render(OUTPUT);
    session.switch_away(2);
    session.switch_back();
    assert!(matches!(session.display_change(), DisplayChange::Finished {
        id: finished, outcome: DisplayChangeOutcome::Reverted,
    } if finished == id));
    assert_eq!(assert_manual_policy(&session), identity);
    assert_eq!(
        session.runtime.wayland.desktop_persistent_state,
        preferences
    );
    assert!(session.try_complete_render(pending).is_err());
    assert_eq!(
        session.displays()[0]
            .output_color
            .as_ref()
            .unwrap()
            .presented,
        None
    );
    assert_policy_scene(&mut session, true);
    assert_eq!(policy_window_capture(&mut session), capture);
    assert_eq!(session.stored(), stored);
}

#[test]
fn policy_dead_worker_on_away_vt_restores_trial_colors_and_can_lock_after_return() {
    seeddesk_test_seal::seal_test!();
    let (mut session, _client) = policy_session();
    let identity = assert_manual_policy(&session);
    let preferences = session.runtime.wayland.desktop_persistent_state.clone();
    let capture = policy_window_capture(&mut session);
    let stored = session.stored();
    let window = session.window_id(POLICY_WINDOW);
    let generation = session.generation_process_id();
    let id = policy_off_trial(&mut session);
    let pending = session.submit_render(OUTPUT);
    session.switch_away(2);
    session.expect_generation_failures();
    session.kill_generation();
    session.switch_back();
    session.wait_for("the dead VT worker to recover accepted color", |s| {
        !s.logged("desktop_worker_recovered").is_empty()
    });
    assert_eq!(session.generation_failure(), None);
    assert_ne!(session.generation_process_id(), generation);
    assert!(!process_exists(generation));
    assert!(session.generation_runs_on_the_harness_clock());
    assert!(!session.runtime.input_suspended);
    assert!(session
        .runtime
        .render_submission
        .may_submit(&session.runtime.model));
    assert!(matches!(session.display_change(), DisplayChange::Finished {
        id: finished, outcome: DisplayChangeOutcome::Reverted,
    } if finished == id));
    assert_eq!(assert_manual_policy(&session), identity);
    assert_eq!(
        session.runtime.wayland.desktop_persistent_state,
        preferences
    );
    assert!(session.try_complete_render(pending).is_err());
    assert_policy_scene(&mut session, true);
    assert_eq!(session.window_id(POLICY_WINDOW), window);
    assert_eq!(policy_window_capture(&mut session), capture);
    assert_eq!(session.stored(), stored);
    session.chord(&[keys::LEFT_META], keys::L);
    assert_eq!(
        session.runtime.wayland.desktop_appearance.scene_plane,
        ScenePlane::Exclusive
    );
    assert!(session.runtime.wayland.desktop_appearance.lock_screen);
    assert_eq!(assert_manual_policy(&session), identity);
    session.render_output(OUTPUT);
    assert_eq!(
        session.displays()[0]
            .output_color
            .as_ref()
            .unwrap()
            .presented,
        Some(identity)
    );
}

#[test]
fn policy_worker_death_during_color_trial_restores_manual_without_replacing_client() {
    seeddesk_test_seal::seal_test!();
    let (mut session, _client) = policy_session();
    let identity = assert_manual_policy(&session);
    let window = session.window_id(POLICY_WINDOW);
    let capture = policy_window_capture(&mut session);
    let preferences = session.runtime.wayland.desktop_persistent_state.clone();
    let stored = session.stored();
    let generation = session.generation_process_id();
    let active = session.runtime.active_generation.candidate_id.clone();
    let id = policy_off_trial(&mut session);
    let pending = session.submit_render(OUTPUT);
    session.expect_generation_failures();
    session.kill_generation();
    session.advance(Duration::from_secs(1));
    session.wait_for("the real color policy worker to recover", |s| {
        !s.logged("desktop_worker_recovered").is_empty()
    });
    assert_eq!(session.generation_failure(), None);
    assert_ne!(session.generation_process_id(), generation);
    assert!(!process_exists(generation));
    assert!(session.generation_runs_on_the_harness_clock());
    assert_eq!(session.runtime.active_generation.candidate_id, active);
    assert!(matches!(session.display_change(), DisplayChange::Finished {
        id: finished, outcome: DisplayChangeOutcome::Reverted,
    } if finished == id));
    assert_eq!(assert_manual_policy(&session), identity);
    assert_eq!(
        session.runtime.wayland.desktop_persistent_state,
        preferences
    );
    assert!(session.try_complete_render(pending).is_err());
    assert_eq!(
        session.displays()[0]
            .output_color
            .as_ref()
            .unwrap()
            .presented,
        None
    );
    assert_policy_scene(&mut session, true);
    assert_eq!(session.window_id(POLICY_WINDOW), window);
    assert_eq!(policy_window_capture(&mut session), capture);
    assert_eq!(session.stored(), stored);
}

#[test]
fn policy_reload_during_color_trial_restores_manual_before_candidate_adoption() {
    seeddesk_test_seal::seal_test!();
    let (mut session, _client) = policy_session();
    let identity = assert_manual_policy(&session);
    let window = session.window_id(POLICY_WINDOW);
    let capture = policy_window_capture(&mut session);
    let preferences = session.runtime.wayland.desktop_persistent_state.clone();
    let stored = session.stored();
    let generation = session.generation_process_id();
    let id = policy_off_trial(&mut session);
    let pending = session.submit_render(OUTPUT);
    let candidate = session.reload_canonical_generation("color recovery", "");
    assert_eq!(session.runtime.active_generation.candidate_id, candidate);
    assert_ne!(session.generation_process_id(), generation);
    assert!(session.generation_runs_on_the_harness_clock());
    assert!(matches!(session.display_change(), DisplayChange::Finished {
        id: finished, outcome: DisplayChangeOutcome::Reverted,
    } if finished == id));
    assert_eq!(assert_manual_policy(&session), identity);
    assert_eq!(
        session.runtime.wayland.desktop_persistent_state,
        preferences
    );
    assert!(session.try_complete_render(pending).is_err());
    assert_eq!(
        session.displays()[0]
            .output_color
            .as_ref()
            .unwrap()
            .presented,
        None
    );
    assert_policy_scene(&mut session, true);
    assert_eq!(session.window_id(POLICY_WINDOW), window);
    assert_eq!(policy_window_capture(&mut session), capture);
    assert_eq!(session.stored(), stored);
}

#[test]
fn policy_reload_during_held_color_save_restores_live_manual_without_waiting_for_disk() {
    seeddesk_test_seal::seal_test!();
    let (mut session, _client) = policy_session();
    let identity = assert_manual_policy(&session);
    let preferences = session.runtime.wayland.desktop_persistent_state.clone();
    let (release, wait) = std::sync::mpsc::channel();
    let mut hold = Some(wait);
    session
        .runtime
        .desktop_store
        .test_write_hook(move |_, contents, phase| {
            if phase == StoreWritePhase::BeforeInstall
                && contents.generation["display_color"]["mode"] == "off"
            {
                hold.take()
                    .expect("one held candidate write")
                    .recv_timeout(HANG_GUARD / 4)
                    .context("release the candidate color save")?;
            }
            Ok(())
        });
    session.runtime.desktop_store.save().unwrap();
    let stored = session.stored();
    let capture = policy_window_capture(&mut session);
    let id = policy_off_trial(&mut session);
    session.runtime.resolve_display_trial(id, true);
    assert_eq!(session.display_change(), DisplayChange::Saving { id });
    let candidate = session.reload_canonical_generation("color save recovery", "");
    assert_eq!(session.runtime.active_generation.candidate_id, candidate);
    assert_eq!(assert_manual_policy(&session), identity);
    assert_eq!(
        session.runtime.wayland.desktop_persistent_state,
        preferences
    );
    assert_policy_scene(&mut session, true);
    assert_eq!(policy_window_capture(&mut session), capture);
    assert_eq!(session.stored(), stored);
    assert!(matches!(
        session.display_change(),
        DisplayChange::Pending { .. }
    ));
    release.send(()).unwrap();
    session.wait_for("the real policy cancellation's compensation receipt", |s| {
        matches!(s.display_change(), DisplayChange::Finished {
            id: finished, outcome: DisplayChangeOutcome::Reverted,
        } if finished == id)
    });
    assert_eq!(session.stored(), stored);
    assert_eq!(
        session.runtime.wayland.desktop_persistent_state,
        preferences
    );
    assert_eq!(assert_manual_policy(&session), identity);
}

#[test]
fn policy_post_install_save_failure_restores_manual_and_allows_lock_before_compensation() {
    seeddesk_test_seal::seal_test!();
    let (mut session, _client) = policy_session();
    let identity = assert_manual_policy(&session);
    let preferences = session.runtime.wayland.desktop_persistent_state.clone();
    let (installed, receipt) = std::sync::mpsc::channel();
    let (release, wait) = std::sync::mpsc::channel();
    let mut hold = Some(wait);
    let mut failed = false;
    session
        .runtime
        .desktop_store
        .test_write_hook(move |path, contents, phase| {
            if phase == StoreWritePhase::Installed
                && contents.generation["display_color"]["mode"] == "off"
            {
                installed.send(std::fs::read(path)?).unwrap();
                failed = true;
                bail!("injected post-install color save failure");
            }
            if phase == StoreWritePhase::BeforeInstall && failed {
                hold.take()
                    .expect("one held restoration write")
                    .recv_timeout(HANG_GUARD / 4)
                    .context("release the prior color settings write")?;
                failed = false;
            }
            Ok(())
        });
    session.runtime.desktop_store.save().unwrap();
    let bytes = std::fs::read(&session.runtime.desktop_store.path).unwrap();
    let id = policy_off_trial(&mut session);
    session.runtime.resolve_display_trial(id, true);
    session.wait_for(
        "Manual color to return before the restoration write completes",
        |s| s.runtime.wayland.desktop_appearance.output_colors.len() == 1,
    );
    let candidate = receipt.recv_timeout(HANG_GUARD / 4).unwrap();
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&candidate).unwrap()["generation"]
            ["display_color"]["mode"],
        "off"
    );
    assert_eq!(
        std::fs::read(&session.runtime.desktop_store.path).unwrap(),
        candidate
    );
    assert_eq!(assert_manual_policy(&session), identity);
    assert_policy_scene(&mut session, true);
    // The real worker can still adopt the lock while only the opaque accepted
    // JSON and the selected trial pipeline are frozen behind a disk receipt.
    session.chord(&[keys::LEFT_META], keys::L);
    assert_eq!(
        session.runtime.wayland.desktop_appearance.scene_plane,
        ScenePlane::Exclusive
    );
    assert!(session.runtime.wayland.desktop_appearance.lock_screen);
    assert_eq!(assert_manual_policy(&session), identity);
    session.render_output(OUTPUT);
    assert_eq!(
        session.displays()[0]
            .output_color
            .as_ref()
            .unwrap()
            .presented,
        Some(identity)
    );
    assert!(matches!(
        session.display_change(),
        DisplayChange::Pending { .. }
    ));
    release.send(()).unwrap();
    session.wait_for("the real policy's failed-save restoration receipt", |s| {
        matches!(s.display_change(), DisplayChange::Finished {
            id: finished, outcome: DisplayChangeOutcome::SaveFailed,
        } if finished == id)
    });
    assert_eq!(
        std::fs::read(&session.runtime.desktop_store.path).unwrap(),
        bytes
    );
    assert_eq!(
        session.runtime.wayland.desktop_persistent_state,
        preferences
    );
}

fn color(session: &HeadlessSession, output: &str) -> OutputColorDeclaration {
    OutputColorDeclaration {
        target: session
            .displays()
            .iter()
            .find(|d| d.name == output)
            .unwrap()
            .physical_target()
            .unwrap(),
        encoding: SdrImageDescription::named(SdrPrimaries::Srgb, SdrTransfer::CompoundPower24),
        linear_adjustment: ColorMatrix::new([[0, 65536, 0], [0, 0, 32768], [49152, 0, 0]]).unwrap(),
        calibration: None,
        profile: None,
    }
}

fn adopt(session: &mut HeadlessSession, values: Vec<OutputColorDeclaration>) -> Result<()> {
    let before = session.runtime.wayland.desktop_snapshot();
    let mut after = before.clone();
    after.appearance.output_colors = values;
    let after = session.runtime.prepare_gpu_migration(&before, after)?;
    session.runtime.apply_desktop_state(&after);
    Ok(())
}

fn transformed(baseline: &[u8], actual: &[u8]) {
    assert_eq!(actual.len(), baseline.len());
    for (index, (before, after)) in baseline
        .as_chunks::<4>()
        .0
        .iter()
        .zip(actual.as_chunks::<4>().0.iter())
        .enumerate()
    {
        // The supported nominal declaration mixes LINEAR channels. Keep the
        // independent electrical reference and original one-byte tolerance.
        let scale_linear = |value: u8, gain: f64| {
            let linear = seeddesk_core::color::srgb_to_linear(f64::from(value) / 255.0).unwrap();
            (seeddesk_core::color::linear_to_srgb(linear * gain).unwrap() * 255.0).round() as u8
        };
        let expected = [
            before[1],
            scale_linear(before[2], 0.5),
            scale_linear(before[0], 0.75),
            255,
        ];
        for c in 0..4 {
            assert!(
                after[c].abs_diff(expected[c]) <= 1,
                "pixel {index} channel {c}: {after:?} != {expected:?}"
            );
        }
    }
}

#[test]
fn exact_off_preserves_every_output_pixel_and_nonidentity_colors_every_layer() {
    seeddesk_test_seal::seal_test!();
    let mut session = start();
    let before = session.render_output(OUTPUT);
    let mut off = color(&session, OUTPUT);
    off.linear_adjustment = ColorMatrix::identity();
    adopt(&mut session, vec![off]).unwrap();
    assert_eq!(session.render_output(OUTPUT).pixels, before.pixels);
    let value = color(&session, OUTPUT);
    let identity = value.pipeline_identity();
    let incarnation = value.target.incarnation;
    let now = session.clock.elapsed();
    adopt(&mut session, vec![value]).unwrap();
    assert_eq!(
        session.displays()[0].physical.as_ref().unwrap().incarnation,
        incarnation
    );
    let observation = session.displays()[0].output_color.clone().unwrap();
    assert_eq!(observation.prepared, Some(identity.clone()));
    assert_eq!(observation.presented, None);
    let colored = session.render_output(OUTPUT);
    transformed(&before.pixels, &colored.pixels);
    assert_eq!(
        session.displays()[0]
            .output_color
            .as_ref()
            .unwrap()
            .presented,
        Some(identity)
    );
    assert_eq!(session.clock.elapsed(), now);
    // All three rotating scanout targets must first see this selected quad.
    for _ in 0..3 {
        session.render_output(OUTPUT);
    }
    assert!(
        session.render_output(OUTPUT).damage.is_empty(),
        "an unchanged color source must retain its damage history"
    );
    adopt(&mut session, Vec::new()).unwrap();
    assert_eq!(session.render_output(OUTPUT).pixels, before.pixels);
}

#[test]
fn old_inflight_color_frame_cannot_report_the_new_pipeline_as_presented() {
    seeddesk_test_seal::seal_test!();
    let mut session = start();
    let pending = session.submit_render(OUTPUT);
    let before = session.runtime.wayland.desktop_scene_revision;
    let value = color(&session, OUTPUT);
    adopt(&mut session, vec![value]).unwrap();
    assert_eq!(session.runtime.wayland.desktop_scene_revision, before);
    assert!(session.try_complete_render(pending).is_err());
    assert_eq!(
        session.displays()[0]
            .output_color
            .as_ref()
            .unwrap()
            .presented,
        None
    );
    session.render_output(OUTPUT);
    assert!(matches!(
        session.displays()[0]
            .output_color
            .as_ref()
            .unwrap()
            .presented,
        Some(OutputColorPipelineIdentity::Transform { .. })
    ));
}

#[test]
fn stale_physical_color_target_rejects_adoption_and_keeps_previous_pixels() {
    seeddesk_test_seal::seal_test!();
    let mut session = start();
    let value = color(&session, OUTPUT);
    adopt(&mut session, vec![value.clone()]).unwrap();
    let working = session.render_output(OUTPUT);
    let mut stale = value;
    stale.target.incarnation += 1;
    assert!(adopt(&mut session, vec![stale]).is_err());
    assert_eq!(session.render_output(OUTPUT).pixels, working.pixels);
}

#[test]
fn metadata_only_change_retains_proven_presentation_and_static_pixels() {
    seeddesk_test_seal::seal_test!();
    let mut session = start();
    let mut value = color(&session, OUTPUT);
    adopt(&mut session, vec![value.clone()]).unwrap();
    let shown = session.render_output(OUTPUT);
    for _ in 0..3 {
        session.render_output(OUTPUT);
    }
    let observation = session.displays()[0].output_color.clone();
    value.profile = Some(crate::desktop_protocol::DisplayColorProfileIdentity {
        fingerprint: "a".repeat(64),
        description: "A renamed profile".into(),
    });
    value.encoding = SdrImageDescription::from_matrix_trc(value.encoding.matrix_trc());
    value.calibration = Some(std::array::from_fn(|_| TransferCurve::identity()));
    adopt(&mut session, vec![value]).unwrap();
    assert_eq!(session.displays()[0].output_color, observation);
    let repeated = session.render_output(OUTPUT);
    assert_eq!(repeated.pixels, shown.pixels);
    assert!(repeated.damage.is_empty());
}

#[test]
fn unrelated_state_updates_allow_a_matching_post_adoption_completion() {
    seeddesk_test_seal::seal_test!();
    let mut session = start();
    let value = color(&session, OUTPUT);
    adopt(&mut session, vec![value]).unwrap();
    let pending = session.submit_render(OUTPUT);
    let state = session.runtime.wayland.desktop_snapshot();
    session.runtime.apply_desktop_state(&state);
    session.complete_render(pending);
    let observation = session.displays()[0].output_color.clone().unwrap();
    assert_eq!(observation.presented, observation.prepared);
}

#[test]
fn independent_outputs_and_a_fitted_mirror_select_separate_physical_transforms() {
    seeddesk_test_seal::seal_test!();
    let mirror = "Virtual-2";
    let mut session = HeadlessSession::start(&[
        VirtualDisplay::new(OUTPUT, 800, 600),
        VirtualDisplay::new(mirror, 1000, 700),
    ]);
    session.enable_software_rendering();
    for mirrored in [false, true] {
        adopt(&mut session, Vec::new()).unwrap();
        let mut config = session.display_configurations();
        if mirrored {
            config[1].mirror_of = Some(OUTPUT.into());
            config[1].x = 0;
            config[1].y = 0;
            session
                .runtime
                .apply_display_configuration(&config)
                .unwrap();
        }
        let source = session.render_output(OUTPUT);
        let target = session.render_output(mirror);
        let value = color(&session, mirror);
        adopt(&mut session, vec![value]).unwrap();
        assert_eq!(session.render_output(OUTPUT).pixels, source.pixels);
        transformed(&target.pixels, &session.render_output(mirror).pixels);
        let value = color(&session, OUTPUT);
        adopt(&mut session, vec![value]).unwrap();
        transformed(&source.pixels, &session.render_output(OUTPUT).pixels);
        assert_eq!(session.render_output(mirror).pixels, target.pixels);
    }
}

#[test]
fn physical_color_follows_theme_effect_and_also_applies_to_exclusive_scenes() {
    seeddesk_test_seal::seal_test!();
    let mut session = start();
    let original = session.runtime.wayland.desktop_snapshot();
    let mut state = original.clone();
    state.appearance.gpu_scene.effect = Some(crate::generation_primitives::builders::full_screen_effect(
        "vec4 seeddesk_effect(vec2 uv, vec4 composed) { return vec4(vec3(1.0)-composed.rgb,1.0); }", [0;16],
    ));
    let state = session
        .runtime
        .prepare_gpu_migration(&original, state)
        .unwrap();
    session.runtime.apply_desktop_state(&state);
    for plane in [ScenePlane::Chrome, ScenePlane::Exclusive] {
        adopt(&mut session, Vec::new()).unwrap();
        let before = session.runtime.wayland.desktop_snapshot();
        let mut after = before.clone();
        after.appearance.scene_plane = plane;
        let after = session
            .runtime
            .prepare_gpu_migration(&before, after)
            .unwrap();
        session.runtime.apply_desktop_state(&after);
        let baseline = session.render_output(OUTPUT);
        let value = color(&session, OUTPUT);
        adopt(&mut session, vec![value]).unwrap();
        transformed(&baseline.pixels, &session.render_output(OUTPUT).pixels);
    }
}

#[test]
fn cursor_popup_and_foreground_are_colored_but_capture_bytes_stay_canonical() {
    seeddesk_test_seal::seal_test!();
    let mut session = start();
    let (mut client, window) = session.open_window("Color pixels", (220, 160));
    client.draw_solid(
        &mut session,
        window,
        [171, 63, 211, 255], // theme-ratchet: content — independent client pixels
    );
    let popup = client.create_popup(
        &mut session,
        window,
        Rect {
            x: 40,
            y: 40,
            width: 1,
            height: 1,
        },
        (60, 40),
    );
    let (_, _, width, height) = client.state.popups[popup].placed.unwrap();
    client.draw_popup_rgba(
        &mut session,
        popup,
        &[23, 189, 71, 255].repeat((width * height) as usize), // theme-ratchet: content — independent popup pixels
    );
    session.move_pointer(crate::model::Point { x: 17.0, y: 25.0 });
    let region = Rect {
        x: 0,
        y: 0,
        width: 800,
        height: 600,
    };
    let captures: Vec<_> = [false, true]
        .into_iter()
        .map(|public| {
            session
                .runtime
                .test_desktop_capture_pixels(region, public)
                .unwrap()
        })
        .collect();
    let id = session.window_id("Color pixels");
    let content = session.client_rectangle(id);
    let window_capture = session.runtime.window_capture_pixels(id, content).unwrap();
    let baseline = session.render_output(OUTPUT);
    assert!(baseline
        .pixels
        .as_chunks::<4>()
        .0
        .contains(&[23, 189, 71, 255])); // theme-ratchet: content — exact popup pixel witness
    let value = color(&session, OUTPUT);
    adopt(&mut session, vec![value]).unwrap();
    transformed(&baseline.pixels, &session.render_output(OUTPUT).pixels);
    for (index, public) in [false, true].into_iter().enumerate() {
        assert_eq!(
            session
                .runtime
                .test_desktop_capture_pixels(region, public)
                .unwrap(),
            captures[index]
        );
    }
    assert_eq!(
        session.runtime.window_capture_pixels(id, content).unwrap(),
        window_capture
    );
}

#[test]
fn held_frame_is_colored_on_output_without_mutating_the_retained_srgb_image() {
    seeddesk_test_seal::seal_test!();
    let mut session = start();
    session.tap(99);
    let image = session.runtime.held_desktop.as_ref().unwrap().rasters[0]
        .image
        .clone();
    let baseline = session.render_output(OUTPUT);
    let value = color(&session, OUTPUT);
    adopt(&mut session, vec![value]).unwrap();
    transformed(&baseline.pixels, &session.render_output(OUTPUT).pixels);
    assert_eq!(
        session.runtime.held_desktop.as_ref().unwrap().rasters[0]
            .image
            .pixels,
        image.pixels
    );
}

fn isolate_broker(session: &mut HeadlessSession) {
    // These cases test the real broker transaction without requiring a policy
    // that regenerates synthetic color declarations on worker events.
    session.runtime.desktop_restored = false;
}

fn trial(session: &mut HeadlessSession, colors: Option<Vec<OutputColorDeclaration>>) -> u64 {
    let config = session.display_configurations();
    let proposed = serde_json::json!({"color_test_candidate": true});
    session
        .runtime
        .begin_display_trial_with_colors(&config, colors.as_deref(), 1, proposed);
    match session.display_change() {
        DisplayChange::Pending { id, .. } => id,
        outcome => panic!("trial was not adopted: {outcome:?}"),
    }
}

#[test]
fn color_trial_freezes_keep_and_expiry_restores_prior_pixels_without_retargeting() {
    seeddesk_test_seal::seal_test!();
    let mut session = start();
    isolate_broker(&mut session);
    let baseline = session.render_output(OUTPUT);
    let value = color(&session, OUTPUT);
    let target = value.target.clone();
    let store = session.stored();
    let persistent = session.runtime.wayland.desktop_persistent_state.clone();
    let id = trial(&mut session, Some(vec![value]));
    transformed(&baseline.pixels, &session.render_output(OUTPUT).pixels);
    assert_eq!(
        session.displays()[0].physical_target(),
        Some(target.clone())
    );
    assert_eq!(session.stored(), store);
    assert_eq!(session.runtime.wayland.desktop_persistent_state, persistent);
    assert!(
        adopt(&mut session, Vec::new()).is_err(),
        "pending trial must freeze its declarations"
    );
    session.advance(Duration::from_secs(1));
    session.runtime.maintain_display_trial();
    assert!(matches!(session.display_change(), DisplayChange::Finished {
        id: finished, outcome: DisplayChangeOutcome::Reverted,
    } if finished == id));
    assert_eq!(session.displays()[0].physical_target(), Some(target));
    assert_eq!(session.render_output(OUTPUT).pixels, baseline.pixels);
    session.runtime.resolve_display_trial(id, true);
    assert_eq!(
        session.stored(),
        store,
        "late Keep cannot persist an expired candidate"
    );
}

#[test]
fn clearing_color_trial_revert_restores_the_retained_accepted_pipeline() {
    seeddesk_test_seal::seal_test!();
    let mut session = start();
    let value = color(&session, OUTPUT);
    adopt(&mut session, vec![value.clone()]).unwrap();
    isolate_broker(&mut session);
    let accepted = session.render_output(OUTPUT);
    let id = trial(&mut session, Some(Vec::new()));
    assert_ne!(session.render_output(OUTPUT).pixels, accepted.pixels);
    session.runtime.resolve_display_trial(id, false);
    assert_eq!(
        session.runtime.wayland.desktop_appearance.output_colors,
        vec![value]
    );
    assert_eq!(session.render_output(OUTPUT).pixels, accepted.pixels);
}

#[test]
fn color_save_failure_restores_appearance_resources_and_persistent_json() {
    seeddesk_test_seal::seal_test!();
    let mut session = HeadlessSession::start_with(
        HeadlessStart::single(OUTPUT, 800, 600)
            .store(br#"{"schema":999,"displays":[],"generation":null}"#.to_vec()),
    );
    session.enable_software_rendering();
    isolate_broker(&mut session);
    let baseline = session.render_output(OUTPUT);
    let persistent = session.runtime.wayland.desktop_persistent_state.clone();
    let stored = session.stored();
    let value = color(&session, OUTPUT);
    let id = trial(&mut session, Some(vec![value]));
    session.render_output(OUTPUT);
    session.runtime.resolve_display_trial(id, true);
    assert!(matches!(session.display_change(), DisplayChange::Finished {
        id: finished, outcome: DisplayChangeOutcome::SaveFailed,
    } if finished == id));
    assert_eq!(session.runtime.wayland.desktop_persistent_state, persistent);
    assert_eq!(session.stored(), stored);
    assert_eq!(session.render_output(OUTPUT).pixels, baseline.pixels);
}

#[test]
fn unknown_native_baseline_keeps_managed_frames_unavailable_and_allows_mode_trials() {
    seeddesk_test_seal::seal_test!();
    let mut session = start();
    isolate_broker(&mut session);
    let region = session.runtime.virtual_outputs[&0].rectangle;
    let before = session
        .runtime
        .test_desktop_capture_pixels(region, true)
        .unwrap();
    session
        .runtime
        .virtual_outputs
        .values_mut()
        .next()
        .unwrap()
        .sdr_baseline_owned = false;
    assert!(session.try_submit_render(OUTPUT, None).is_err());
    let observation = session.displays()[0].output_color.clone();
    assert_eq!(
        observation.as_ref().unwrap().unavailable,
        Some(crate::desktop_protocol::OutputColorUnavailableReason::HardwareStateUnknown)
    );
    assert_eq!(observation.as_ref().unwrap().prepared, None);
    assert_eq!(observation.as_ref().unwrap().presented, None);
    let value = color(&session, OUTPUT);
    assert!(adopt(&mut session, vec![value]).is_err());
    assert_eq!(session.displays()[0].output_color, observation);
    assert!(session.try_submit_render(OUTPUT, None).is_err());
    assert_eq!(
        session
            .runtime
            .test_desktop_capture_pixels(region, true)
            .unwrap(),
        before
    );
    let id = trial(&mut session, None);
    session.runtime.resolve_display_trial(id, false);
    assert_eq!(
        session
            .runtime
            .test_desktop_capture_pixels(region, true)
            .unwrap(),
        before
    );
}

#[test]
fn native_capacity_failure_keeps_the_previous_adopted_resources_and_pixels() {
    seeddesk_test_seal::seal_test!();
    let mut session = start();
    let value = color(&session, OUTPUT);
    adopt(&mut session, vec![value.clone()]).unwrap();
    let accepted = session.render_output(OUTPUT);
    let observation = session.displays()[0].output_color.clone();
    session
        .runtime
        .software_rendering
        .as_mut()
        .unwrap()
        .raster_textures
        .output_colors
        .constrain_for_test(4096, 1, 128 * 1024 * 1024);
    let mut rejected = value;
    rejected.linear_adjustment =
        ColorMatrix::from_linear([[0.5, 0.0, 0.0], [0.0, 0.75, 0.0], [0.0, 0.0, 1.0]]).unwrap();
    assert!(adopt(&mut session, vec![rejected]).is_err());
    assert_eq!(session.displays()[0].output_color, observation);
    assert_eq!(session.render_output(OUTPUT).pixels, accepted.pixels);
}

#[test]
fn failed_partial_modeset_restores_both_accepted_physical_color_pipelines() {
    seeddesk_test_seal::seal_test!();
    let second = "Virtual-2";
    let mut session = HeadlessSession::start_with(
        HeadlessStart::new(&[
            VirtualDisplay::with_modes(OUTPUT, &[(1024, 768, 60), (800, 600, 60)]),
            VirtualDisplay::with_modes(second, &[(1024, 768, 60), (800, 600, 60)]),
        ])
        .fault("display-modeset-after-first"),
    );
    session.enable_software_rendering();
    known_monitor(&mut session, 0);
    known_monitor(&mut session, 1);
    let first_color = color(&session, OUTPUT);
    let second_color = color(&session, second);
    adopt(&mut session, vec![first_color, second_color]).unwrap();
    isolate_broker(&mut session);
    let accepted = [session.render_output(OUTPUT), session.render_output(second)];
    let original = session.display_configurations();
    let mut requested = original.clone();
    for slot in &mut requested {
        slot.mode = session
            .displays()
            .iter()
            .find(|d| d.name == slot.name)
            .unwrap()
            .modes
            .iter()
            .find(|mode| **mode != slot.mode)
            .copied()
            .unwrap();
    }
    let mut candidate = color(&session, OUTPUT);
    candidate.linear_adjustment =
        ColorMatrix::from_linear([[0.5, 0.0, 0.0], [0.0, 0.5, 0.0], [0.0, 0.0, 0.5]]).unwrap();
    session.runtime.begin_display_trial_with_colors(
        &requested,
        Some(&[candidate]),
        15,
        serde_json::json!({"candidate": true}),
    );
    assert!(matches!(
        session.display_change(),
        DisplayChange::Finished {
            outcome: DisplayChangeOutcome::ApplyFailed,
            ..
        }
    ));
    assert_eq!(session.display_configurations(), original);
    for (index, output) in [OUTPUT, second].into_iter().enumerate() {
        let restored = session.render_output(output);
        assert_eq!(restored.pixels, accepted[index].pixels);
        let declaration = session
            .runtime
            .wayland
            .desktop_appearance
            .output_colors
            .iter()
            .find(|c| c.target.name == output)
            .unwrap();
        assert!(declaration
            .target
            .matches_display(&session.displays()[index]));
    }
}

#[test]
fn post_install_save_failure_restores_pixels_before_disk_and_compensates_exact_bytes() {
    seeddesk_test_seal::seal_test!();
    let mut session = start();
    isolate_broker(&mut session);
    let (installed, installed_receipt) = std::sync::mpsc::channel();
    let (release, wait) = std::sync::mpsc::channel();
    let mut failed = false;
    session
        .runtime
        .desktop_store
        .test_write_hook(move |path, contents, phase| {
            if phase == StoreWritePhase::Installed
                && contents.generation["color_test_candidate"] == true
            {
                installed.send(std::fs::read(path)?).unwrap();
                failed = true;
                bail!("injected failure after real candidate install");
            }
            if phase == StoreWritePhase::BeforeInstall && failed {
                wait.recv_timeout(HANG_GUARD / 4)
                    .context("release the compensation write")?;
                failed = false;
            }
            Ok(())
        });
    let previous = serde_json::json!({"accepted_setting": 7});
    session.runtime.desktop_store.contents.generation = previous.clone();
    session.runtime.wayland.desktop_persistent_state = previous.clone();
    session.runtime.desktop_store.save().unwrap();
    let original_bytes = std::fs::read(&session.runtime.desktop_store.path).unwrap();
    let baseline = session.render_output(OUTPUT);
    let now = session.clock.elapsed();
    let value = color(&session, OUTPUT);
    let id = trial(&mut session, Some(vec![value]));
    session.runtime.resolve_display_trial(id, true);
    session.wait_for(
        "the accepted live color to be restored before compensation completes",
        |s| {
            s.runtime
                .wayland
                .desktop_appearance
                .output_colors
                .is_empty()
        },
    );
    let installed = installed_receipt.recv_timeout(HANG_GUARD / 4).unwrap();
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&installed).unwrap()["generation"],
        serde_json::json!({"color_test_candidate": true})
    );
    assert_eq!(
        std::fs::read(&session.runtime.desktop_store.path).unwrap(),
        installed
    );
    assert_eq!(session.render_output(OUTPUT).pixels, baseline.pixels);
    assert_eq!(session.runtime.wayland.desktop_persistent_state, previous);
    assert!(matches!(
        session.display_change(),
        DisplayChange::Pending { .. }
    ));
    assert_eq!(session.clock.elapsed(), now);
    release.send(()).unwrap();
    session.wait_for("the exact compensation receipt", |s| {
        matches!(
            s.display_change(),
            DisplayChange::Finished {
                outcome: DisplayChangeOutcome::SaveFailed,
                ..
            }
        )
    });
    assert_eq!(
        std::fs::read(&session.runtime.desktop_store.path).unwrap(),
        original_bytes
    );
}

#[test]
fn failed_compensation_reports_durable_uncertainty_and_keeps_safe_live_state() {
    seeddesk_test_seal::seal_test!();
    let mut session =
        HeadlessSession::start_with(HeadlessStart::single(OUTPUT, 800, 600).capture_logs());
    session.enable_software_rendering();
    isolate_broker(&mut session);
    let mut failed = false;
    session
        .runtime
        .desktop_store
        .test_write_hook(move |_, contents, phase| {
            if phase == StoreWritePhase::Installed
                && contents.generation["color_test_candidate"] == true
            {
                failed = true;
                bail!("injected post-install failure");
            }
            ensure!(
                !(phase == StoreWritePhase::BeforeInstall && failed),
                "injected compensation failure before install"
            );
            Ok(())
        });
    let baseline = session.render_output(OUTPUT);
    let previous = session.runtime.wayland.desktop_persistent_state.clone();
    let value = color(&session, OUTPUT);
    let id = trial(&mut session, Some(vec![value]));
    session.runtime.resolve_display_trial(id, true);
    session.wait_for("the bounded failed restoration receipt", |s| {
        matches!(
            s.display_change(),
            DisplayChange::Finished {
                outcome: DisplayChangeOutcome::SaveFailed,
                ..
            }
        )
    });
    assert_eq!(session.runtime.wayland.desktop_persistent_state, previous);
    assert_eq!(session.render_output(OUTPUT).pixels, baseline.pixels);
    assert_eq!(
        session
            .logged("display_color_durable_rollback_failed")
            .len(),
        1
    );
    assert_eq!(
        session.stored().unwrap()["generation"],
        serde_json::json!({"color_test_candidate":true})
    );
}

#[test]
fn cancel_during_held_save_restores_live_color_and_orders_the_prior_disk_write_last() {
    seeddesk_test_seal::seal_test!();
    let mut session = start();
    isolate_broker(&mut session);
    let (release, wait) = std::sync::mpsc::channel();
    let writes = session.hold_store_writes(wait);
    let baseline = session.render_output(OUTPUT);
    let previous = session.runtime.wayland.desktop_persistent_state.clone();
    let value = color(&session, OUTPUT);
    let id = trial(&mut session, Some(vec![value]));
    session.runtime.resolve_display_trial(id, true);
    assert_eq!(session.display_change(), DisplayChange::Saving { id });
    // The exact cancellation entry used before generation reload/Restore.
    session
        .runtime
        .revert_display_trial(DisplayChangeOutcome::Reverted);
    assert_eq!(session.runtime.wayland.desktop_persistent_state, previous);
    assert_eq!(session.render_output(OUTPUT).pixels, baseline.pixels);
    assert!(matches!(
        session.display_change(),
        DisplayChange::Pending { .. }
    ));
    release.send(()).unwrap();
    session.wait_for("the ordered cancellation compensation receipt", |s| {
        matches!(
            s.display_change(),
            DisplayChange::Finished {
                outcome: DisplayChangeOutcome::Reverted,
                ..
            }
        )
    });
    assert_eq!(session.stored().unwrap()["generation"], previous);
    assert!(!writes.outlasted.load(std::sync::atomic::Ordering::Acquire));
}

#[test]
fn pending_trial_refuses_persistent_mutation_but_adopts_exclusive_lock_scene() {
    seeddesk_test_seal::seal_test!();
    let mut session = start();
    isolate_broker(&mut session);
    let previous = session.runtime.wayland.desktop_persistent_state.clone();
    let value = color(&session, OUTPUT);
    trial(&mut session, Some(vec![value]));
    let before = session.runtime.wayland.desktop_snapshot();
    let mut after = before.clone();
    after.persistent_state = serde_json::json!({"unrelated_legacy_normalization":true});
    after.appearance.scene_plane = ScenePlane::Exclusive;
    after.appearance.lock_screen = true;
    let after = session
        .runtime
        .prepare_gpu_migration(&before, after)
        .unwrap();
    session.runtime.apply_desktop_state(&after);
    assert_eq!(session.runtime.wayland.desktop_persistent_state, previous);
    assert_eq!(
        session.runtime.wayland.desktop_appearance.scene_plane,
        ScenePlane::Exclusive
    );
    assert!(session.runtime.wayland.desktop_appearance.lock_screen);
    session.runtime.maintain_display_trial();
    assert!(session
        .runtime
        .wayland
        .desktop_appearance
        .output_colors
        .is_empty());
    session.render_output(OUTPUT);
}

#[test]
fn unknown_monitor_lifetime_replacement_drops_calibration_and_rejects_old_custody() {
    seeddesk_test_seal::seal_test!();
    let mut session = HeadlessSession::start_software(OUTPUT, 800, 600);
    let baseline = session.render_output(OUTPUT);
    let mut value = color(&session, OUTPUT);
    assert_eq!(value.target.monitor_fingerprint, None);
    value.calibration = Some(std::array::from_fn(|_| {
        TransferCurve::new(vec![0, 32768]).unwrap()
    }));
    adopt(&mut session, vec![value.clone()]).unwrap();
    assert_ne!(session.render_output(OUTPUT).pixels, baseline.pixels);
    isolate_broker(&mut session);
    let config = session.display_configurations();
    session
        .runtime
        .apply_display_configuration(&config)
        .unwrap();
    assert_ne!(
        session.displays()[0].physical_target(),
        Some(value.target.clone())
    );
    let observation = session.displays()[0].output_color.clone().unwrap();
    assert_eq!(
        observation.unavailable,
        Some(crate::desktop_protocol::OutputColorUnavailableReason::StaleTarget)
    );
    assert_eq!(observation.prepared, None);
    assert_eq!(observation.presented, None);
    assert!(session
        .runtime
        .wayland
        .desktop_appearance
        .output_colors
        .is_empty());
    assert!(session.try_submit_render(OUTPUT, None).is_err());
    // Stale selection cannot silently prove Off. Explicitly prepare/select the
    // fresh target's canonical pipeline before comparing its restored pixels.
    session.runtime.prepare_output_colors(&[], None).unwrap();
    session
        .runtime
        .adopt_output_colors(&[], session.runtime.wayland.state_revision);
    assert_eq!(session.render_output(OUTPUT).pixels, baseline.pixels);
    assert!(adopt(&mut session, vec![value]).is_err());
}

#[test]
fn real_lock_curtain_and_magnified_output_receive_color_after_their_composition() {
    seeddesk_test_seal::seal_test!();
    let mut session = start();
    session.chord(&[keys::LEFT_META], keys::L);
    assert!(session.runtime.wayland.desktop_appearance.lock_screen);
    assert_eq!(
        session.runtime.wayland.desktop_appearance.scene_plane,
        ScenePlane::Exclusive
    );
    let before = session.runtime.wayland.desktop_snapshot();
    let mut after = before.clone();
    after.appearance.zoom_percent = Some(175);
    let after = session
        .runtime
        .prepare_gpu_migration(&before, after)
        .unwrap();
    session.runtime.apply_desktop_state(&after);
    let baseline = session.render_output(OUTPUT);
    let value = color(&session, OUTPUT);
    adopt(&mut session, vec![value]).unwrap();
    transformed(&baseline.pixels, &session.render_output(OUTPUT).pixels);
}
