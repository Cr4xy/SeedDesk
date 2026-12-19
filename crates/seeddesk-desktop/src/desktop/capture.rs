use super::*;
use seeddesk_ui::appearance::skin;

/// UI facts about the host graph, never camera permission or a camera-off
/// assertion. Counts are graph nodes, not physical devices or consumers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum CameraAwarenessStatus {
    Unknown,
    Discovering,
    Observed {
        running_nodes: usize,
        unreadable_nodes: usize,
    },
    Unavailable {
        reason: String,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct CameraAwarenessModel {
    pub(super) status: CameraAwarenessStatus,
    /// Rows retain connection/global/incarnation identity. Owner names, IDs
    /// and PIDs are optional server-supplied metadata, not app principals.
    pub(super) snapshot: std::sync::Arc<crate::camera::CameraSnapshot>,
    pub(super) can_retry: bool,
    /// Whether the kernel reports a camera device open now or within the
    /// three-second hold after an opening.
    pub(super) devices_open: bool,
    /// Whether the kernel camera-device check cannot run or may have missed an opening.
    pub(super) devices_unchecked: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct CameraDeviceAwareness {
    devices_open: bool,
    devices_unchecked: bool,
    open_until: Option<Instant>,
}

const CAMERA_OPEN_HOLD: Duration = Duration::from_secs(3);

thread_local! {
    // Process-local only: observations are never restored from private state.
    static CAMERA_AWARENESS: RefCell<Option<std::sync::Arc<crate::camera::CameraSnapshot>>> = const { RefCell::new(None) };
    static CAMERA_DEVICES: RefCell<CameraDeviceAwareness> = const {
        RefCell::new(CameraDeviceAwareness {
            devices_open: false,
            devices_unchecked: false,
            open_until: None,
        })
    };
}

pub(super) fn reset_camera_awareness() {
    CAMERA_AWARENESS.with(|held| *held.borrow_mut() = Some(crate::camera::snapshot()));
    let now = keyboard_now();
    let devices = crate::open_devices::take_cameras();
    CAMERA_DEVICES.with(|held| {
        let open_until = devices.opened.then_some(now + CAMERA_OPEN_HOLD);
        *held.borrow_mut() = CameraDeviceAwareness {
            devices_open: devices.open || open_until.is_some(),
            devices_unchecked: devices.unchecked,
            open_until,
        };
    });
}

/// Read the kernel camera-device mailbox and the PipeWire camera mailbox on
/// the existing Clock. A redraw is needed only when facts change; this never
/// enumerates or connects to a host graph.
pub(super) fn refresh_camera_awareness() -> bool {
    let now = keyboard_now();
    let devices = crate::open_devices::take_cameras();
    let devices_changed = CAMERA_DEVICES.with(|held| {
        let mut held = held.borrow_mut();
        let previous_open = held.devices_open;
        let previous_unchecked = held.devices_unchecked;
        if devices.opened {
            held.open_until = Some(now + CAMERA_OPEN_HOLD);
        }
        held.devices_open = devices.open || held.open_until.is_some_and(|until| now < until);
        held.devices_unchecked = devices.unchecked;
        held.devices_open != previous_open || held.devices_unchecked != previous_unchecked
    });
    let snapshot = crate::camera::snapshot();
    let snapshot_changed = CAMERA_AWARENESS.with(|held| {
        let mut held = held.borrow_mut();
        if held
            .as_ref()
            .is_some_and(|old| old.as_ref() == snapshot.as_ref())
        {
            return false;
        }
        *held = Some(snapshot);
        true
    });
    devices_changed || snapshot_changed
}

pub(super) fn camera_awareness() -> CameraAwarenessModel {
    let snapshot = CAMERA_AWARENESS.with(|held| {
        std::sync::Arc::clone(
            held.borrow_mut()
                .get_or_insert_with(crate::camera::snapshot),
        )
    });
    let devices = CAMERA_DEVICES.with(|held| *held.borrow());
    let status = match &snapshot.coverage {
        crate::camera::CameraCoverage::Unknown => CameraAwarenessStatus::Unknown,
        crate::camera::CameraCoverage::Syncing => CameraAwarenessStatus::Discovering,
        crate::camera::CameraCoverage::Observed => CameraAwarenessStatus::Observed {
            running_nodes: snapshot.running.len(),
            unreadable_nodes: snapshot.unreadable_nodes,
        },
        crate::camera::CameraCoverage::Unavailable { reason } => {
            CameraAwarenessStatus::Unavailable {
                reason: reason.clone(),
            }
        }
    };
    let can_retry = crate::camera::can_refresh() && !snapshot.covered();
    CameraAwarenessModel {
        status,
        snapshot,
        can_retry,
        devices_open: devices.devices_open,
        devices_unchecked: devices.devices_unchecked,
    }
}

/// Reads CAMERA_AWARENESS instead of camera::snapshot() because mailbox reads consume recent-start
/// memory.
pub(super) fn microphone_use() -> (crate::camera::MicrophoneUse, bool) {
    CAMERA_AWARENESS.with(|held| {
        let held = held.borrow();
        match held.as_deref() {
            Some(snapshot) => (
                snapshot.microphones,
                matches!(
                    snapshot.coverage,
                    crate::camera::CameraCoverage::Unavailable { .. }
                ),
            ),
            None => (crate::camera::MicrophoneUse::default(), false),
        }
    })
}

/// The worker handles reconnect/sync asynchronously. Display Discovering only
/// once its actual Syncing snapshot arrives, rather than inventing progress.
pub(super) fn retry_camera_observation() -> DesktopAction {
    if crate::camera::can_refresh() {
        crate::camera::refresh();
    }
    DesktopAction::None
}

// Snipping is generation policy over generic broker capture sources: picture mode crops the
// Print-time held desktop frame, while video mode restores the live desktop and uses stream sources
// so the selection overlay is never captured.

pub(super) fn snip_state(state: &DesktopState) -> Option<Snip> {
    generation_state(state).snip.clone()
}

pub(super) fn update_snip(state: &mut DesktopState, update: impl FnOnce(&mut Snip)) {
    update_generation_state(state, |generation| {
        if let Some(snip) = generation.snip.as_mut() {
            update(snip);
        }
    });
}

pub(super) fn desktop_bounds(outputs: &[Rect]) -> Option<Rect> {
    let first = *outputs.first()?;
    let mut left = i64::from(first.x);
    let mut top = i64::from(first.y);
    let mut right = left.checked_add(i64::from(first.width))?;
    let mut bottom = top.checked_add(i64::from(first.height))?;
    for output in outputs.iter().skip(1) {
        let output_left = i64::from(output.x);
        let output_top = i64::from(output.y);
        left = left.min(output_left);
        top = top.min(output_top);
        right = right.max(output_left.checked_add(i64::from(output.width))?);
        bottom = bottom.max(output_top.checked_add(i64::from(output.height))?);
    }
    Some(Rect {
        x: left.try_into().ok()?,
        y: top.try_into().ok()?,
        width: right.checked_sub(left)?.try_into().ok()?,
        height: bottom.checked_sub(top)?.try_into().ok()?,
    })
}

/// Opens the snipping tool on the pointer's screen (refused if curtained, exclusive, or saving) and
/// triggers recovery for finished recording drafts orphaned in the private draft directory by a
/// prior session.
pub(super) fn open_snip(state: &mut DesktopState) -> DesktopAction {
    let generation = generation_state(state);
    if generation.locked()
        || generation.authentication.is_some()
        || generation.snip.is_some()
        || generation.portal_color.is_some()
        || generation.widget_picker.is_some()
        // The one held frame is still the last picture's until it is saved.
        || picture_save_pending(&generation)
        // A question the person is being asked alone has the whole screen.
        || InteractionRoute::of(state).scanout_plane() == ScenePlane::Exclusive
    {
        return DesktopAction::None;
    }
    retry_recording_recovery();
    // Camera is offered only once a camera has been seen, so look now: the
    // answer is usually in before the person turns to recording.
    request_camera_observation();
    let Some(output) = state
        .outputs
        .iter()
        .position(|output| output.contains(state.pointer))
        .or_else(|| (!state.outputs.is_empty()).then_some(0))
    else {
        return DesktopAction::None;
    };
    retire_interaction_input(state);
    let quality = persistent_state(state).recording_quality;
    let frame = generation.next_held_desktop_frame.max(1);
    let outputs = state.outputs.clone();
    let windows = state
        .windows
        .iter()
        .filter(|window| window.mapped && window.presentation.shown)
        .filter_map(|window| {
            let capture_rectangle = window.presentation.frame.inset(window.rectangle);
            (capture_rectangle.width > 0 && capture_rectangle.height > 0).then_some(SnipWindow {
                window: window.id,
                hit_rectangle: window.rectangle,
                capture_rectangle,
            })
        })
        .collect::<Vec<_>>();
    let focused_window = state
        .focused_window
        .filter(|focused| windows.iter().any(|window| window.window == *focused));
    update_generation_state(state, |generation| {
        generation.snip = Some(Snip {
            frame,
            output,
            mode: SnipMode::default(),
            kind: SnipKind::default(),
            quality,
            // Consent is per invocation, never a preference. These remain off
            // even if the previous recording used both sources.
            microphone: false,
            system: false,
            camera: false,
            outputs,
            windows,
            focused_window,
            drag: None,
        });
        generation.next_held_desktop_frame = frame.wrapping_add(1).max(1);
        // The broker already captured Print-time pixels before this response, so clearing transient
        // notification UI hides it from live video views without altering the held still or
        // notification history.
        generation.notification_center = None;
        generation.notifications.popups.clear();
    });
    state.appearance.held_desktop_frame = Some(HeldDesktopFrame {
        frame,
        presented: true,
    });
    DesktopAction::None
}

/// Single owner for the held desktop still (snipping tool, confirmed colour pick, or saving
/// picture; video mode and picture-save retain the frame without presenting it). Mutual exclusion
/// is enforced by validate_snip_state and validate_color_state; any new screen-freeze feature must
/// register here.
pub(super) fn held_still(generation: &GenerationState) -> Option<HeldDesktopFrame> {
    generation
        .snip
        .as_ref()
        .map(|snip| HeldDesktopFrame {
            frame: snip.frame,
            presented: snip.kind == SnipKind::Picture,
        })
        .or_else(|| {
            generation
                .portal_color
                .as_ref()
                .and_then(PortalColorRequest::held_frame)
        })
        .or_else(|| {
            generation
                .picture_save
                .as_ref()
                .and_then(PictureSave::held_frame)
        })
}

/// Protected questions take the whole screen with no pixels kept beneath, so pending questions wait
/// while snipping or saving a picture holds a still; colour picks yield via settle_color instead.
pub(super) fn still_holds_questions(generation: &GenerationState) -> bool {
    held_still(generation).is_some()
}

pub(super) fn close_snip(state: &mut DesktopState) {
    update_generation_state(state, |generation| generation.snip = None);
    state.appearance.held_desktop_frame = None;
}

/// Confirmed snips without a valid rectangle take nothing and still close the tool so the desktop
/// is never left veiled.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct CaptureSelection {
    pub(super) source: DesktopCaptureSource,
    pub(super) outline: Rect,
}

pub(super) fn take_snip(
    state: &mut DesktopState,
    snip: &Snip,
    selection: Option<CaptureSelection>,
) -> DesktopAction {
    let Some(selection) = selection else {
        return DesktopAction::None;
    };
    match snip.kind {
        SnipKind::Picture => {
            let copy = capture_action(snip.frame, selection.outline);
            let save = if copy == DesktopAction::None {
                DesktopAction::None
            } else {
                begin_picture_save(state, snip, selection.outline)
            };
            if save == DesktopAction::None {
                close_snip(state);
            } else {
                // The saver keeps the frame, unshown; the tool itself is done.
                update_generation_state(state, |generation| generation.snip = None);
            }
            desktop_actions([copy, save])
        }
        SnipKind::Video => {
            // Window capture omits the overlaid camera inset, so record the screen region instead.
            let selection = if snip.camera {
                CaptureSelection {
                    source: DesktopCaptureSource::DesktopRegion {
                        region: selection.outline,
                    },
                    outline: selection.outline,
                }
            } else {
                selection
            };
            let region = selection.outline;
            let Some(action) = start_recording(state, snip, selection) else {
                return DesktopAction::None;
            };
            close_snip(state);
            let Some(capture) = generation_state(state)
                .recording
                .as_ref()
                .map(|recording| recording.capture)
                .filter(|_| snip.camera)
            else {
                return action;
            };
            desktop_actions([
                action,
                open_camera_inset_for_recording(state, capture, region),
            ])
        }
    }
}

/// Desktop generation chooses scale, rate, encoder, and private draft path over the broker's
/// pixel-readback capability; recording does not start if no private draft path can be named.
pub(super) fn start_recording(
    state: &mut DesktopState,
    snip: &Snip,
    selection: CaptureSelection,
) -> Option<DesktopAction> {
    if generation_state(state).recording.is_some() {
        // One at a time. A second recording would compose the desktop twice
        // over on the renderer the displays share, and the bar has one place
        // to say that a recording is running.
        return None;
    }
    let sources = sound::capture_sources();
    // A checked source that vanished is not silently omitted. The tool stays
    // open, draws the affected control unavailable, and still permits the
    // other source or video-only once the user deliberately changes it.
    if (snip.microphone && !microphone_capture_available(&sources))
        || (snip.system && !system_capture_available(&sources))
        || (snip.camera && !camera_capture_available(state))
    {
        return None;
    }
    let region = selection.outline;
    let scale_percent = recording_scale(state, region, snip.quality);
    let frames_per_second = snip.quality.frames_per_second();
    if validate_capture_stream(region, scale_percent, frames_per_second).is_err() {
        return None;
    }
    let (width, height) = capture_device_size(region, scale_percent);
    let path = recording_path(state)?;
    let capture = generation_state(state).next_capture;
    let microphone = if snip.microphone {
        sources.microphone
    } else {
        None
    };
    let system = if snip.system { sources.system } else { None };
    let parameters = BTreeMap::from([
        (
            RECORDER_FRAME_WIDTH_PARAMETER.to_owned(),
            width.to_string().into_bytes(),
        ),
        (
            RECORDER_FRAME_HEIGHT_PARAMETER.to_owned(),
            height.to_string().into_bytes(),
        ),
        (
            RECORDER_FRAME_RATE_PARAMETER.to_owned(),
            frames_per_second.to_string().into_bytes(),
        ),
        (
            RECORDER_QUALITY_PARAMETER.to_owned(),
            snip.quality.key().as_bytes().to_vec(),
        ),
        (
            RECORDER_MICROPHONE_PARAMETER.to_owned(),
            microphone.clone().unwrap_or_default(),
        ),
        (
            RECORDER_SYSTEM_PARAMETER.to_owned(),
            system.clone().unwrap_or_default(),
        ),
        (
            RECORDER_OUTPUT_PARAMETER.to_owned(),
            path.clone().into_bytes(),
        ),
        // The moment this consent began, on the clock the recorder reads too.
        // A clock that cannot be read hands the recorder its own start, which
        // is the recording it made before this slot existed.
        (
            RECORDER_CONSENT_STARTED_PARAMETER.to_owned(),
            super::autostart::monotonic_micros()
                .map(|micros| micros.to_string())
                .unwrap_or_default()
                .into_bytes(),
        ),
    ]);
    update_generation_state(state, |generation| {
        generation.next_capture = generation.next_capture.saturating_add(1);
        generation.recording = Some(Recording {
            audio_lost: Vec::new(),
            capture,
            output: snip.output,
            path,
            region: Some(region),
            source: selection.source.clone(),
            quality: snip.quality,
            scale_percent,
            width: u32::try_from(width).unwrap_or(u32::MAX),
            height: u32::try_from(height).unwrap_or(u32::MAX),
            frames_per_second,
            microphone,
            system,
            finalizing: false,
            stop_reason: None,
        });
        generation.recording_notice = None;
    });
    Some(DesktopAction::StartDesktopCapture {
        capture,
        application_id: RECORDER_APPLICATION_ID.to_owned(),
        parameters,
        source: selection.source,
        scale_percent,
        frames_per_second,
    })
}

/// Uses the finest scale of any overlapped display (capped by single-frame budget) so single-screen
/// captures record native pixels and multi-scale spans preserve the finer display's detail before
/// encoding.
pub(super) fn recording_scale(
    state: &DesktopState,
    region: Rect,
    quality: RecordingQuality,
) -> u32 {
    let finest = state
        .outputs
        .iter()
        .zip(&state.displays)
        .filter(|(output, display)| display.mirror_of.is_none() && overlaps(**output, region))
        .map(|(_, display)| display.scale_percent)
        .max()
        .unwrap_or(MIN_DISPLAY_SCALE_PERCENT);
    let preferred = finest
        .saturating_mul(quality.scale_percent())
        .saturating_add(50)
        / 100;
    capture_fitting_scale(region, preferred.max(1), MAX_CAPTURE_STREAM_PIXELS)
}

pub(super) fn overlaps(left: Rect, right: Rect) -> bool {
    left.x < right.right()
        && right.x < left.right()
        && left.y < right.bottom()
        && right.y < left.bottom()
}

/// Chooses an opaque UUID draft path in SeedDesk's private state dir; the recorder helper creates
/// the leaf atomically with O_EXCL/O_NOFOLLOW (turning races into refused starts), and the broker
/// treats it only as a validated launch arg.
pub(super) fn recording_path(state: &DesktopState) -> Option<String> {
    let directory = recording_draft_directory()?;
    let capture = generation_state(state).next_capture;
    directory
        .join(format!(".draft-{capture}-{}.mp4", uuid::Uuid::new_v4()))
        .into_os_string()
        .into_string()
        .ok()
}

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct RecoveredDraftMetadata {
    pub(super) version: u32,
    pub(super) width: u32,
    pub(super) height: u32,
    pub(super) frames_per_second: u32,
    pub(super) duration_millis: u64,
    #[serde(default)]
    pub(super) audio_lost: Vec<DesktopCaptureAudioLoss>,
    pub(super) quality: String,
    pub(super) microphone: bool,
    pub(super) system: bool,
    pub(super) device: u64,
    pub(super) inode: u64,
}

pub(super) type RecoveredDraft = (
    SystemTime,
    PathBuf,
    RecoveredDraftMetadata,
    RecordingQuality,
);

pub(super) fn read_recovered_draft_sidecar(sidecar: PathBuf) -> Option<RecoveredDraft> {
    let name = sidecar.file_name()?.as_bytes();
    if !name.starts_with(b".draft-") || !name.ends_with(b".json") {
        return None;
    }
    let file_metadata = fs::symlink_metadata(&sidecar).ok()?;
    if !file_metadata.file_type().is_file() || file_metadata.len() > 4096 {
        return None;
    }
    let mut file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW)
        .open(&sidecar)
        .ok()?;
    let opened_metadata = file.metadata().ok()?;
    if opened_metadata.dev() != file_metadata.dev()
        || opened_metadata.ino() != file_metadata.ino()
        || !opened_metadata.file_type().is_file()
    {
        return None;
    }
    let mut bytes = Vec::new();
    (&mut file).take(4097).read_to_end(&mut bytes).ok()?;
    if bytes.len() > 4096 {
        return None;
    }
    let metadata: RecoveredDraftMetadata = serde_json::from_slice(&bytes).ok()?;
    let quality = RecordingQuality::from_key(&metadata.quality)?;
    if metadata.version != RECORDING_SIDECAR_VERSION
        || metadata.width == 0
        || metadata.height == 0
        || !(1..=seeddesk_core::desktop_protocol::MAX_CAPTURE_FRAME_RATE)
            .contains(&metadata.frames_per_second)
        || metadata.duration_millis == 0
        || metadata.duration_millis > (i64::MAX / 1000) as u64
    {
        return None;
    }
    let draft = sidecar.with_extension("mp4");
    let named_draft = fs::symlink_metadata(&draft).ok()?;
    if !named_draft.file_type().is_file() {
        return None;
    }
    let opened_draft = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW)
        .open(&draft)
        .ok()?;
    let opened_draft = opened_draft.metadata().ok()?;
    if !opened_draft.file_type().is_file()
        || opened_draft.dev() != named_draft.dev()
        || opened_draft.ino() != named_draft.ino()
        || opened_draft.dev() != metadata.device
        || opened_draft.ino() != metadata.inode
    {
        return None;
    }
    Some((
        file_metadata.modified().unwrap_or(SystemTime::UNIX_EPOCH),
        draft,
        metadata,
        quality,
    ))
}

