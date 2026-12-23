use super::*;
use crate::desktop_protocol::MAX_DISPLAY_SCALE_PERCENT;

pub(super) fn rect(x: i32, y: i32, width: i32, height: i32) -> Rect {
    Rect {
        x,
        y,
        width,
        height,
    }
}

pub(super) fn display_mode(width: i32, height: i32, refresh_mhz: i32) -> DisplayMode {
    DisplayMode {
        width,
        height,
        refresh_mhz,
    }
}

fn active_submission() -> (CompositorModel, RenderSubmissionState) {
    let mut model = CompositorModel::new(vec![rect(0, 0, 1920, 1080)]);
    model.activate();
    (model, RenderSubmissionState::default())
}

pub(super) fn make_fifo(path: &Path) {
    let path = CString::new(path.as_os_str().as_bytes()).unwrap();
    let result = unsafe { libc::mkfifo(path.as_ptr(), 0o700) };
    assert_eq!(result, 0, "mkfifo failed: {}", io::Error::last_os_error());
}

pub(super) fn process_is_live(pid: u32) -> bool {
    let Ok(stat) = fs::read_to_string(format!("/proc/{pid}/stat")) else {
        return false;
    };
    stat.rsplit_once(") ")
        .and_then(|(_, fields)| fields.as_bytes().first().copied())
        .is_some_and(|state| state != b'Z')
}

/// Stand-in for an advertised DRM mode; drm::control::Mode can only be constructed from kernel
/// structs, so ranking, deduplication, and bounding are tested through the same generic.
fn advertised(
    width: i32,
    height: i32,
    refresh_mhz: i32,
    preferred: bool,
) -> (ModeRank, DisplayMode) {
    let area = u32::try_from(width * height).unwrap();
    (
        (
            area,
            u16::try_from(width).unwrap(),
            u16::try_from(height).unwrap(),
            refresh_mhz,
            preferred,
            u32::try_from(refresh_mhz).unwrap(),
        ),
        display_mode(width, height, refresh_mhz),
    )
}

fn bounded(
    modes: &[(ModeRank, DisplayMode)],
    current: (ModeRank, DisplayMode),
) -> Vec<DisplayMode> {
    bounded_ranked_modes(modes, current, |mode| mode.0, |mode| mode.1)
        .into_iter()
        .map(|mode| mode.1)
        .collect()
}

#[test]
fn reported_modes_rank_by_resolution_then_refresh() {
    let modes = [
        advertised(1920, 1080, 60_000, true),
        advertised(3840, 2160, 60_000, false),
        advertised(1920, 1080, 144_000, false),
    ];
    assert_eq!(
        bounded(&modes, modes[0]),
        vec![modes[1].1, modes[2].1, modes[0].1]
    );
}

#[test]
fn modes_reporting_identical_geometry_collapse_to_one() {
    // Two timings that differ only in a field the protocol never reports
    // would otherwise offer the user the same choice twice.
    let mut twin = advertised(1920, 1080, 60_000, false);
    twin.0 .5 += 1;
    let modes = [advertised(1920, 1080, 60_000, true), twin];
    assert_eq!(bounded(&modes, modes[0]), vec![modes[0].1]);
}

#[test]
fn the_reported_modes_stay_bounded_and_always_restate_the_current_one() {
    let modes = (0..MAX_DISPLAY_MODES + 8)
        .map(|index| advertised(3840, 2160, 240_000 - i32::try_from(index).unwrap(), false))
        .collect::<Vec<_>>();
    let current = advertised(640, 480, 30_000, false);
    let reported = bounded(&modes, current);
    assert_eq!(reported.len(), MAX_DISPLAY_MODES);
    assert!(reported.contains(&current.1));
    assert_eq!(reported[0], modes[0].1, "the highest mode was displaced");
}

#[test]
fn an_unarranged_desktop_lays_its_displays_out_left_to_right() {
    let layout = default_output_layout(&[(1920, 1080), (2560, 1440)]).unwrap();
    assert_eq!(
        layout,
        vec![rect(0, 0, 1920, 1080), rect(1920, 0, 2560, 1440)]
    );
    assert!(default_output_layout(&[(i32::MAX, 1080), (1920, 1080)]).is_err());
}

pub(super) fn stored_display(
    name: &str,
    mode: DisplayMode,
    scale_percent: u32,
) -> DisplayConfiguration {
    DisplayConfiguration {
        adaptive_sync: Default::default(),
        enabled: true,
        orientation: Default::default(),
        mirror_of: None,
        name: name.to_owned(),
        x: 2560,
        y: 120,
        mode,
        scale_percent,
        primary: true,
    }
}

fn arrangement(
    stored: Option<&DisplayConfiguration>,
    advertised: &[DisplayMode],
    discovered: DisplayMode,
) -> StoredArrangement<DisplayMode> {
    stored_display_arrangement(stored, advertised, discovered, |mode| *mode)
}

#[test]
fn a_display_nobody_arranged_starts_where_discovery_puts_it() {
    let discovered = display_mode(3840, 2160, 60_000);
    let fresh = arrangement(None, &[discovered], discovered);
    assert_eq!(fresh.mode, discovered);
    assert_eq!(fresh.scale_percent, UNARRANGED_SCALE_PERCENT);
    assert!(!fresh.primary);
    assert_eq!(fresh.position, None);
}

#[test]
fn an_arranged_display_comes_back_at_the_mode_scale_and_place_it_was_left() {
    let discovered = display_mode(3840, 2160, 60_000);
    let chosen = display_mode(3840, 2160, 144_000);
    let stored = stored_display("card0-DP-1", chosen, 175);
    let restored = arrangement(Some(&stored), &[discovered, chosen], discovered);
    assert_eq!(restored.mode, chosen);
    assert_eq!(restored.scale_percent, 175);
    assert!(restored.primary);
    assert_eq!(restored.position, Some((2560, 120)));
}

#[test]
fn each_remembered_part_of_an_arrangement_falls_back_on_its_own() {
    let discovered = display_mode(1920, 1080, 60_000);
    let gone = display_mode(1920, 1080, 144_000);
    let without_mode = arrangement(
        Some(&stored_display("card0-DP-1", gone, 150)),
        &[discovered],
        discovered,
    );
    assert_eq!(without_mode.mode, discovered);
    assert_eq!(without_mode.scale_percent, 150);
    assert_eq!(without_mode.position, Some((2560, 120)));
    for refused in [MAX_DISPLAY_SCALE_PERCENT + 1, 1, 300] {
        let without_scale = arrangement(
            Some(&stored_display("card0-DP-1", discovered, refused)),
            &[discovered],
            discovered,
        );
        assert_eq!(
            without_scale.scale_percent, UNARRANGED_SCALE_PERCENT,
            "scale {refused} does not fit {discovered:?} and must not be restored"
        );
        assert_eq!(without_scale.position, Some((2560, 120)));
    }
}

#[test]
fn session_directives_map_to_exact_systemctl_verbs() {
    assert_eq!(
        session_directive_verb(SessionDirective::PowerOff),
        Some("poweroff")
    );
    assert_eq!(
        session_directive_verb(SessionDirective::Reboot),
        Some("reboot")
    );
    assert_eq!(
        session_directive_verb(SessionDirective::EndSession),
        None,
        "ending the session is broker-internal and must never touch systemctl"
    );
}

#[test]
fn vt_switch_guard_waits_for_verification_and_failed_switch_restores_rendering() {
    let (model, mut submission) = active_submission();
    let now = VT_SWITCH_VERIFICATION.now();

    let attempt = submission.begin_vt_switch(7, now);
    assert!(
        model.may_submit_frame(),
        "libseat has not delivered pause yet"
    );
    assert!(
        !submission.may_submit(&model),
        "an accepted VT switch must close the pre-pause DRM submission window"
    );
    assert!(
        submission.release_proven(now),
        "a fresh accepted switch is bounded evidence for an expected access loss"
    );
    assert!(
        !submission
            .release_proven(now + VT_SWITCH_VERIFICATION_TIMEOUT + Duration::from_millis(1),),
        "permission-loss evidence must expire even if verification is delayed"
    );
    assert!(
        !submission.may_submit(&model),
        "elapsed time alone must not reopen DRM before the kernel state is verified"
    );
    let epoch = submission.verification_epoch(attempt).unwrap();
    assert_eq!(
        submission.verify_switch(epoch, Some(compositor_vt())),
        VtSwitchVerification::Resume
    );
    assert!(
        submission.may_submit(&model),
        "verification that VT9 remained active must reopen rendering"
    );

    let failed = submission.begin_vt_switch(7, now);
    submission.restore_after_failed_vt_switch(failed);
    assert!(
        submission.may_submit(&model),
        "a rejected VT switch must restore active-session rendering"
    );

    submission.begin_vt_switch(compositor_vt(), now);
    assert!(
        submission.may_submit(&model),
        "requesting the compositor's already-active VT must not freeze it"
    );
}

#[test]
fn accepted_noop_and_rapid_vt_switch_verifications_are_epoch_safe() {
    let now = VT_SWITCH_VERIFICATION.now();
    let mut submission = RenderSubmissionState::default();
    let first = submission.begin_vt_switch(7, now);
    let first_epoch = submission.verification_epoch(first).unwrap();
    assert_eq!(
        submission.verify_switch(first_epoch, Some(compositor_vt())),
        VtSwitchVerification::Resume,
        "an accepted request that never switches must reopen rendering"
    );

    let first = submission.begin_vt_switch(7, now);
    let first_epoch = submission.verification_epoch(first).unwrap();
    let second = submission.begin_vt_switch(compositor_vt(), now + Duration::from_millis(1));
    let second_epoch = submission.verification_epoch(second).unwrap();
    assert_eq!(
        submission.verify_switch(first_epoch, Some(compositor_vt())),
        VtSwitchVerification::Stale,
        "an old timer must not cancel a newer switch guard"
    );
    assert_eq!(
        submission.verify_switch(second_epoch, Some(7)),
        VtSwitchVerification::Released { observed_vt: 7 },
    );
    assert!(submission.release_proven(now + Duration::from_secs(1)));
}

#[test]
fn session_events_supersede_local_switch_timers_transactionally() {
    let now = VT_SWITCH_VERIFICATION.now();
    let (model, mut submission) = active_submission();
    let attempt = submission.begin_vt_switch(7, now);
    let epoch = submission.verification_epoch(attempt).unwrap();

    submission.mark_session_inactive();
    assert_eq!(
        submission.verify_switch(epoch, Some(compositor_vt())),
        VtSwitchVerification::Stale,
        "a late local timer must not reopen a session libseat has paused"
    );
    assert!(!submission.may_submit(&model));

    assert!(submission.complete_session_activation(Some(compositor_vt())));
    assert!(submission.may_submit(&model));
}

#[test]
fn strong_release_proofs_survive_local_requests_and_failed_switches() {
    let now = VT_SWITCH_VERIFICATION.now();
    let mut submission = RenderSubmissionState::default();
    submission.mark_session_inactive();

    let failed = submission.begin_vt_switch(7, now);
    assert_eq!(
        submission.block,
        Some(RenderSubmissionBlock::SessionInactive),
        "a local request must not weaken a processed libseat pause"
    );
    assert_eq!(submission.verification_epoch(failed), None);
    submission.restore_after_failed_vt_switch(failed);
    assert_eq!(
        submission.block,
        Some(RenderSubmissionBlock::SessionInactive),
        "restoring a failed request must retain the exact strong predecessor"
    );

    let accepted = submission.begin_vt_switch(compositor_vt(), now);
    assert_eq!(submission.verification_epoch(accepted), None);
    assert_eq!(
        submission.block,
        Some(RenderSubmissionBlock::SessionInactive),
        "an accepted request for VT9 is not proof that activation completed"
    );

    assert!(!submission.complete_session_activation(Some(7)));
    assert_eq!(
        submission.block,
        Some(RenderSubmissionBlock::KernelInactive { vt: 7 })
    );
    submission.begin_vt_switch(compositor_vt(), now);
    assert_eq!(
        submission.block,
        Some(RenderSubmissionBlock::KernelInactive { vt: 7 }),
        "local input cannot supersede a kernel-confirmed foreign VT"
    );
    assert!(submission.release_proven(now + Duration::from_secs(60)));
    assert!(submission.complete_session_activation(Some(compositor_vt())));
    assert_eq!(submission.block, None);
}