#[cfg(test)]
pub(super) fn completed_recording_metadata(draft: &str) -> Option<CompletedRecordingMetadata> {
    completed_recording_metadata_in(draft, &recording_draft_directory()?)
}

fn completed_recording_metadata_in(
    draft: &str,
    directory: &Path,
) -> Option<CompletedRecordingMetadata> {
    recovered_recording_metadata_in(draft, directory).map(|(_, _, metadata, quality)| {
        let home = directory.ancestors().nth(RECORDING_DRAFT_COMPONENTS.len());
        let destination = home
            .ok_or_else(|| "The recording home could not be identified.".to_owned())
            .and_then(|home| {
                seeddesk_core::recording_store::video_destination_for_draft(home, Path::new(draft))
                    .map_err(|error| format!("{error:#}"))
            });
        (metadata, quality, destination)
    })
}

/// What the metadata lane answers for a finished recording: its completion
/// record, or else why its video folder kept it from starting, if it did.
fn recording_lane_answer(draft: &str, directory: &Path) -> RecordingLaneAnswer {
    let metadata = completed_recording_metadata_in(draft, directory);
    let problem = metadata
        .is_none()
        .then(|| directory.ancestors().nth(RECORDING_DRAFT_COMPONENTS.len()))
        .flatten()
        .and_then(|home| {
            seeddesk_core::recording_store::take_video_folder_problem(home, Path::new(draft))
        });
    (metadata, problem)
}