#[test]
fn failed_request_and_unreadable_verification_cannot_reopen_rendering() {
    let now = VT_SWITCH_VERIFICATION.now();
    let (model, mut submission) = active_submission();

    let stale_restore = submission.begin_vt_switch(7, now);
    submission.mark_session_inactive();
    submission.restore_after_failed_vt_switch(stale_restore);
    assert_eq!(
        submission.block,
        Some(RenderSubmissionBlock::SessionInactive),
        "a failed change_vt must not restore active state over a newer pause event"
    );
    assert!(submission.complete_session_activation(Some(compositor_vt())));

    let request = submission.begin_vt_switch(7, now);
    let epoch = submission.verification_epoch(request).unwrap();
    assert_eq!(
        submission.verify_switch(epoch, None),
        VtSwitchVerification::Unverified
    );
    assert_eq!(
        submission.block,
        Some(RenderSubmissionBlock::KernelStateUnknown)
    );
    assert!(submission.release_proven(now + Duration::from_secs(60)));
    assert!(
        !submission.may_submit(&model),
        "an unreadable active-VT observation must fail closed beyond the local deadline"
    );

    let queued = submission.begin_vt_switch(compositor_vt(), now);
    assert_eq!(submission.verification_epoch(queued), None);
    assert_eq!(
        submission.block,
        Some(RenderSubmissionBlock::KernelStateUnknown),
        "a later local request must not weaken the fail-closed observation"
    );
    assert!(!submission.complete_session_activation(None));
    assert!(submission.complete_session_activation(Some(compositor_vt())));
    assert!(submission.may_submit(&model));
}

#[test]
fn permission_loss_is_recoverable_only_during_a_proven_vt_release() {
    let permission_denied =
        anyhow::Error::new(io::Error::from(io::ErrorKind::PermissionDenied)).context("queue frame");
    let other_error =
        anyhow::Error::new(io::Error::from(io::ErrorKind::InvalidInput)).context("queue frame");

    assert!(is_expected_vt_release_access_loss(
        contains_permission_denied(&permission_denied),
        true,
        Some(compositor_vt()),
    ));
    assert!(is_expected_vt_release_access_loss(
        contains_permission_denied(&permission_denied),
        false,
        Some(7),
    ));
    assert!(
        !is_expected_vt_release_access_loss(
            contains_permission_denied(&permission_denied),
            false,
            Some(compositor_vt()),
        ),
        "permission failure while VT9 is active must remain fatal"
    );
    assert!(!is_expected_vt_release_access_loss(
        contains_permission_denied(&permission_denied),
        false,
        None,
    ));
    assert!(!is_expected_vt_release_access_loss(
        contains_permission_denied(&other_error),
        true,
        Some(7),
    ));
    assert_eq!(parse_active_vt("tty7\n"), Some(7));
    assert_eq!(parse_active_vt("not-a-vt"), None);
}

#[test]
fn an_access_loss_nothing_explains_closes_rendering_and_waits_to_be_judged() {
    let now = VT_SWITCH_VERIFICATION.now();
    let (model, mut submission) = active_submission();
    assert!(submission.may_submit(&model));

    let epoch = submission
        .begin_unproven_access_loss()
        .expect("a session that believed it owned VT9 opens its own verification");
    assert!(
        !submission.may_submit(&model),
        "a revocation nothing explains must close submission at once"
    );
    assert!(
        submission.release_proven(now + Duration::from_secs(60)),
        "every later error from the same revocation belongs to the one verification"
    );
    assert_eq!(
        submission.begin_unproven_access_loss(),
        None,
        "a loss already being judged must not open a second verification"
    );

    let request = submission.begin_vt_switch(compositor_vt(), now);
    assert_eq!(submission.verification_epoch(request), None);
    assert_eq!(
        submission.block,
        Some(RenderSubmissionBlock::UnprovenAccessLoss { epoch }),
        "a local request can neither disprove the loss nor strand its verification"
    );

    assert_eq!(
        submission.verify_unproven_access_loss(epoch, Some(7)),
        AccessLossVerification::Released { observed_vt: 7 }
    );
    assert_eq!(
        submission.block,
        Some(RenderSubmissionBlock::KernelInactive { vt: 7 })
    );
    assert!(submission.complete_session_activation(Some(compositor_vt())));
    assert!(submission.may_submit(&model));
}

#[test]
fn a_pause_and_activation_explain_the_access_loss_that_waited_for_them() {
    let (model, mut submission) = active_submission();
    let epoch = submission.begin_unproven_access_loss().unwrap();

    submission.mark_session_inactive();
    assert!(submission.complete_session_activation(Some(compositor_vt())));
    assert_eq!(
        submission.verify_unproven_access_loss(epoch, Some(compositor_vt())),
        AccessLossVerification::Superseded,
        "an externally started round trip that paused and reactivated explains the loss"
    );
    assert!(
        submission.may_submit(&model),
        "a superseded verification must not reclose a session libseat has activated"
    );
}

#[test]
fn an_access_loss_no_vt_release_ever_followed_stays_fatal() {
    let mut submission = RenderSubmissionState::default();
    let epoch = submission.begin_unproven_access_loss().unwrap();
    assert_eq!(
        submission.verify_unproven_access_loss(epoch, Some(compositor_vt())),
        AccessLossVerification::Unexplained,
        "access lost while VT9 never moved and libseat never paused is the fatal one"
    );
    assert_eq!(
        submission.block,
        Some(RenderSubmissionBlock::UnprovenAccessLoss { epoch }),
        "the fatal answer leaves rendering closed rather than reopening it"
    );

    let mut submission = RenderSubmissionState::default();
    let unreadable = submission.begin_unproven_access_loss().unwrap();
    assert_eq!(
        submission.verify_unproven_access_loss(unreadable, None),
        AccessLossVerification::Unverified
    );
    assert_eq!(
        submission.block,
        Some(RenderSubmissionBlock::KernelStateUnknown),
        "an unreadable active VT proves nothing and must fail closed"
    );

    assert!(submission.complete_session_activation(Some(compositor_vt())));
    let current = submission.begin_unproven_access_loss().unwrap();
    assert_eq!(
        submission.verify_unproven_access_loss(unreadable, Some(compositor_vt())),
        AccessLossVerification::Superseded,
        "a verification left over from an earlier loss must not end the session"
    );
    assert_eq!(
        submission.block,
        Some(RenderSubmissionBlock::UnprovenAccessLoss { epoch: current })
    );
}

#[test]
fn a_flip_abandoned_by_a_vt_switch_does_not_freeze_its_output() {
    let mut flip = FlipState::new();
    flip.rendered(true);
    assert!(
        !flip.may_render(),
        "a queued flip owns its output until the vblank arrives"
    );

    assert!(
        flip.session_released(),
        "releasing the VT has to report the flip it abandons"
    );

    assert!(
        flip.may_render(),
        "an output must draw again after reactivation even when the vblank of its last flip was lost with the VT"
    );
}

#[test]
fn abandoning_a_flip_consumes_the_pending_frame_and_clears_both_error_paths() {
    let mut flip = FlipState::new();
    flip.rendered(true);
    let mut consumed = 0;
    assert_eq!(
        abandon_in_flight_frame(&mut flip, || {
            consumed += 1;
            Ok::<_, ()>(())
        }),
        Ok(true)
    );
    assert_eq!(consumed, 1, "an in-flight flip must consume pending_frame");
    assert!(flip.may_render(), "the released output must be redamaged");

    flip.rendered(true);
    assert_eq!(
        abandon_in_flight_frame(&mut flip, || Err::<(), _>("release failed")),
        Err("release failed")
    );
    assert!(
        flip.may_render(),
        "a Smithay release error must not leave FlipState waiting forever"
    );

    assert_eq!(
        abandon_in_flight_frame(&mut flip, || -> Result<(), ()> {
            panic!("an idle output has no pending_frame to consume")
        }),
        Ok(false)
    );
}

#[test]
fn a_frame_without_damage_leaves_its_output_free_to_draw() {
    let mut flip = FlipState::new();
    flip.rendered(false);
    assert!(
        !flip.may_render(),
        "an undamaged output has nothing to draw"
    );

    flip.damaged();
    assert!(
        flip.may_render(),
        "damage after an empty frame must be drawn without waiting for a vblank that was never queued"
    );
}

#[test]
fn a_frame_without_damage_asks_for_the_callbacks_its_missing_vblank_owes() {
    let mut flip = FlipState::new();
    flip.rendered(false);
    let claim = flip
        .claim_idle_frame_callbacks()
        .expect("a frame that queues nothing has to release its clients' callbacks itself");

    flip.damaged();
    flip.rendered(false);
    assert!(
        flip.claim_idle_frame_callbacks().is_none(),
        "the wake-up already on its way answers every later empty frame too"
    );

    assert!(flip.release_idle_frame_callbacks(claim));
    flip.damaged();
    flip.rendered(false);
    assert!(
        flip.claim_idle_frame_callbacks().is_some(),
        "an empty frame after that wake-up arrived has nothing left to answer it"
    );
}

#[test]
fn a_flip_invalidates_its_old_idle_timer_without_touching_a_new_one() {
    let mut flip = FlipState::new();
    flip.rendered(false);
    let old = flip.claim_idle_frame_callbacks().unwrap();

    // The flip supplies the old callback and logically cancels its timer.
    flip.damaged();
    flip.rendered(true);
    assert!(flip.flip_completed());

    // A later empty frame needs a timer of its own. The still-queued old
    // timer may arrive after this claim exists, but cannot clear or drain
    // it because the generations differ.
    flip.damaged();
    flip.rendered(false);
    let new = flip.claim_idle_frame_callbacks().unwrap();
    assert_ne!(old, new);
    assert!(!flip.release_idle_frame_callbacks(old));
    assert!(flip.claim_idle_frame_callbacks().is_none());
    assert!(flip.release_idle_frame_callbacks(new));
}

#[test]
fn presentation_feedback_never_relabels_realtime_as_the_monotonic_clock() {
    let fallback = SmithayTime::<Monotonic>::from(Duration::from_secs(41));
    let monotonic = smithay::backend::drm::DrmEventMetadata {
        time: smithay::backend::drm::DrmEventTime::Monotonic(Duration::from_secs(17)),
        sequence: 23,
    };
    let (time, sequence, flags) = presentation_event(Some(monotonic), fallback, 23);
    assert_eq!(Duration::from(time), Duration::from_secs(17));
    assert_eq!(sequence, 23);
    assert!(flags.contains(wp_presentation_feedback::Kind::Vsync));
    assert!(flags.contains(wp_presentation_feedback::Kind::HwCompletion));
    assert!(flags.contains(wp_presentation_feedback::Kind::HwClock));

    let realtime = smithay::backend::drm::DrmEventMetadata {
        time: smithay::backend::drm::DrmEventTime::Realtime(UNIX_EPOCH + Duration::from_secs(17)),
        sequence: 24,
    };
    let (time, sequence, flags) = presentation_event(Some(realtime), fallback, 24);
    assert_eq!(time, fallback);
    assert_eq!(sequence, 24);
    assert!(flags.contains(wp_presentation_feedback::Kind::Vsync));
    assert!(flags.contains(wp_presentation_feedback::Kind::HwCompletion));
    assert!(!flags.contains(wp_presentation_feedback::Kind::HwClock));
}

#[test]
fn presentation_sequence_extends_the_drm_counter_across_wrap() {
    let mut sequence = PresentationSequence::default();
    assert_eq!(sequence.extend(Some(u32::MAX - 1)), u64::from(u32::MAX) - 1);
    assert_eq!(sequence.extend(Some(u32::MAX)), u64::from(u32::MAX));
    assert_eq!(sequence.extend(Some(0)), 1_u64 << u32::BITS);
    assert_eq!(sequence.extend(Some(7)), (1_u64 << u32::BITS) + 7);
}

#[test]
fn presentation_sequence_advances_when_the_backend_omits_metadata() {
    let mut sequence = PresentationSequence::default();
    assert_eq!(sequence.extend(None), 0);
    assert_eq!(sequence.extend(None), 1);
    assert_eq!(sequence.extend(None), 2);
}

#[test]
fn presentation_sequence_advances_when_the_backend_repeats_metadata() {
    let mut sequence = PresentationSequence::default();
    assert_eq!(sequence.extend(Some(0)), 0);
    assert_eq!(sequence.extend(Some(0)), 1);
    assert_eq!(sequence.extend(Some(0)), 2);
}
/// A counter that restarts is not a counter that wrapped nearly all the way
/// round, and the frame number a client reads must not leap four billion
/// frames because a mode change reset the hardware. One flip, one tick.
#[test]
fn presentation_sequence_advances_by_one_when_the_counter_restarts() {
    let mut sequence = PresentationSequence::default();
    assert_eq!(sequence.extend(Some(900)), 900);
    assert_eq!(sequence.extend(Some(901)), 901);
    assert_eq!(sequence.extend(Some(0)), 902);
    assert_eq!(sequence.extend(Some(1)), 903);
}