fn recovered_recording_metadata_in(draft: &str, directory: &Path) -> Option<RecoveredDraft> {
    let expected = Path::new(draft);
    let name = expected.file_name()?.as_bytes();
    if expected.parent() != Some(directory)
        || name.is_empty()
        || name.len() > MAX_RECORDING_FILENAME_BYTES
        || !name.starts_with(b".draft-")
        || !name.ends_with(RECORDING_FILE_SUFFIX.as_bytes())
    {
        return None;
    }
    let recovered = read_recovered_draft_sidecar(expected.with_extension("json"))?;
    (recovered.1 == expected).then_some(recovered)
}

pub(super) fn default_recording_filename(state: &DesktopState) -> String {
    format!(
        "{}{RECORDING_FILE_SUFFIX}",
        capture_file_stem(state, "recording")
    )
}

pub(super) fn capture_file_stem(state: &DesktopState, fallback: &str) -> String {
    let stamp = generation_state(state).clock.map_or_else(
        || fallback.to_owned(),
        |clock| {
            format!(
                "{:04}-{:02}-{:02}-{:02}{:02}{:02}",
                clock.year, clock.month, clock.day, clock.hour, clock.minute, clock.second
            )
        },
    );
    format!("{RECORDING_FILE_PREFIX}{stamp}")
}

/// Stops the running recording, if there is one. The file is finished by the
/// program writing it, and the bar says so when the broker reports that it
/// has: nothing here can honestly claim a recording exists before then.
pub(super) fn stop_recording(state: &mut DesktopState) -> DesktopAction {
    let Some(recording) = generation_state(state)
        .recording
        .clone()
        .filter(|recording| !recording.finalizing)
    else {
        return DesktopAction::None;
    };
    update_generation_state(state, |generation| {
        if let Some(recording) = generation.recording.as_mut() {
            recording.finalizing = true;
        }
    });
    DesktopAction::StopDesktopCapture {
        capture: recording.capture,
    }
}

thread_local! {
    // These are resources being stopped, never reconstructed consent. A new
    // worker reconciles against the broker again rather than migrating them.
    static ORPHAN_CAPTURES: RefCell<BTreeMap<u64, bool>> = const { RefCell::new(BTreeMap::new()) };
    static RESTORED_CAPTURE_OWNERS: RefCell<BTreeMap<u64, bool>> = const { RefCell::new(BTreeMap::new()) };
}

pub(super) fn reset_capture_reconciliation(state: &mut DesktopState) {
    ORPHAN_CAPTURES.with(|pending| pending.borrow_mut().clear());
    RESTORED_CAPTURE_OWNERS.with(|known| {
        *known.borrow_mut() = state
            .captures
            .iter()
            .map(|capture| (capture.capture, capture.application_instance.is_none()))
            .collect();
    });
    if let Some(next) = state.captures.iter().map(|capture| capture.capture).max() {
        update_generation_state(state, |generation| {
            generation.next_capture = generation.next_capture.max(next.saturating_add(1));
        });
    }
}

/// A live broker resource must still have its exact generation-owned controls.
/// Healthy migrations keep them. Lost controls cause an exact Stop, without
/// recreating a portal session, consent, source or microphone selection.
pub(super) fn reconcile_capture_ownership(state: &mut DesktopState) -> DesktopAction {
    let finished = generation_state(state)
        .stopping_portal_captures
        .iter()
        .filter(|id| !state.captures.iter().any(|capture| capture.capture == **id))
        .copied()
        .collect::<Vec<_>>();
    if !finished.is_empty() {
        update_generation_state(state, |generation| {
            for id in finished {
                generation.stopping_portal_captures.remove(&id);
            }
        });
    }
    RESTORED_CAPTURE_OWNERS.with(|known| {
        let mut known = known.borrow_mut();
        known.retain(|id, _| state.captures.iter().any(|capture| capture.capture == *id));
        known.extend(
            state
                .captures
                .iter()
                .map(|capture| (capture.capture, capture.application_instance.is_none())),
        );
    });
    let generation = owned_generation_state(state);
    let orphaned = state
        .captures
        .iter()
        .filter(|capture| {
            let native = generation.recording.as_ref().is_some_and(|recording| {
                capture.application_instance.is_none()
                    && capture.capture == recording.capture
                    && capture.source == recording.source.identity()
                    && capture.width == recording.width
                    && capture.height == recording.height
                    && capture.scale_percent == recording.scale_percent
                    && capture.frames_per_second == recording.frames_per_second
            });
            let portal = generation.portal_sessions.iter().any(|session| {
                (session.running_captures().any(|id| id == capture.capture)
                    || generation.portal_pending.iter().any(|pending| {
                        pending.application_id == session.application_id
                            && pending.application_instance == session.application_instance
                            && matches!(&pending.kind, PortalPendingKind::BeginStream { session_handle, capture: id }
                                if *session_handle == session.handle && *id == capture.capture)
                    }))
                    && session.approvals().any(|approval| {
                        portal_running_capture_matches(
                            capture,
                            approval,
                            session.application_instance,
                        )
                    })
            });
            !native && !portal
        })
        .map(|capture| (
            capture.capture,
            capture.application_instance.is_none(),
            generation.stopping_portal_captures.contains(&capture.capture),
        ))
        .collect::<Vec<_>>();
    let mut lost_controls = false;
    let actions = ORPHAN_CAPTURES.with(|pending| {
        let mut pending = pending.borrow_mut();
        orphaned
            .into_iter()
            .filter_map(|(capture, native, stopping)| {
                if pending.insert(capture, native).is_some() {
                    None
                } else {
                    lost_controls |= !stopping;
                    Some(DesktopAction::StopDesktopCapture { capture })
                }
            })
            .collect::<Vec<_>>()
    });
    if lost_controls {
        let output = state
            .outputs
            .iter()
            .position(|output| output.contains(state.pointer))
            .unwrap_or(0);
        update_generation_state(state, |generation| {
            queue_media_warning(
                generation,
                output,
                None,
                vec![
                    "Sharing and recording whose controls could not be recovered are stopping."
                        .to_owned(),
                    "Any recording draft will be checked for recovery after it finishes."
                        .to_owned(),
                ],
            );
        });
    }
    desktop_actions(actions)
}

fn finish_orphan_capture(state: &mut DesktopState, capture: u64, known: Option<bool>) {
    let native = ORPHAN_CAPTURES
        .with(|pending| pending.borrow_mut().remove(&capture))
        .or(known);
    if native == Some(true) {
        // A recorder's completion proves its writer is done. A scan begun
        // before Stop may have found the active lease; request another one.
        retry_recording_recovery();
        RECORDING_RECOVERY.with(|worker| worker.borrow_mut().report_empty = true);
        let output = state
            .outputs
            .iter()
            .position(|output| output.contains(state.pointer))
            .unwrap_or(0);
        update_generation_state(state, |generation| {
            queue_media_warning(
                generation,
                output,
                None,
                vec![
                    "The recording stopped after desktop recovery. Its draft is being checked."
                        .to_owned(),
                ],
            );
        });
    }
}

pub(super) fn camera_capture_available(state: &DesktopState) -> bool {
    generation_state(state).camera.camera_present()
        && catalog_applications()
            .iter()
            .any(|application| application.id == CAMERA_APPLICATION_ID)
}

pub(super) fn microphone_capture_available(sources: &sound::CaptureSources) -> bool {
    sources.server_available && sources.microphone_known && sources.microphone.is_some()
}

pub(super) fn system_capture_available(sources: &sound::CaptureSources) -> bool {
    sources.server_available && sources.system_known && sources.system.is_some()
}

/// Auto-saves completed recordings via the bounded saver without prompting (updating the bar only
/// when the saver finishes), or posts a bounded failure notice if unplayable; neither touches the
/// clipboard.
pub(super) fn finish_recording(
    state: &mut DesktopState,
    capture: u64,
    frames: u64,
    outcome: DesktopCaptureOutcome,
    audio_lost: Vec<DesktopCaptureAudioLoss>,
) -> DesktopAction {
    let known = RESTORED_CAPTURE_OWNERS.with(|known| known.borrow_mut().remove(&capture));
    let Some(recording) = generation_state(state)
        .recording
        .clone()
        .filter(|recording| recording.capture == capture)
    else {
        finish_orphan_capture(state, capture, known);
        return DesktopAction::None;
    };
    submit_recording_completion(state, recording, frames, outcome, audio_lost)
}

fn finish_recording_metadata(
    state: &mut DesktopState,
    recording: Recording,
    _frames: u64,
    outcome: DesktopCaptureOutcome,
    mut audio_lost: Vec<DesktopCaptureAudioLoss>,
    (metadata, folder_problem): RecordingLaneAnswer,
) -> DesktopAction {
    let capture = recording.capture;
    let completed_metadata = metadata.filter(|(metadata, quality, _)| {
        metadata.width == recording.width
            && metadata.height == recording.height
            && metadata.frames_per_second == recording.frames_per_second
            && *quality == recording.quality
            && metadata.microphone == recording.microphone.is_some()
            && metadata.system == recording.system.is_some()
    });
    // Only the recorder's inode-bound completion marker establishes a playable draft.
    let duration_millis = completed_metadata
        .as_ref()
        .map(|(metadata, _, _)| metadata.duration_millis);
    let completed = duration_millis.is_some();
    let target_changed = match &recording.source {
        DesktopCaptureSource::DesktopRegion { .. } => false,
        DesktopCaptureSource::Monitor { .. } => false,
        DesktopCaptureSource::Window { window, .. } => !state
            .windows
            .iter()
            .any(|candidate| candidate.id == *window && candidate.mapped),
    };
    // Determines the bar notice when the desktop (not the user) stopped recording or dropped audio;
    // the recording is still saved either way.
    for loss in recording.audio_lost.iter().chain(
        completed_metadata
            .iter()
            .flat_map(|(metadata, _, _)| metadata.audio_lost.iter()),
    ) {
        if !audio_lost.iter().any(|old| old.source == loss.source) {
            audio_lost.push(*loss);
        }
    }
    let reason = recording
        .stop_reason
        .or_else(|| target_changed.then_some(RecordingFailure::TargetChanged))
        .or_else(|| {
            (matches!(
                outcome,
                DesktopCaptureOutcome::Failed | DesktopCaptureOutcome::Kept { .. }
            ) && audio_lost.is_empty())
            .then_some(RecordingFailure::Capture)
        });
    let filename = default_recording_filename(state);
    let draft = recording.path.clone();
    update_generation_state(state, |generation| {
        if generation
            .recording
            .as_ref()
            .is_some_and(|current| current.capture == capture)
        {
            generation.recording = None;
        }
        generation
            .media_warnings
            .retain(|warning| warning.capture != Some(capture));
        if !completed {
            let detail = match outcome {
                DesktopCaptureOutcome::Kept {
                    reason: CaptureFinishFailure::Storage,
                } => "There is not enough free space.",
                DesktopCaptureOutcome::Kept {
                    reason: CaptureFinishFailure::Permission,
                } => "Permission to write the recording was denied.",
                DesktopCaptureOutcome::Kept {
                    reason: CaptureFinishFailure::RecoveryRecord,
                } => "The completion record could not be written.",
                DesktopCaptureOutcome::Kept {
                    reason: CaptureFinishFailure::Stalled,
                } => "Finishing stopped making progress.",
                DesktopCaptureOutcome::Kept {
                    reason: CaptureFinishFailure::Media,
                } => "The encoded media could not be read.",
                DesktopCaptureOutcome::Completed => {
                    "The completion record could not be read. The recording is kept for recovery."
                }
                _ => "The recorder stopped before the recording could be saved.",
            };
            let mut lines = vec![if matches!(outcome, DesktopCaptureOutcome::Kept { .. }) {
                format!("Recording kept, could not be finished. {detail} Working files remain in recordings/unfinished/.")
            } else if let Some(problem) = &folder_problem {
                problem.explanation()
            } else {
                format!("Recording could not be finished. {detail}")
            }];
            lines.extend(audio_lost.iter().map(audio_loss_text));
            queue_media_warning(generation, recording.output, None, lines);
        }
        generation.recording_notice = (!completed).then_some(RecordingNotice {
            audio_lost: audio_lost.clone(),
            path: None,
            reason,
            seconds: RECORDING_NOTICE_SECONDS,
        });
    });
    if !completed {
        return DesktopAction::None;
    }
    let destination = match completed_metadata.and_then(|(_, _, destination)| destination.ok()) {
        Some(destination) => destination,
        None => {
            update_generation_state(state, |generation| {
                queue_media_warning(generation, recording.output, None, vec![
                    "The recording is ready, but its save destination could not be read. The draft is kept; open the recording controls to retry.".to_owned(),
                ]);
            });
            return DesktopAction::None;
        }
    };
    let (job, action) = save_recording_draft_to(state, draft, filename, reason, Some(destination));
    update_generation_state(state, |generation| {
        if let Some(save) = generation
            .recording_save
            .iter_mut()
            .find(|save| Some(save.job) == job)
        {
            for loss in audio_lost {
                if !save.audio_lost.iter().any(|old| old.source == loss.source) {
                    save.audio_lost.push(loss);
                }
            }
        }
    });
    action
}

pub(super) fn next_background_job(state: &mut DesktopState) -> u64 {
    let job = generation_state(state).next_background_job;
    update_generation_state(state, |generation| {
        generation.next_background_job = generation.next_background_job.saturating_add(1);
    });
    job
}

pub(super) fn recording_job_action(
    job: u64,
    application_id: &str,
    parameters: BTreeMap<String, Vec<u8>>,
) -> DesktopAction {
    DesktopAction::StartBackgroundJob {
        job,
        application_id: application_id.to_owned(),
        parameters,
        timeout_millis: RECORDING_JOB_TIMEOUT_MILLIS,
    }
}

/// Starts the non-interactive saver with a clock-derived name (safe during session teardown); if
/// starting the saver is refused, the complete draft remains on disk for recovery on next open.
#[cfg(test)]
pub(super) fn save_recording_draft(
    state: &mut DesktopState,
    draft: String,
    filename: String,
    reason: Option<RecordingFailure>,
) -> (Option<u64>, DesktopAction) {
    save_recording_draft_to(state, draft, filename, reason, None)
}

fn save_recording_draft_to(
    state: &mut DesktopState,
    draft: String,
    filename: String,
    reason: Option<RecordingFailure>,
    admitted: Option<seeddesk_core::recording_store::VideoDestination>,
) -> (Option<u64>, DesktopAction) {
    let Some(home) = session_home() else {
        return (None, DesktopAction::None);
    };
    let destination = admitted.as_ref().map_or_else(
        || home.join(RECORDING_DIRECTORY_NAME),
        |destination| destination.path.clone(),
    );
    let saved = destination.join(&filename);
    let (Some(destination), Some(saved)) = (
        destination.into_os_string().into_string().ok(),
        saved.into_os_string().into_string().ok(),
    ) else {
        return (None, DesktopAction::None);
    };
    if !valid_draft_path(&draft)
        || !valid_recording_filename(&filename)
        || !admitted.as_ref().map_or_else(
            || valid_saved_recording_path(&saved),
            |destination| destination.contains_saved_path(Path::new(&saved)),
        )
    {
        update_generation_state(state, |generation| {
            generation.recording_notice = Some(RecordingNotice {
                audio_lost: Vec::new(),
                path: None,
                reason,
                seconds: RECORDING_NOTICE_SECONDS,
            });
        });
        return (None, DesktopAction::None);
    }
    let job = next_background_job(state);
    let parameters = BTreeMap::from([
        (MEDIA_INPUT_PARAMETER.to_owned(), draft.clone().into_bytes()),
        (
            MEDIA_DESTINATION_PARAMETER.to_owned(),
            destination.into_bytes(),
        ),
        (MEDIA_FILENAME_PARAMETER.to_owned(), filename.into_bytes()),
    ]);
    update_generation_state(state, |generation| {
        generation.recording_save.push(RecordingSave {
            destination: admitted,
            audio_lost: Vec::new(),
            job,
            draft,
            saved,
            reason,
        });
        generation.recording_notice = None;
    });
    (
        Some(job),
        recording_job_action(job, SAVER_APPLICATION_ID, parameters),
    )
}

/// Completes the bounded saver job (the only point allowed to announce the recording was saved); on
/// failure, the draft is kept in the private directory for later recovery rather than deleted.
pub(super) fn finish_recording_job(
    state: &mut DesktopState,
    job: u64,
    outcome: BackgroundJobOutcome,
) -> DesktopAction {
    let Some(save) = generation_state(state)
        .recording_save
        .iter()
        .find(|save| save.job == job)
        .cloned()
    else {
        return DesktopAction::None;
    };
    if !matches!(outcome, BackgroundJobOutcome::Completed) || !save.audio_lost.is_empty() {
        let output = state
            .outputs
            .iter()
            .position(|output| output.contains(state.pointer))
            .unwrap_or(0);
        let mut lines = vec![if matches!(outcome, BackgroundJobOutcome::Completed) {
            "Recording saved.".to_owned()
        } else {
            "The recording could not be saved; its draft is kept.".to_owned()
        }];
        lines.extend(save.audio_lost.iter().map(audio_loss_text));
        update_generation_state(state, |generation| {
            queue_media_warning(generation, output, None, lines)
        });
    }
    let saved = matches!(outcome, BackgroundJobOutcome::Completed).then_some(save.saved);
    update_generation_state(state, |generation| {
        generation.recording_save.retain(|save| save.job != job);
        generation.recording_notice = Some(RecordingNotice {
            audio_lost: save.audio_lost.clone(),
            path: saved,
            reason: save.reason,
            seconds: RECORDING_NOTICE_SECONDS,
        });
    });
    DesktopAction::None
}

pub(super) fn valid_recording_filename(filename: &str) -> bool {
    !filename.is_empty()
        && filename.len() <= MAX_RECORDING_FILENAME_BYTES
        && filename != "."
        && filename != ".."
        && filename.ends_with(RECORDING_FILE_SUFFIX)
        && !filename
            .chars()
            .any(|character| character == '/' || character == '\0' || character.is_control())
}