/// The one reading of the raw counter both the frame number and the cadence
/// are built on. What the counter did is one question with one answer; the two
/// readers may only differ in what they are allowed to do with it.
#[test]
fn the_raw_counter_is_read_once_for_every_reader() {
    assert_eq!(raw_vblank_advance(10, 11), RawVblankAdvance::Forward(1));
    assert_eq!(raw_vblank_advance(10, 14), RawVblankAdvance::Forward(4));
    assert_eq!(
        raw_vblank_advance(u32::MAX, 0),
        RawVblankAdvance::Forward(1)
    );
    assert_eq!(
        raw_vblank_advance(u32::MAX - 1, 1),
        RawVblankAdvance::Forward(3)
    );
    assert_eq!(raw_vblank_advance(10, 10), RawVblankAdvance::Repeated);
    assert_eq!(raw_vblank_advance(10, 9), RawVblankAdvance::Restarted);
    // The boundary between the largest wrap anything could take five months
    // to reach and a counter that plainly went backwards.
    assert_eq!(
        raw_vblank_advance(0, i32::MAX as u32),
        RawVblankAdvance::Forward(i32::MAX as u32)
    );
    assert_eq!(
        raw_vblank_advance(0, i32::MAX as u32 + 1),
        RawVblankAdvance::Restarted
    );
}

/// One 60 Hz refresh, which every reading below is stated in whole multiples
/// of so the counter and the clock can be made to agree or disagree exactly.
const TEST_REFRESH: Duration = Duration::from_micros(16_666);

fn flip(sequence: u32, refreshes: u64, since: &mut Duration) -> VblankReading {
    *since += TEST_REFRESH * u32::try_from(refreshes).unwrap();
    VblankReading {
        sequence: Some(sequence),
        completed: Some(*since),
        handled: *since,
        refresh: TEST_REFRESH,
    }
}

/// Advances through COUNTER_CHECK_INTERVALS intervals of 2 refreshes each so a per-flip counter
/// clamped to 1 fails verification rather than passing.
fn prove_the_counter_counts_refreshes(cadence: &mut FlipCadence) -> (u32, Duration) {
    let mut clock = Duration::ZERO;
    let mut sequence = 0_u32;
    for _ in 0..=COUNTER_CHECK_INTERVALS {
        sequence += 2;
        cadence.presented(flip(sequence, 2, &mut clock), false);
    }
    (sequence, clock)
}

#[test]
fn flip_cadence_counts_refreshes_and_blames_only_the_ones_with_a_frame_waiting() {
    let mut cadence = FlipCadence::default();
    let (mut sequence, mut clock) = prove_the_counter_counts_refreshes(&mut cadence);

    sequence += 1;
    let one = cadence
        .presented(flip(sequence, 1, &mut clock), true)
        .unwrap();
    assert_eq!(one.periods, Some(1));
    assert_eq!(one.missed, 0);

    // Damage was waiting when the previous frame completed, so every refresh
    // until this one arrived is one the desktop had a frame for.
    sequence += 4;
    let four = cadence
        .presented(flip(sequence, 4, &mut clock), false)
        .unwrap();
    assert_eq!(four.periods, Some(4));
    assert_eq!(four.missed, 3);
    assert_eq!(four.elapsed, TEST_REFRESH * 4);
    assert!(four.awaited);

    sequence += 295;
    let idle = cadence
        .presented(flip(sequence, 295, &mut clock), false)
        .unwrap();
    assert_eq!(idle.periods, Some(295));
    assert_eq!(idle.missed, 0);
    assert!(!idle.awaited);
}

#[test]
fn flip_cadence_reads_the_wrapping_counter_and_stops_at_a_reset() {
    let mut cadence = FlipCadence::default();
    let mut clock = Duration::ZERO;
    // Prove the counter out on values that walk up to the wrap, so the verdict
    // under test is the one a display actually carries into it. One call more
    // than the window, because the first closes no interval.
    for step in (0..=COUNTER_CHECK_INTERVALS).rev() {
        let sequence = (u32::MAX - 1).wrapping_sub(u32::try_from(step * 2).unwrap());
        cadence.presented(flip(sequence, 2, &mut clock), false);
    }

    let wrapped = cadence
        .presented(flip(u32::MAX, 1, &mut clock), false)
        .unwrap();
    assert_eq!(wrapped.periods, Some(1));
    let across = cadence.presented(flip(1, 2, &mut clock), false).unwrap();
    assert_eq!(across.periods, Some(2));

    // A counter that went backwards is a reset, not a gap of four billion
    // refreshes. It costs the one interval that straddles it and nothing
    // after, and the clock keeps running across it.
    let reset = cadence.presented(flip(0, 3, &mut clock), false).unwrap();
    assert_eq!(reset.periods, None);
    assert_eq!(reset.missed, 0);
    assert_eq!(reset.elapsed, TEST_REFRESH * 3);
    let rebased = cadence.presented(flip(1, 1, &mut clock), false).unwrap();
    assert_eq!(rebased.periods, Some(1));

    let untold = cadence
        .presented(
            VblankReading {
                sequence: None,
                completed: None,
                handled: clock + TEST_REFRESH,
                refresh: TEST_REFRESH,
            },
            false,
        )
        .unwrap();
    assert_eq!(untold.periods, None);
    assert_eq!(untold.elapsed, TEST_REFRESH);
}

/// Losing the session loses the vblank of the flip in flight, so the next one
/// must not be measured across refreshes this display did not own.
#[test]
fn flip_cadence_stops_counting_across_an_interrupted_session() {
    let mut cadence = FlipCadence::default();
    let (mut sequence, mut clock) = prove_the_counter_counts_refreshes(&mut cadence);
    cadence.interrupted();

    sequence += 1;
    assert!(cadence
        .presented(flip(sequence, 1, &mut clock), true)
        .is_none());
    sequence += 1;
    let resumed = cadence
        .presented(flip(sequence, 1, &mut clock), true)
        .unwrap();
    assert_eq!(resumed.periods, Some(1));
    assert_eq!(resumed.missed, 0);
}

/// Guards against drivers/hosts whose vblank counter ticks once per flip instead of per refresh,
/// which otherwise falsely report zero skipped refreshes; the clock check detects and suppresses
/// such counters.
#[test]
fn flip_cadence_publishes_nothing_for_a_counter_that_ticks_once_per_flip() {
    let mut cadence = FlipCadence::default();
    let mut clock = Duration::ZERO;
    let mut sequence = 0_u32;
    let mut published = 0_u64;
    let mut measured = 0_u64;
    assert!(cadence
        .presented(flip(sequence, 8, &mut clock), true)
        .is_none());
    for _ in 0..COUNTER_CHECK_INTERVALS * 4 {
        sequence += 1;
        let interval = cadence
            .presented(flip(sequence, 8, &mut clock), true)
            .unwrap();
        measured += 1;
        if interval.periods.is_some() {
            published += 1;
        }
        // Whatever it decides about the counter, the clock still says how long
        // this display showed the same picture.
        assert_eq!(interval.elapsed, TEST_REFRESH * 8);
        assert!(interval.awaited);
    }
    assert!(measured > COUNTER_CHECK_INTERVALS * 3);
    // Nothing before the counter had earned it, and nothing after it failed.
    assert_eq!(
        published, 0,
        "a counter that accounts for an eighth of the refreshes that passed \
         published {published} cadence intervals"
    );
    for _ in 0..COUNTER_CHECK_INTERVALS {
        sequence += 1;
        assert_eq!(
            cadence
                .presented(flip(sequence, 8, &mut clock), true)
                .unwrap()
                .periods,
            None
        );
    }
}