/// Percent-escapes URI path bytes using the FreeDesktop trash-info Path escaping rule (unreserved
/// bytes and '/' pass through unchanged).
pub(super) fn percent_escaped(bytes: &[u8]) -> String {
    let mut escaped = String::new();
    for byte in bytes.iter().copied() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~' | b'/') {
            escaped.push(char::from(byte));
        } else {
            escaped.push_str(&format!("%{byte:02X}"));
        }
    }
    escaped
}

pub(super) fn age_recording_notice(state: &mut DesktopState) {
    if generation_state(state).recording_notice.is_none() {
        return;
    }
    update_generation_state(state, |generation| {
        let Some(notice) = generation.recording_notice.as_mut() else {
            return;
        };
        notice.seconds = notice.seconds.saturating_sub(1);
        if notice.seconds == 0 {
            generation.recording_notice = None;
        }
    });
}

/// Returns the bar's recording status; reports a requested recording at 0s immediately before the
/// broker reports the stream so the bar is not silent across the first frames.
pub(super) fn recording_readout(state: &DesktopState) -> Option<RecordingReadout> {
    let generation = generation_state(state);
    if let Some(recording) = generation.recording.as_ref() {
        if recording.finalizing {
            return Some(RecordingReadout::Finalizing);
        }
        let sources = sound::capture_sources();
        return Some(RecordingReadout::Running {
            seconds: recorded_seconds(state).unwrap_or(0),
            microphone: recording.microphone.is_some(),
            microphone_muted: recording.microphone.as_ref().is_some_and(|selected| {
                sources.microphone.as_ref() == Some(selected)
                    && sources.microphone_muted == Some(true)
            }),
            system: recording.system.is_some(),
        });
    }
    if let Some(notice) = generation.recording_notice.as_ref() {
        return Some(if notice.path.is_some() {
            RecordingReadout::Saved {
                reason: notice.reason,
            }
        } else {
            RecordingReadout::Failed
        });
    }
    (!generation.recording_save.is_empty()).then_some(RecordingReadout::Saving)
}

pub(super) fn recorded_seconds(state: &DesktopState) -> Option<u64> {
    let recording = generation_state(state).recording.clone()?;
    let capture = state
        .captures
        .iter()
        .find(|capture| capture.capture == recording.capture)?;
    Some(capture.frames / u64::from(capture.frames_per_second.max(1)))
}

/// Live mark rectangle for an active recording: fixed for regions, tracks canonical window
/// identity, hides while minimized or on an inactive desktop (stream continues), and unmapping or
/// closing the window ends the stream.
pub(super) fn recording_outline(state: &DesktopState, recording: &Recording) -> Option<Rect> {
    if recording.finalizing {
        return None;
    }
    match &recording.source {
        DesktopCaptureSource::DesktopRegion { region }
        | DesktopCaptureSource::Monitor { region, .. } => Some(*region),
        DesktopCaptureSource::Window { window, .. } => state
            .windows
            .iter()
            .find(|candidate| {
                candidate.id == *window && candidate.mapped && candidate.presentation.shown
            })
            .map(|candidate| candidate.presentation.frame.inset(candidate.rectangle))
            .filter(|rectangle| rectangle.width > 0 && rectangle.height > 0),
    }
}

pub(super) fn snip_target(state: &DesktopState, snip: &Snip) -> Option<Rect> {
    match snip.mode {
        SnipMode::Region => snip
            .drag
            .and_then(|drag| snip_drag_rectangle(drag.origin, state.pointer, &snip.outputs)),
        SnipMode::Window if snip.kind == SnipKind::Picture => snip
            .windows
            .iter()
            .rev()
            .find(|window| window.hit_rectangle.contains(state.pointer))
            .map(|window| window.capture_rectangle),
        SnipMode::Window => window_capture_at_pointer(state).map(|selection| selection.outline),
        SnipMode::Screen => snip
            .outputs
            .iter()
            .copied()
            .find(|output| output.contains(state.pointer)),
        SnipMode::Everything => desktop_bounds(&snip.outputs),
    }
}

pub(super) fn window_capture(state: &DesktopState, id: u64) -> Option<CaptureSelection> {
    let window = state
        .windows
        .iter()
        .find(|window| window.id == id && window.mapped && window.presentation.shown)?;
    let initial_region = window.presentation.frame.inset(window.rectangle);
    (initial_region.width > 0 && initial_region.height > 0).then_some(CaptureSelection {
        source: DesktopCaptureSource::Window {
            window: id,
            region: initial_region,
            // A popup belongs to the chosen client's interaction and is
            // included, but is clipped to the fixed client-content shape.
            include_popups: true,
            chrome: Vec::new(),
        },
        outline: initial_region,
    })
}

pub(super) fn window_capture_at_pointer(state: &DesktopState) -> Option<CaptureSelection> {
    state
        .windows
        .iter()
        .rev()
        .find(|window| {
            window.mapped && window.presentation.shown && window.rectangle.contains(state.pointer)
        })
        .and_then(|window| window_capture(state, window.id))
}

pub(super) fn snip_capture_selection(
    state: &DesktopState,
    snip: &Snip,
    focused_window_for_keyboard: bool,
) -> Option<CaptureSelection> {
    if snip.kind == SnipKind::Picture {
        let outline = match snip.mode {
            SnipMode::Window if focused_window_for_keyboard => snip
                .focused_window
                .and_then(|focused| snip.windows.iter().find(|window| window.window == focused))
                .map(|window| window.capture_rectangle),
            _ => snip_capture_region(state, snip),
        }?;
        return Some(CaptureSelection {
            source: DesktopCaptureSource::DesktopRegion { region: outline },
            outline,
        });
    }
    match snip.mode {
        SnipMode::Window if focused_window_for_keyboard => state
            .focused_window
            .and_then(|window| window_capture(state, window)),
        SnipMode::Window => window_capture_at_pointer(state),
        _ => snip_capture_region(state, snip).map(|region| CaptureSelection {
            source: DesktopCaptureSource::DesktopRegion { region },
            outline: region,
        }),
    }
}

pub(super) fn snip_drag_rectangle(origin: Point, pointer: Point, outputs: &[Rect]) -> Option<Rect> {
    let bounds = desktop_bounds(outputs)?;
    let held = |value: f64, low: i32, high: i32| {
        value.clamp(f64::from(low), f64::from(high)).round() as i32
    };
    let left = held(origin.x.min(pointer.x), bounds.x, bounds.right());
    let right = held(origin.x.max(pointer.x), bounds.x, bounds.right());
    let top = held(origin.y.min(pointer.y), bounds.y, bounds.bottom());
    let bottom = held(origin.y.max(pointer.y), bounds.y, bounds.bottom());
    (right > left && bottom > top).then_some(Rect {
        x: left,
        y: top,
        width: right - left,
        height: bottom - top,
    })
}

/// What one key does while the tool stands open. Every key is answered here,
/// because the tool is modal; the ones without a meaning of their own are
/// swallowed rather than passed on to whatever is underneath the veil.
pub(super) fn handle_snip_key(
    state: &mut DesktopState,
    snip: &Snip,
    key: KeyPress,
) -> DesktopAction {
    // Modifiers are intentionally ignored so chords like Shift-Escape never trap the user in the
    // modal overlay; only the global shutdown chord is checked ahead of this handler.
    match key.evdev_code {
        ESCAPE_EVDEV_CODE | PRINT_EVDEV_CODE => close_snip(state),
        DIGIT_ONE_EVDEV_CODE => set_snip_mode(state, SnipMode::Region),
        DIGIT_TWO_EVDEV_CODE => set_snip_mode(state, SnipMode::Window),
        DIGIT_THREE_EVDEV_CODE => set_snip_mode(state, SnipMode::Screen),
        DIGIT_FOUR_EVDEV_CODE => set_snip_mode(state, SnipMode::Everything),
        DIGIT_FIVE_EVDEV_CODE => set_snip_kind(state, SnipKind::Picture),
        DIGIT_SIX_EVDEV_CODE => set_snip_kind(state, SnipKind::Video),
        DIGIT_SEVEN_EVDEV_CODE => set_snip_quality(state, RecordingQuality::Smaller),
        DIGIT_EIGHT_EVDEV_CODE => set_snip_quality(state, RecordingQuality::Balanced),
        DIGIT_NINE_EVDEV_CODE => set_snip_quality(state, RecordingQuality::High),
        MICROPHONE_EVDEV_CODE => toggle_snip_microphone(state),
        SYSTEM_AUDIO_EVDEV_CODE => toggle_snip_system(state),
        SNIP_CAMERA_EVDEV_CODE => toggle_snip_camera(state),
        RETURN_EVDEV_CODE | SPACE_EVDEV_CODE => {
            return take_snip(state, snip, snip_capture_selection(state, snip, true))
        }
        _ => {}
    }
    DesktopAction::None
}

pub(super) fn snip_capture_region(state: &DesktopState, snip: &Snip) -> Option<Rect> {
    snip_target(state, snip)
        .filter(|region| region.width >= SNIP_MIN_REGION && region.height >= SNIP_MIN_REGION)
}

/// Changes what the tool is about to copy. A mode change ends any drag under
/// way with it: the rectangle being dragged out belongs to the region mode,
/// and carrying it into another one would leave a selection nothing can end.
pub(super) fn set_snip_mode(state: &mut DesktopState, mode: SnipMode) {
    update_snip(state, |snip| {
        snip.mode = mode;
        snip.drag = None;
    });
}

/// Switches between picture and recording while intentionally preserving any in-progress drag
/// selection.
pub(super) fn set_snip_kind(state: &mut DesktopState, kind: SnipKind) {
    let frame = snip_state(state).map(|snip| snip.frame);
    update_snip(state, |snip| snip.kind = kind);
    if let (Some(frame), Some(held)) = (frame, state.appearance.held_desktop_frame.as_mut()) {
        if held.frame == frame {
            held.presented = kind == SnipKind::Picture;
        }
    }
}

/// Updates recording quality only when SnipKind::Video is active so hidden quality keys never
/// silently mutate settings.
pub(super) fn set_snip_quality(state: &mut DesktopState, quality: RecordingQuality) {
    if !snip_state(state).is_some_and(|snip| snip.kind == SnipKind::Video) {
        return;
    }
    update_snip(state, |snip| snip.quality = quality);
    update_persistent_state(state, |persistent| persistent.recording_quality = quality);
}