/// The counter check is bidirectional: a counter running ahead of actual refreshes would fabricate
/// fake missed frames and must also be suppressed.
#[test]
fn flip_cadence_publishes_nothing_for_a_counter_that_runs_ahead_of_the_refreshes() {
    let mut cadence = FlipCadence::default();
    let mut clock = Duration::ZERO;
    let mut sequence = 0_u32;
    for _ in 0..=COUNTER_CHECK_INTERVALS * 2 {
        sequence += 20;
        cadence.presented(flip(sequence, 1, &mut clock), false);
    }
    sequence += 20;
    assert_eq!(
        cadence
            .presented(flip(sequence, 1, &mut clock), false)
            .unwrap()
            .periods,
        None
    );
}

/// Two page flips cannot finish on one vblank, so a repeated counter immediately disqualifies
/// cadence measurement while PresentationSequence synthesizes a monotonic tick.
#[test]
fn flip_cadence_publishes_nothing_for_a_counter_that_repeats_a_value() {
    let mut cadence = FlipCadence::default();
    let mut sequence = PresentationSequence::default();
    let mut clock = Duration::ZERO;
    assert!(cadence.presented(flip(7, 1, &mut clock), false).is_none());
    assert_eq!(sequence.extend(Some(7)), 7);

    for tick in 1..=4_u64 {
        let interval = cadence.presented(flip(7, 3, &mut clock), true).unwrap();
        assert_eq!(
            interval.periods, None,
            "a repeated counter cannot say how many refreshes passed"
        );
        assert_eq!(interval.missed, 0);
        assert_eq!(interval.elapsed, TEST_REFRESH * 3);
        assert_eq!(sequence.extend(Some(7)), 7 + tick);
    }

    // And it stays settled: a counter that has repeated once is not asked to
    // prove itself again by a run of intervals that happen to agree.
    let mut walking = 7_u32;
    for _ in 0..=COUNTER_CHECK_INTERVALS * 2 {
        walking += 1;
        assert_eq!(
            cadence
                .presented(flip(walking, 1, &mut clock), false)
                .unwrap()
                .periods,
            None
        );
    }
}

/// A display presenting on every refresh is the one case where a per-flip
/// counter and a per-refresh counter give the same answer, and both are right.
/// The check must not withhold a cadence from a desktop that is keeping up.
#[test]
fn flip_cadence_publishes_a_display_that_never_skips_a_refresh() {
    let mut cadence = FlipCadence::default();
    let mut clock = Duration::ZERO;
    let mut sequence = 0_u32;
    for _ in 0..=COUNTER_CHECK_INTERVALS {
        sequence += 1;
        cadence.presented(flip(sequence, 1, &mut clock), false);
    }
    sequence += 1;
    assert_eq!(
        cadence
            .presented(flip(sequence, 1, &mut clock), false)
            .unwrap()
            .periods,
        Some(1)
    );
}

/// A verdict is taken on the intervals just measured rather than on the
/// session's whole history, so a counter that was indistinguishable from a
/// working one while the display kept up is caught the moment it stops.
#[test]
fn flip_cadence_stops_publishing_when_a_flattered_counter_falls_behind() {
    let mut cadence = FlipCadence::default();
    let mut clock = Duration::ZERO;
    let mut sequence = 0_u32;
    for _ in 0..COUNTER_CHECK_INTERVALS * 8 {
        sequence += 1;
        cadence.presented(flip(sequence, 1, &mut clock), false);
    }
    sequence += 1;
    assert_eq!(
        cadence
            .presented(flip(sequence, 1, &mut clock), false)
            .unwrap()
            .periods,
        Some(1)
    );
    for _ in 0..COUNTER_CHECK_INTERVALS * 2 {
        sequence += 1;
        cadence.presented(flip(sequence, 6, &mut clock), true);
    }
    sequence += 1;
    assert_eq!(
        cadence
            .presented(flip(sequence, 6, &mut clock), true)
            .unwrap()
            .periods,
        None,
        "an hour of agreement must not outvote what the counter is doing now"
    );
}

/// Counter validation uses kernel vblank timestamps rather than userspace handling times so a
/// stalled broker does not falsely disqualify a working counter while still recording the stall.
#[test]
fn flip_cadence_keeps_a_working_counter_through_a_stalled_broker() {
    let mut cadence = FlipCadence::default();
    let mut vblank = Duration::ZERO;
    let mut sequence = 0_u32;
    let mut last = None;
    for turn in 0..=COUNTER_CHECK_INTERVALS {
        sequence += 3;
        vblank += TEST_REFRESH * 3;
        last = cadence.presented(
            VblankReading {
                sequence: Some(sequence),
                completed: Some(vblank),
                handled: vblank + Duration::from_millis(400 * (turn + 1)),
                refresh: TEST_REFRESH,
            },
            true,
        );
    }
    let interval = last.expect("a measured interval");
    assert_eq!(
        interval.periods,
        Some(3),
        "a counter checked against the kernel's stamps cannot be failed by load"
    );
    assert!(
        interval.elapsed > TEST_REFRESH * 3,
        "the broker's own lateness belongs in the wait, not hidden by it"
    );
    assert!(interval.awaited);
}

#[test]
fn flip_cadence_publishes_nothing_without_a_refresh_period_to_check_against() {
    let mut cadence = FlipCadence::default();
    let mut sequence = 0_u32;
    let mut clock = Duration::ZERO;
    for _ in 0..=COUNTER_CHECK_INTERVALS * 2 {
        sequence += 1;
        clock += TEST_REFRESH;
        let interval = cadence.presented(
            VblankReading {
                sequence: Some(sequence),
                completed: Some(clock),
                handled: clock,
                refresh: Duration::ZERO,
            },
            false,
        );
        if let Some(interval) = interval {
            assert_eq!(interval.periods, None);
            assert_eq!(interval.elapsed, TEST_REFRESH);
        }
    }
}