pub(super) fn toggle_snip_microphone(state: &mut DesktopState) {
    let sources = sound::capture_sources();
    if snip_state(state).is_some_and(|snip| {
        snip.kind == SnipKind::Video && (snip.microphone || microphone_capture_available(&sources))
    }) {
        update_snip(state, |snip| snip.microphone = !snip.microphone);
    }
}

pub(super) fn toggle_snip_camera(state: &mut DesktopState) {
    let available = camera_capture_available(state);
    if snip_state(state)
        .is_some_and(|snip| snip.kind == SnipKind::Video && (snip.camera || available))
    {
        update_snip(state, |snip| snip.camera = !snip.camera);
    }
}

pub(super) fn toggle_snip_system(state: &mut DesktopState) {
    let sources = sound::capture_sources();
    if snip_state(state).is_some_and(|snip| {
        snip.kind == SnipKind::Video && (snip.system || system_capture_available(&sources))
    }) {
        update_snip(state, |snip| snip.system = !snip.system);
    }
}

pub(super) fn handle_snip_press(
    state: &mut DesktopState,
    snip: &Snip,
    button: u32,
) -> DesktopAction {
    let pointer = state.pointer;
    if let Some(layout) = snip_layout(state, snip) {
        if layout.panel.contains(pointer) {
            for (mode, box_rectangle) in SnipMode::ALL.into_iter().zip(layout.modes) {
                if box_rectangle.contains(pointer) {
                    set_snip_mode(state, mode);
                    return DesktopAction::None;
                }
            }
            for (kind, box_rectangle) in SnipKind::ALL.into_iter().zip(layout.kinds) {
                if box_rectangle.contains(pointer) {
                    set_snip_kind(state, kind);
                    return DesktopAction::None;
                }
            }
            if let Some(recording) = &layout.recording {
                for (quality, box_rectangle) in
                    RecordingQuality::ALL.into_iter().zip(recording.qualities)
                {
                    if box_rectangle.contains(pointer) {
                        set_snip_quality(state, quality);
                        return DesktopAction::None;
                    }
                }
                if recording.microphone.contains(pointer) {
                    toggle_snip_microphone(state);
                    return DesktopAction::None;
                }
                if recording.system.contains(pointer) {
                    toggle_snip_system(state);
                    return DesktopAction::None;
                }
                if recording
                    .camera
                    .is_some_and(|camera| camera.contains(pointer))
                {
                    toggle_snip_camera(state);
                    return DesktopAction::None;
                }
            }
            if layout.cancel.contains(pointer) {
                close_snip(state);
            }
            // The toolbar swallows every other press inside it, so the panel
            // itself is never also a click on the screen behind it.
            return DesktopAction::None;
        }
    }
    match snip.mode {
        SnipMode::Region => {
            update_snip(state, |snip| {
                snip.drag = Some(SnipDrag {
                    button,
                    origin: pointer,
                });
            });
            DesktopAction::None
        }
        SnipMode::Window | SnipMode::Screen | SnipMode::Everything => {
            take_snip(state, snip, snip_capture_selection(state, snip, false))
        }
    }
}

/// Ends the drag the released button was holding: the selection it dragged out
/// is copied, and a drag too small to be a rectangle is dropped without
/// closing the tool, so a slipped click costs nothing but the click.
pub(super) fn finish_snip_drag(state: &mut DesktopState, snip: &Snip) -> DesktopAction {
    match snip_capture_region(state, snip) {
        Some(_) => take_snip(state, snip, snip_capture_selection(state, snip, false)),
        None => {
            update_snip(state, |snip| snip.drag = None);
            DesktopAction::None
        }
    }
}

/// Every drawable and clickable box of the snipping toolbar. Drawing and hit
/// testing share one layout, exactly as the settings and calendar panels do.
pub(super) struct SnipLayout {
    pub(super) panel: Rect,
    /// One box per entry of `SnipMode::ALL`, in that order.
    pub(super) modes: [Rect; 4],
    /// One box per entry of `SnipKind::ALL`, in that order, standing in a
    /// group of their own: what the tool is pointed at and what it makes of it
    /// are two choices, and a row that ran all six together would read as one.
    pub(super) kinds: [Rect; 2],
    /// Present only in Video mode so Picture mode omits irrelevant quality/audio controls rather
    /// than showing disabled buttons.
    pub(super) recording: Option<SnipRecordingLayout>,
    pub(super) cancel: Rect,
    pub(super) status: Rect,
    pub(super) hint: Rect,
}

/// The boxes the toolbar carries only while it is set to record: one per entry
/// of `RecordingQuality::ALL`, in that order, the two audio consents and,
/// while a camera is there to offer, the camera beside them.
pub(super) struct SnipRecordingLayout {
    pub(super) qualities: [Rect; 3],
    pub(super) microphone: Rect,
    pub(super) system: Rect,
    pub(super) camera: Option<Rect>,
}

pub(super) const SNIP_CANCEL_LABEL: &str = "Cancel";

pub(super) const fn snip_button_rows(kind: SnipKind) -> i32 {
    match kind {
        SnipKind::Picture => 2,
        SnipKind::Video => 4,
    }
}

/// Width (620) accommodates the widest mode hint so mode switches never shift buttons under the
/// pointer; height grows only downwards for recording rows.
pub(super) fn snip_panel_size(kind: SnipKind) -> (i32, i32) {
    let rows = snip_button_rows(kind);
    (
        620,
        SNIP_PADDING * 2
            + SNIP_BUTTON_HEIGHT * rows
            + SNIP_BUTTON_GAP * (rows - 1)
            + SNIP_HINT_GAP * 2
            + body_font().line_height * 2,
    )
}

/// Returns None if the screen lacks room or a drag is active (keyboard shortcuts still work);
/// hiding during drag prevents occluding the selection and blocks ghost clicks since drawing and
/// hit-testing share this layout.
pub(super) fn snip_layout(state: &DesktopState, snip: &Snip) -> Option<SnipLayout> {
    if snip.drag.is_some() {
        return None;
    }
    // The height determines both whether the toolbar fits and which
    // pointer presses enable a camera or audio source.
    let _trusted = seeddesk_ui::appearance::TrustedSurface::enter();
    let output = state.outputs.get(snip.output).copied()?;
    let (preferred_width, preferred_height) = snip_panel_size(SnipKind::Video);
    if output.width < 96 || output.height < 130 {
        return None;
    }
    let outer_margin = SNIP_TOOLBAR_MARGIN.min(8.max(output.width / 80));
    let width = preferred_width.min(output.width - outer_margin * 2);
    let compact = output.height < preferred_height + SNIP_TOOLBAR_MARGIN * 2;
    let padding = if compact { 4 } else { SNIP_PADDING };
    let gap = if compact { 3 } else { SNIP_BUTTON_GAP };
    let row_height = if compact { 21 } else { SNIP_BUTTON_HEIGHT };
    let hint_gap = if compact { 3 } else { SNIP_HINT_GAP };
    let body = |rows: i32| {
        padding * 2
            + row_height * rows
            + gap * (rows - 1)
            + hint_gap * 2
            + body_font().line_height * 2
    };
    // Checks fit against the taller Video height even in Picture mode so switching to Video never
    // makes the toolbar vanish.
    let tallest = body(snip_button_rows(SnipKind::Video));
    if tallest > output.height {
        return None;
    }
    let height = body(snip_button_rows(snip.kind));
    // The panel hangs from where the tallest of it would stand, so leaving the
    // recording rows out shortens it downwards and moves nothing above them:
    // the Picture button stays exactly under the pointer that just clicked it.
    let panel = Rect {
        x: output.x + (output.width - width) / 2,
        y: output.y + (output.height - tallest).clamp(0, SNIP_TOOLBAR_MARGIN),
        width,
        height,
    };
    let row = |y: i32, count: usize| {
        let available = panel.width - padding * 2 - gap * (i32::try_from(count).unwrap_or(1) - 1);
        let cell = available / i32::try_from(count).unwrap_or(1).max(1);
        (0..count)
            .map(|index| {
                let index = i32::try_from(index).unwrap_or(0);
                let x = panel.x + padding + index * (cell + gap);
                let right = if usize::try_from(index).ok() == Some(count - 1) {
                    panel.right() - padding
                } else {
                    x + cell
                };
                Rect {
                    x,
                    y,
                    width: right - x,
                    height: row_height,
                }
            })
            .collect::<Vec<_>>()
    };
    let mut y = panel.y + padding;
    let modes: [Rect; 4] = row(y, 4).try_into().expect("four target controls");
    y += row_height + gap;
    let kind_row = row(y, 3);
    let kinds = [kind_row[0], kind_row[1]];
    let cancel = kind_row[2];
    y += row_height;
    let mut recording = None;
    if snip.kind == SnipKind::Video {
        y += gap;
        let qualities: [Rect; 3] = row(y, 3).try_into().expect("three quality controls");
        y += row_height + gap;
        // The camera stands beside the two sounds only while it can be
        // chosen, or is chosen: what is drawn is what can be chosen.
        let camera = snip.camera || camera_capture_available(state);
        let audio = row(y, if camera { 3 } else { 2 });
        y += row_height;
        recording = Some(SnipRecordingLayout {
            qualities,
            microphone: audio[0],
            system: audio[1],
            camera: camera.then(|| audio[2]),
        });
    }
    y += hint_gap;
    let status = Rect {
        x: panel.x + padding,
        y,
        width: panel.width - padding * 2,
        height: body_font().line_height,
    };
    let hint = Rect {
        x: panel.x + padding,
        y: y + body_font().line_height + hint_gap,
        width: panel.width - padding * 2,
        height: body_font().line_height,
    };
    Some(SnipLayout {
        panel,
        modes,
        kinds,
        recording,
        cancel,
        status,
        hint,
    })
}

pub(super) fn audio_loss_text(loss: &DesktopCaptureAudioLoss) -> String {
    let source = match loss.source {
        DesktopCaptureAudioSource::Microphone => "Microphone",
        DesktopCaptureAudioSource::System => "System sound",
    };
    let millis = loss.from_millis;
    format!(
        "{source} was lost from {}:{:02}.{:03} into the recording.",
        millis / 60_000,
        millis / 1000 % 60,
        millis % 1000
    )
}

pub(super) fn queue_media_warning(
    generation: &mut GenerationState,
    output: usize,
    capture: Option<u64>,
    lines: Vec<String>,
) {
    if generation.media_warnings.is_empty() {
        // A press in the application before this warning existed belongs to
        // that application, even if its release lands on a new button.
        generation.media_warning_press = None;
    }
    let id = generation.next_media_warning;
    generation.next_media_warning = id.wrapping_add(1);
    generation.media_warnings.push(MediaWarning {
        id,
        output,
        capture,
        lines,
    });
}

pub(super) fn recording_audio_lost(
    state: &mut DesktopState,
    capture: u64,
    loss: DesktopCaptureAudioLoss,
) {
    if !generation_state(state)
        .recording
        .as_ref()
        .is_some_and(|recording| recording.capture == capture && !recording.finalizing)
    {
        return;
    };
    update_generation_state(state, |generation| {
        let recording = generation.recording.as_mut().unwrap();
        if recording
            .audio_lost
            .iter()
            .any(|old| old.source == loss.source)
        {
            return;
        }
        recording.audio_lost.push(loss);
        let mut lines = vec!["An audio source stopped recording. Video continues.".to_owned()];
        lines.extend(recording.audio_lost.iter().map(audio_loss_text));
        if let Some(warning) = generation
            .media_warnings
            .iter_mut()
            .find(|warning| warning.capture == Some(capture))
        {
            warning.lines = lines;
        } else {
            let output = recording.output;
            queue_media_warning(generation, output, Some(capture), lines);
        }
    });
}

pub(super) fn media_warning_layout(state: &DesktopState) -> Option<(usize, Rect, Rect, Rect)> {
    if matches!(
        InteractionRoute::of(state).pointer(),
        InteractionOwner::Lock
            | InteractionOwner::Authentication
            | InteractionOwner::DisplayConfirmation
            | InteractionOwner::PortalConsent
            | InteractionOwner::Print
            | InteractionOwner::ShortcutPrompt
    ) {
        return None;
    }
    let warning = generation_state(state).media_warnings.first()?.clone();
    let _trusted = seeddesk_ui::appearance::TrustedSurface::enter();
    let output = warning.output.min(state.outputs.len().checked_sub(1)?);
    let panel = shutdown_panel(state.outputs[output], 620, 300)?;
    let keep = Rect {
        x: panel.x + 20,
        y: panel.bottom() - 54,
        width: (panel.width - 60) / 2,
        height: 34,
    };
    let stop = Rect {
        x: keep.right() + 20,
        ..keep
    };
    Some((output, panel, keep, stop))
}

pub(super) fn media_warning_button(
    state: &mut DesktopState,
    button: u32,
    pressed: bool,
) -> Option<DesktopAction> {
    let (_, _, keep, stop_rect) = media_warning_layout(state)?;
    let warning = generation_state(state).media_warnings.first()?.clone();
    if button != PRIMARY_POINTER_BUTTON {
        return Some(DesktopAction::None);
    }
    if pressed {
        let selected = if keep.contains(state.pointer) {
            Some(false)
        } else if warning.capture.is_some() && stop_rect.contains(state.pointer) {
            Some(true)
        } else {
            None
        };
        update_generation_state(state, |generation| {
            generation.media_warning_press = selected.map(|stop| (warning.id, stop))
        });
        return Some(DesktopAction::None);
    }
    let held = generation_state(state).media_warning_press;
    update_generation_state(state, |generation| generation.media_warning_press = None);
    let Some((_, stop)) = held.filter(|(id, _)| *id == warning.id) else {
        return Some(DesktopAction::None);
    };
    let released_on = if stop {
        stop_rect.contains(state.pointer)
    } else {
        keep.contains(state.pointer)
    };
    if !released_on {
        return Some(DesktopAction::None);
    }
    update_generation_state(state, |generation| {
        generation.media_warnings.remove(0);
    });
    Some(
        if stop
            && warning.capture.is_some_and(|capture| {
                generation_state(state)
                    .recording
                    .as_ref()
                    .is_some_and(|recording| recording.capture == capture)
            })
        {
            stop_recording(state)
        } else {
            DesktopAction::None
        },
    )
}

pub(super) fn push_media_warning(elements: &mut Vec<SolidSceneElement>, state: &DesktopState) {
    let Some((output, panel, keep, stop)) = media_warning_layout(state) else {
        return;
    };
    let generation = generation_state(state);
    let warning = &generation.media_warnings[0];
    let grid = OutputGrid::of(state, output);
    let theme = shell_theme();
    skin::dialog(
        &mut ScenePainter::solids(elements, grid).claiming(Claim::Ground),
        &theme,
        area(panel),
        &plate_look(
            panel_control_rgba(),
            notification_critical_rgba(),
            Rounding::Large,
            Lift::Panel,
        ),
    );
    let button = shell_look()
        .rest(ink(panel_control_hover_rgba()))
        .corners(shell_corners(Rounding::Small));
    let mut y = panel.y + 24;
    for text in &warning.lines {
        for line in wrapped_words(detail_font(), text, panel.width - 40, 2) {
            push_text(
                elements,
                grid,
                detail_font(),
                &line,
                panel.x + 20,
                y,
                text_rgba(),
            );
            y += 24;
        }
    }
    skin::button(
        &mut ScenePainter::solids(elements, grid).claiming(Claim::Ground),
        &theme,
        area(keep),
        &button,
        skin::State::REST,
    );
    push_button_label(
        elements,
        grid,
        if warning.capture.is_some() {
            "Keep recording"
        } else {
            "Close"
        },
        keep,
        text_rgba(),
    );
    if warning.capture.is_some() {
        skin::button(
            &mut ScenePainter::solids(elements, grid).claiming(Claim::Ground),
            &theme,
            area(stop),
            &button,
            skin::State::REST,
        );
        push_button_label(elements, grid, "Stop recording", stop, text_rgba());
    }
}

// This worker probes and joins media off the desktop's request thread. Its
// queue is process-local: replacement starts a new scan, and the on-disk lease
// keeps both scans away from a recorder or another recovery already running.
#[derive(Default)]
struct RecordingRecoveryWorker {
    started: bool,
    rescan: bool,
    report_empty: bool,
    receiver: Option<std::sync::mpsc::Receiver<anyhow::Result<ValidatedRecovery>>>,
    drafts: std::collections::VecDeque<(
        String,
        RecoveredDraftMetadata,
        seeddesk_core::recording_store::VideoDestination,
    )>,
}
thread_local! {
    static RECORDING_RECOVERY: std::cell::RefCell<RecordingRecoveryWorker> = std::cell::RefCell::new(RecordingRecoveryWorker {
        // Unit tests inject recovery results; native tests exercise the real scan.
        started: cfg!(test),
        ..RecordingRecoveryWorker::default()
    });
}

pub(super) fn announce_recording_recovery(
    state: &mut DesktopState,
    recovered: usize,
    unreadable: usize,
    kept: usize,
) {
    if recovered == 0 && unreadable == 0 && kept == 0 {
        return;
    }
    let mut lines = vec![format!(
        "Recovered {recovered} recordings; {unreadable} unreadable."
    )];
    if unreadable > 0 {
        lines.push(
            "Unreadable recordings are kept in recordings/unfinished/ until you discard them."
                .into(),
        );
    }
    if kept > 0 {
        lines.push(format!("{kept} recordings kept, could not be finished. Check free space and open the snipping tool to retry."));
    }
    let output = state
        .outputs
        .iter()
        .position(|output| output.contains(state.pointer))
        .unwrap_or(0);
    update_generation_state(state, |generation| {
        queue_media_warning(generation, output, None, lines)
    });
}

pub(super) fn poll_recording_recovery(state: &mut DesktopState) -> DesktopAction {
    if generation_state(state).recording.is_some()
        || !generation_state(state).recording_save.is_empty()
        || RECORDING_METADATA.with(|lane| !lane.borrow().pending.is_empty())
    {
        return DesktopAction::None;
    }
    RECORDING_RECOVERY.with(|worker| {
        let mut worker = worker.borrow_mut();
        if !worker.started {
            let Some(home) = session_home().map(Path::to_path_buf) else {
                return DesktopAction::None;
            };
            let (send, receive) = std::sync::mpsc::channel();
            if std::thread::Builder::new()
                .name("recording-recovery".into())
                .spawn(move || {
                    let _ = send.send(
                        seeddesk_core::recording_store::recover(&home)
                            .map(|result| validate_recovery(&home, result)),
                    );
                })
                .is_ok()
            {
                worker.started = true;
                worker.receiver = Some(receive);
            }
        }
        if let Some(result) =
            worker
                .receiver
                .as_ref()
                .and_then(|receiver| match receiver.try_recv() {
                    Ok(result) => Some(result),
                    Err(std::sync::mpsc::TryRecvError::Empty) => None,
                    Err(std::sync::mpsc::TryRecvError::Disconnected) => Some(Err(anyhow::anyhow!(
                        "Recording recovery stopped before SeedDesk could confirm the result."
                    ))),
                })
        {
            worker.receiver = None;
            match result {
                Ok(result) => {
                    if !worker.rescan && std::mem::take(&mut worker.report_empty)
                        && result.drafts.is_empty() && result.unreadable == 0 && result.kept == 0
                    {
                        let output = state.outputs.iter().position(|r| r.contains(state.pointer)).unwrap_or(0);
                        update_generation_state(state, |generation| {
                            queue_media_warning(generation, output, None, vec![
                                "No completed recording was recovered. Any unfinished draft is kept for a later retry.".to_owned(),
                            ]);
                        });
                    }
                    announce_recording_recovery(
                        state,
                        result.drafts.len(),
                        result.unreadable,
                        result.kept,
                    );
                    worker.drafts.extend(result.drafts);
                }
                Err(error) => {
                    eprintln!("recording_recovery_failed error={error:#}");
                    let output = state
                        .outputs
                        .iter()
                        .position(|r| r.contains(state.pointer))
                        .unwrap_or(0);
                    update_generation_state(state, |generation| {
                        queue_media_warning(
                            generation,
                            output,
                            None,
                            vec!["Recording recovery did not finish. The recordings are kept. Open the recording controls again to try again.".into()],
                        )
                    });
                }
            }
        }
        if let Some((draft, metadata, destination)) = worker.drafts.pop_front() {
            let filename = default_recording_filename(state);
            let (job, action) = save_recording_draft_to(state, draft, filename, None, Some(destination));
            update_generation_state(state, |generation| {
                if let Some(save) = generation
                    .recording_save
                    .iter_mut()
                    .find(|save| Some(save.job) == job)
                {
                    save.audio_lost = metadata.audio_lost;
                }
            });
            return action;
        }
        if worker.receiver.is_none() && worker.rescan {
            worker.rescan = false;
            worker.started = cfg!(test);
        }
        DesktopAction::None
    })
}