/// A missing kernel vblank timestamp leaves the counter unchecked and unpublished; the broker's own
/// clock cannot substitute because broker stalls shift it.
#[test]
fn flip_cadence_publishes_nothing_when_the_kernel_stamps_no_vblank() {
    let mut cadence = FlipCadence::default();
    let mut sequence = 0_u32;
    let mut clock = Duration::ZERO;
    for _ in 0..=COUNTER_CHECK_INTERVALS * 2 {
        sequence += 1;
        clock += TEST_REFRESH;
        if let Some(interval) = cadence.presented(
            VblankReading {
                sequence: Some(sequence),
                completed: None,
                handled: clock,
                refresh: TEST_REFRESH,
            },
            false,
        ) {
            assert_eq!(interval.periods, None);
        }
    }
}

#[test]
fn explicit_sync_fallback_workers_are_strictly_bounded() {
    let active = Arc::new(AtomicUsize::new(0));
    let permits = (0..MAX_EXPLICIT_SYNC_FALLBACK_WORKERS)
        .map(|_| ExplicitSyncFallbackPermit::reserve(&active).unwrap())
        .collect::<Vec<_>>();
    assert!(ExplicitSyncFallbackPermit::reserve(&active).is_none());
    drop(permits);
    assert_eq!(active.load(Ordering::Acquire), 0);
    assert!(ExplicitSyncFallbackPermit::reserve(&active).is_some());
}

#[test]
fn explicit_sync_fallback_blocker_releases_only_after_the_worker_signal() {
    let released = Arc::new(AtomicBool::new(false));
    let blocker = ExplicitSyncFallbackBlocker {
        released: Arc::clone(&released),
    };
    assert!(matches!(blocker.state(), BlockerState::Pending));
    released.store(true, Ordering::Release);
    assert!(matches!(blocker.state(), BlockerState::Released));
}

#[test]
fn an_unsignalled_explicit_acquire_worker_exits_on_withdrawal_after_finite_kernel_waits() {
    seeddesk_test_seal::seal_test!();
    use super::wayland_core::{wait_explicit_acquire_on, EXPLICIT_ACQUIRE_WITHDRAWAL_INTERVAL};
    let _guard = seeddesk_test_seal::hang_guard::StallGuard::start(
        "explicit acquire withdrawal",
        Duration::from_secs(120),
    );
    let valid = Arc::new(AtomicBool::new(true));
    let (entered, waiting) = std::sync::mpsc::channel();
    let (resume, kernel_result) = std::sync::mpsc::channel();
    let (finished, exit) = std::sync::mpsc::channel();
    std::thread::scope(|scope| {
        let worker_valid = Arc::clone(&valid);
        let worker = scope.spawn(move || {
            // The kernel double never signals this point. Advancing its clock
            // by whole days also proves there is no overall frame deadline.
            let mut now = Duration::ZERO;
            let result = wait_explicit_acquire_on(
                || {
                    now += Duration::from_secs(86_400);
                    now
                },
                || worker_valid.load(Ordering::Acquire),
                |deadline| {
                    entered.send(deadline).unwrap();
                    kernel_result.recv().unwrap()
                },
            );
            finished.send(result.map_err(|error| error.kind())).unwrap();
        });
        for (day, error) in [
            io::Error::from_raw_os_error(libc::ETIME),
            io::Error::from_raw_os_error(libc::ETIMEDOUT),
            io::Error::from_raw_os_error(libc::EINTR),
        ]
        .into_iter()
        .enumerate()
        {
            let expected = Duration::from_secs((day as u64 + 1) * 86_400)
                + EXPLICIT_ACQUIRE_WITHDRAWAL_INTERVAL;
            assert_eq!(waiting.recv().unwrap(), expected.as_nanos() as i64);
            resume.send(Err(error)).unwrap();
        }
        waiting.recv().unwrap();
        // A withdrawal ends the next completed individual wait, even though
        // this point has never been signalled. Wait for the exit event, never
        // a guessed sleep; the central guard owns stalled-thread cleanup.
        valid.store(false, Ordering::Release);
        resume
            .send(Err(io::Error::from_raw_os_error(libc::ETIME)))
            .unwrap();
        assert_eq!(exit.recv().unwrap(), Err(io::ErrorKind::InvalidInput));
        worker.join().unwrap();
    });

    let mut waits = 0;
    assert!(wait_explicit_acquire_on(
        || Duration::ZERO,
        || true,
        |_| {
            waits += 1;
            if waits == 1 {
                Err(io::Error::from_raw_os_error(libc::ETIMEDOUT))
            } else {
                Ok(())
            }
        },
    )
    .is_ok());
    assert_eq!(waits, 2, "a valid point can still complete after a timeout");
}

#[test]
fn releasing_an_idle_session_reports_no_abandoned_flip() {
    let mut flip = FlipState::new();
    flip.rendered(true);
    flip.flip_completed();

    assert!(
        !flip.session_released(),
        "an output with no flip in flight abandons nothing"
    );
    assert!(flip.may_render(), "a reactivated output is always redrawn");
}

#[test]
fn broker_shortcuts_keep_reload_and_vt_switching_out_of_generations() {
    let none = ModifiersState::default();
    let logo = ModifiersState {
        logo: true,
        ..ModifiersState::default()
    };
    let ctrl_alt = ModifiersState {
        ctrl: true,
        alt: true,
        ..ModifiersState::default()
    };
    assert_eq!(
        broker_keyboard_action(&none, 17 + 8, KeyState::Pressed),
        None
    );
    assert_eq!(
        broker_keyboard_action(&logo, 17 + 8, KeyState::Pressed),
        Some(KeyboardAction::ArmReload)
    );
    assert_eq!(
        broker_keyboard_action(&logo, 16 + 8, KeyState::Pressed),
        None
    );
    assert_eq!(
        broker_keyboard_action(&logo, 17 + 8, KeyState::Released),
        None
    );
    assert_eq!(
        broker_keyboard_action(&ctrl_alt, 65 + 8, KeyState::Pressed),
        Some(KeyboardAction::SwitchVt(7))
    );
    assert_eq!(
        broker_keyboard_action(&ctrl_alt, 67 + 8, KeyState::Pressed),
        Some(KeyboardAction::SwitchVt(9))
    );
    // Print is an ordinary key as far as the broker is concerned. What it
    // does — copying a screen — is the generation's decision, reached
    // through the same shortcut round trip every other key takes.
    for modifiers in [&none, &logo, &ctrl_alt] {
        assert_eq!(
            broker_keyboard_action(modifiers, 99 + 8, KeyState::Pressed),
            None
        );
    }
}

#[test]
fn generation_rectangles_must_fit_one_real_output() {
    let outputs = [rect(100, 0, 800, 600)];
    assert!(valid_generation_rectangle(outputs[0], &outputs));
    assert!(!valid_generation_rectangle(
        Rect { x: 0, ..outputs[0] },
        &outputs
    ));
}

#[test]
fn monitor_modes_prioritize_refresh_at_each_preferred_resolution() {
    let ultrawide = [
        ((3440, 1440), 60_000, true, 1, "uw60"),
        ((3440, 1440), 144_000, false, 2, "uw144"),
        ((1920, 1080), 240_000, false, 3, "low-resolution-240"),
    ];
    let full_hd = [
        ((1920, 1080), 60_000, true, 4, "1080p60"),
        ((1920, 1080), 165_000, false, 5, "1080p165"),
        ((1280, 720), 240_000, false, 6, "720p240"),
    ];

    assert_eq!(select_test_mode(&ultrawide).unwrap().4, "uw144");
    assert_eq!(select_test_mode(&full_hd).unwrap().4, "1080p165");
}

#[test]
fn largest_resolution_is_used_when_no_mode_is_preferred() {
    let candidates = [
        ((1920, 1080), 240_000, false, 1, "1080p240"),
        ((3840, 2160), 60_000, false, 2, "4k60"),
    ];
    assert_eq!(select_test_mode(&candidates).unwrap().4, "4k60");
}

type TestMode<'a> = ((u16, u16), i32, bool, u32, &'a str);

fn select_test_mode<'a>(modes: &[TestMode<'a>]) -> Option<TestMode<'a>> {
    select_ranked_mode(
        modes,
        |mode| {
            let (width, height) = mode.0;
            (u32::from(width) * u32::from(height), width, height)
        },
        |mode| mode.2,
        |mode| (mode.1, mode.2, mode.3),
    )
}

#[test]
fn output_union_includes_offsets() {
    let bounds = output_bounds(&[rect(0, 0, 100, 80), rect(100, 20, 50, 100)]).unwrap();
    assert_eq!(bounds, rect(0, 0, 150, 120));
}

fn three_outputs() -> [Rect; 3] {
    [
        rect(0, 0, 1920, 1080),
        rect(1920, 0, 3440, 1440),
        rect(5360, 0, 3840, 2160),
    ]
}

fn redrawn(request: &RedrawRequest, outputs: [Rect; 3]) -> Vec<bool> {
    outputs
        .iter()
        .map(|output| match request {
            RedrawRequest::Nothing => false,
            RedrawRequest::Everything => true,
            RedrawRequest::Regions(regions) => regions
                .iter()
                .any(|damage| rectangles_intersect(*damage, *output)),
        })
        .collect()
}

#[test]
fn a_client_repaint_redraws_only_the_outputs_its_window_stands_on() {
    let outputs = three_outputs();
    let mut request = RedrawRequest::default();
    assert_eq!(redrawn(&request, outputs), [false, false, false]);
    request.region(rect(2000, 100, 800, 600));
    assert_eq!(redrawn(&request, outputs), [false, true, false]);
    request.region(rect(2000, 100, 800, 600));
    assert_eq!(
        request,
        RedrawRequest::Regions(vec![rect(2000, 100, 800, 600)])
    );
    request.region(rect(5000, 100, 800, 600));
    assert_eq!(redrawn(&request, outputs), [false, true, true]);
}

#[test]
fn a_change_the_broker_cannot_localize_still_redraws_everything() {
    let outputs = three_outputs();
    let mut request = RedrawRequest::default();
    request.region(rect(2000, 100, 800, 600));
    request.everything();
    assert_eq!(redrawn(&request, outputs), [true, true, true]);
    // Everything outranks any rectangle that arrives after it, so a
    // localized commit can never narrow a redraw someone else widened.
    request.region(rect(2000, 100, 800, 600));
    assert_eq!(request, RedrawRequest::Everything);
}

#[test]
fn more_damage_rectangles_than_the_bound_redraw_everything() {
    let mut request = RedrawRequest::default();
    for index in 0..MAX_REDRAW_REGIONS {
        request.region(rect(i32::try_from(index).unwrap(), 0, 10, 10));
    }
    let filled = request.clone();
    let RedrawRequest::Regions(regions) = &filled else {
        panic!("the bound must not be reached before it is exceeded");
    };
    assert_eq!(regions.len(), MAX_REDRAW_REGIONS);
    // One window repainting over and over is the case that really
    // repeats, and it must never spend the bound it already paid.
    request.region(rect(0, 0, 10, 10));
    assert_eq!(request, filled);
    request.region(rect(4000, 0, 10, 10));
    assert_eq!(request, RedrawRequest::Everything);
}

#[test]
fn taking_a_redraw_request_leaves_nothing_owed() {
    let mut request = RedrawRequest::default();
    request.region(rect(0, 0, 10, 10));
    assert_eq!(
        request.take(),
        RedrawRequest::Regions(vec![rect(0, 0, 10, 10)])
    );
    assert_eq!(request, RedrawRequest::Nothing);
    request.everything();
    assert_eq!(request.take(), RedrawRequest::Everything);
    assert_eq!(request.take(), RedrawRequest::Nothing);
}

/// The callbacks an event loop runs before its dispatch returns are where the desktop can stand
/// still unseen. A watch begun after the dispatch sees none of them, and one begun before it
/// would count the loop's idle sleep.
#[test]
fn the_loops_stall_watch_covers_its_callbacks_and_not_its_wait() {
    use performance::stall_watch::{self, Site, Step, Watch};
    let watch = Rc::new(Watch::start(Site::BrokerLoop).expect("the observer starts"));
    let mut events = EventLoop::<Vec<Option<&'static str>>>::try_new().unwrap();
    events
        .handle()
        .insert_source(LoopWake(Rc::clone(&watch)), |(), (), _| {})
        .unwrap();
    let (ping, source) = make_ping().unwrap();
    let seen = Rc::clone(&watch);
    events
        .handle()
        .insert_source(source, move |(), (), looks| {
            looks.push(seen.observing());
            let _step = stall_watch::step(Step::XServerReady);
            looks.push(seen.observing());
        })
        .unwrap();
    assert_eq!(watch.observing(), None);
    ping.ping();
    let mut looks = Vec::new();
    events.dispatch(Some(Duration::ZERO), &mut looks).unwrap();
    assert_eq!(looks, [Some("unnamed"), Some("x_server_ready")]);
    drop(watch.begin());
    assert_eq!(watch.observing(), None, "the loop goes back to waiting");
}