pub(super) fn retry_recording_recovery() {
    RECORDING_RECOVERY.with(|worker| {
        let mut worker = worker.borrow_mut();
        if worker.receiver.is_none() && worker.drafts.is_empty() {
            worker.started = cfg!(test);
        } else {
            worker.rescan = true;
        }
    });
}

#[cfg(test)]
pub(super) fn supply_recording_recovery(result: seeddesk_core::recording_store::Recovery) {
    let (send, receive) = std::sync::mpsc::channel();
    send.send(Ok(validate_recovery(session_home().unwrap(), result)))
        .unwrap();
    RECORDING_RECOVERY.with(|worker| {
        *worker.borrow_mut() = RecordingRecoveryWorker {
            started: true,
            rescan: false,
            report_empty: false,
            receiver: Some(receive),
            drafts: std::collections::VecDeque::new(),
        };
    });
}

pub(super) struct ValidatedRecovery {
    drafts: Vec<(
        String,
        RecoveredDraftMetadata,
        seeddesk_core::recording_store::VideoDestination,
    )>,
    unreadable: usize,
    kept: usize,
}
fn validate_recovery(
    home: &Path,
    result: seeddesk_core::recording_store::Recovery,
) -> ValidatedRecovery {
    let directory = RECORDING_DRAFT_COMPONENTS
        .iter()
        .fold(home.to_path_buf(), |path, component| path.join(component));
    let mut unreadable = result.unreadable;
    let mut kept = result.kept;
    let mut drafts = result
        .drafts
        .into_iter()
        .filter_map(|path| {
            let draft = path.into_os_string().into_string().ok();
            let Some(draft) = draft else {
                unreadable += 1;
                return None;
            };
            let Some((stamp, _, metadata, _)) = recovered_recording_metadata_in(&draft, &directory)
            else {
                unreadable += 1;
                return None;
            };
            match seeddesk_core::recording_store::video_destination_for_draft(
                home,
                Path::new(&draft),
            ) {
                Ok(destination) => Some((stamp, draft, metadata, destination)),
                Err(_) => {
                    kept += 1;
                    None
                }
            }
        })
        .collect::<Vec<_>>();
    drafts.sort_by_key(|(stamp, _, _, _)| std::cmp::Reverse(*stamp));
    ValidatedRecovery {
        drafts: drafts
            .into_iter()
            .map(|(_, draft, metadata, destination)| (draft, metadata, destination))
            .collect(),
        unreadable,
        kept,
    }
}

struct RecordingCompletion {
    recording: Recording,
    frames: u64,
    outcome: DesktopCaptureOutcome,
    audio_lost: Vec<DesktopCaptureAudioLoss>,
}
type CompletedRecordingMetadata = (
    RecoveredDraftMetadata,
    RecordingQuality,
    Result<seeddesk_core::recording_store::VideoDestination, String>,
);
type RecordingLaneAnswer = (
    Option<CompletedRecordingMetadata>,
    Option<seeddesk_core::recording_store::VideoFolderProblem>,
);
type RecordingMetadataResult = (u64, RecordingLaneAnswer);
#[derive(Default)]
struct RecordingMetadataLane {
    sender: Option<std::sync::mpsc::Sender<(u64, String, PathBuf)>>,
    receiver: Option<std::sync::mpsc::Receiver<RecordingMetadataResult>>,
    pending: BTreeMap<u64, RecordingCompletion>,
    #[cfg(test)]
    requests: VecDeque<(u64, String, PathBuf)>,
    #[cfg(test)]
    answers: Option<std::sync::mpsc::Sender<RecordingMetadataResult>>,
}
thread_local! { static RECORDING_METADATA: RefCell<RecordingMetadataLane> = RefCell::new(RecordingMetadataLane::default()); }
fn submit_recording_completion(
    state: &mut DesktopState,
    recording: Recording,
    frames: u64,
    outcome: DesktopCaptureOutcome,
    audio_lost: Vec<DesktopCaptureAudioLoss>,
) -> DesktopAction {
    let Some(directory) = recording_draft_directory() else {
        return DesktopAction::None;
    };
    let capture = recording.capture;
    let refused_recording = recording.clone();
    let refused_audio = audio_lost.clone();
    let accepted = RECORDING_METADATA.with(|held| {
        let lane = &mut *held.borrow_mut();
        if lane.pending.contains_key(&capture) {
            return false;
        }
        #[cfg(not(test))]
        {
            if lane.sender.is_none() {
                let (sender, requests) = std::sync::mpsc::channel::<(u64, String, PathBuf)>();
                let (answers, receiver) = std::sync::mpsc::sync_channel(1);
                if std::thread::Builder::new()
                    .name("recording-metadata".into())
                    .spawn(move || {
                        while let Ok((id, draft, directory)) = requests.recv() {
                            if answers
                                .send((id, recording_lane_answer(&draft, &directory)))
                                .is_err()
                            {
                                break;
                            }
                        }
                    })
                    .is_err()
                {
                    return false;
                }
                lane.sender = Some(sender);
                lane.receiver = Some(receiver);
            }
            if lane
                .sender
                .as_ref()
                .unwrap()
                .send((capture, recording.path.clone(), directory))
                .is_err()
            {
                return false;
            }
        }
        #[cfg(test)]
        {
            assert!(
                lane.sender.is_none(),
                "test requests never spawn a metadata worker"
            );
            if lane.answers.is_none() {
                let (answers, receiver) = std::sync::mpsc::channel();
                lane.answers = Some(answers);
                lane.receiver = Some(receiver);
            }
            lane.requests
                .push_back((capture, recording.path.clone(), directory));
        }
        lane.pending.insert(
            capture,
            RecordingCompletion {
                recording,
                frames,
                outcome,
                audio_lost,
            },
        );
        true
    });
    if accepted {
        update_generation_state(state, |generation| {
            if generation
                .recording
                .as_ref()
                .is_some_and(|recording| recording.capture == capture)
            {
                generation.recording = None;
            }
        });
        request_wake(state, 200_000);
        DesktopAction::None
    } else {
        finish_recording_metadata(
            state,
            refused_recording,
            frames,
            outcome,
            refused_audio,
            (None, None),
        )
    }
}
pub(super) fn poll_recording_metadata(state: &mut DesktopState) -> DesktopAction {
    let finished = RECORDING_METADATA.with(|held| {
        let lane = &mut *held.borrow_mut();
        let result = lane
            .receiver
            .as_ref()
            .and_then(|receiver| match receiver.try_recv() {
                Ok(result) => Some(result),
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    lane.pending.keys().next().map(|id| (*id, (None, None)))
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => None,
            });
        result
            .and_then(|(id, metadata)| lane.pending.remove(&id).map(|context| (context, metadata)))
    });
    if let Some((context, metadata)) = finished {
        return finish_recording_metadata(
            state,
            context.recording,
            context.frames,
            context.outcome,
            context.audio_lost,
            metadata,
        );
    }
    DesktopAction::None
}
pub(super) fn recording_metadata_pending() -> bool {
    RECORDING_METADATA.with(|lane| !lane.borrow().pending.is_empty())
}
pub(super) fn recording_workers_wake(state: &mut DesktopState) {
    if RECORDING_METADATA.with(|lane| !lane.borrow().pending.is_empty())
        || RECORDING_RECOVERY.with(|worker| worker.borrow().receiver.is_some())
    {
        request_wake(state, 200_000);
    }
}

#[cfg(test)]
pub(super) fn complete_recording_metadata(state: &mut DesktopState) -> DesktopAction {
    let mut actions = Vec::new();
    loop {
        let request = RECORDING_METADATA.with(|held| held.borrow_mut().requests.pop_front());
        let Some((capture, draft, directory)) = request else {
            break;
        };
        let metadata = recording_lane_answer(&draft, &directory);
        RECORDING_METADATA.with(|held| {
            held.borrow()
                .answers
                .as_ref()
                .unwrap()
                .send((capture, metadata))
                .unwrap()
        });
        actions.push(poll_recording_metadata(state));
    }
    desktop_actions(actions)
}

#[cfg(test)]
pub(super) fn hold_recording_metadata(
    state: &mut DesktopState,
    frames: u64,
) -> std::sync::mpsc::Sender<RecordingMetadataResult> {
    let capture = generation_state(state).recording.as_ref().unwrap().capture;
    assert_eq!(
        finish_recording(
            state,
            capture,
            frames,
            DesktopCaptureOutcome::Completed,
            Vec::new()
        ),
        DesktopAction::None
    );
    RECORDING_METADATA.with(|held| {
        let lane = &mut *held.borrow_mut();
        lane.requests.retain(|(id, _, _)| *id != capture);
        lane.answers.as_ref().unwrap().clone()
    })
}
#[cfg(test)]
pub(super) fn hold_recording_recovery() -> std::sync::mpsc::Sender<anyhow::Result<ValidatedRecovery>>
{
    let (sender, receiver) = std::sync::mpsc::channel();
    RECORDING_RECOVERY.with(|held| {
        *held.borrow_mut() = RecordingRecoveryWorker {
            started: true,
            receiver: Some(receiver),
            drafts: VecDeque::new(),
            ..RecordingRecoveryWorker::default()
        }
    });
    sender
}
