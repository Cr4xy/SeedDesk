use super::*;

// Print holds the captured frame (unshown) until the broker writes the chosen region to the picture
// saver's file so clipboard and file match. The saver then names the file and its exit triggers the
// saved/failed notice (clipboard copy remains on failure).

/// The notice's actions, in the order it shows them.
pub(super) const SCREENSHOT_EDIT_ACTION: &str = "edit";
pub(super) const SCREENSHOT_SHOW_ACTION: &str = "show";
pub(super) const SCREENSHOT_NOTICE_ACTIONS: [&str; 2] =
    [SCREENSHOT_EDIT_ACTION, SCREENSHOT_SHOW_ACTION];
const MAX_SCREENSHOT_PATH_BYTES: usize = 4096;
/// How long a saved picture's notice stays on the screen: as long as an
/// ordinary notification that names no timeout of its own.
pub(super) const SCREENSHOT_POPUP_SECONDS: u32 = 8;

const NOT_SAVED: &str =
    "The picture was copied, but it could not be saved in the Screenshots folder of Pictures.";

/// Starts saving the copied region of `snip`'s held frame, keeping the frame held (unshown) for the
/// saver. Returns `None` if no display is available to launch on, in which case the caller must
/// release the frame.
pub(super) fn begin_picture_save(
    state: &mut DesktopState,
    snip: &Snip,
    region: Rect,
) -> DesktopAction {
    if generation_state(state).picture_save.is_some() {
        return DesktopAction::None;
    }
    let Some(output) = state.outputs.first().copied() else {
        return DesktopAction::None;
    };
    let mut action = launch_application(
        PICTURE_SAVER_APPLICATION_ID,
        Rect {
            x: output.x,
            y: output.y,
            width: 1,
            height: 1,
        },
        LaunchSize::Program,
        BTreeMap::from([(
            PICTURE_NAME_PARAMETER.to_owned(),
            capture_file_stem(state, "picture").into_bytes(),
        )]),
    );
    // The saver opens no window: it is owed no placeholder and no focus.
    if let DesktopAction::LaunchApplication {
        activation_source, ..
    } = &mut action
    {
        *activation_source = LaunchActivationSource::Background;
    }
    let capture = generation_state(state).next_capture.max(1);
    update_generation_state(state, |generation| {
        generation.next_capture = capture.saturating_add(1);
        generation.picture_save = Some(PictureSave {
            frame: snip.frame,
            region,
            capture,
            output: snip.output,
            phase: PictureSavePhase::Starting,
            saved: None,
        });
    });
    // Print does nothing until this save ends. It begins before the copy
    // reaches the clipboard and before the broker starts the saver, so a
    // reader of the journal knows of it as soon as of the copy.
    eprintln!("picture_save_started capture={capture}");
    state.appearance.held_desktop_frame = Some(HeldDesktopFrame {
        frame: snip.frame,
        presented: false,
    });
    action
}

fn answer(request: u64, saved: bool) -> DesktopAction {
    json_service_reply(request, serde_json::json!({ "saved": saved }))
}

/// The saver's one request: write the held picture into the file it hands
/// over. Only the saver this desktop started may ask, only with a file, and
/// only while its picture is waiting.
pub(super) fn handle_picture_save_request(
    state: &mut DesktopState,
    request: u64,
    source: DesktopServiceRequestSource,
    application_id: &str,
    body: &[u8],
    descriptor: bool,
) -> DesktopAction {
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Call {
        service: String,
        version: u64,
        /// Present only in the saver's second request, which says where the
        /// written picture went.
        #[serde(default)]
        named: Option<String>,
        #[serde(default)]
        thumbnail: Option<notifications::NotificationIcon>,
    }
    let call = serde_json::from_slice::<Call>(body).ok();
    if let Some(Call {
        named: Some(path),
        thumbnail,
        ..
    }) = call.as_ref().filter(|call| {
        call.service == PICTURE_SAVE_SERVICE && call.version == PICTURE_SAVE_SERVICE_VERSION
    }) {
        let named = source == DesktopServiceRequestSource::Application
            && application_id == PICTURE_SAVER_APPLICATION_ID
            && !descriptor
            && valid_screenshot_path(path.as_bytes())
            && generation_state(state)
                .picture_save
                .as_ref()
                .is_some_and(|save| save.phase == PictureSavePhase::Naming && save.saved.is_none());
        if named {
            // A thumbnail the notice could not show is left out, not the notice.
            let thumbnail = thumbnail.clone().filter(|icon| icon.bitmap().is_some());
            update_generation_state(state, |generation| {
                if let Some(save) = generation.picture_save.as_mut() {
                    save.saved = Some(SavedPicture {
                        path: path.as_bytes().to_vec(),
                        thumbnail,
                    });
                }
            });
        }
        return answer(request, named);
    }
    let save = generation_state(state).picture_save.clone();
    let Some(save) = save.filter(|save| {
        source == DesktopServiceRequestSource::Application
            && application_id == PICTURE_SAVER_APPLICATION_ID
            && descriptor
            && call.as_ref().is_some_and(|call| {
                call.service == PICTURE_SAVE_SERVICE && call.version == PICTURE_SAVE_SERVICE_VERSION
            })
            && save.phase == PictureSavePhase::Starting
            && state.appearance.held_desktop_frame == save.held_frame()
    }) else {
        return answer(request, false);
    };
    update_generation_state(state, |generation| {
        if let Some(save) = generation.picture_save.as_mut() {
            save.phase = PictureSavePhase::Writing { request };
        }
    });
    DesktopAction::CaptureHeldRegion {
        capture: save.capture,
        frame: save.frame,
        region: save.region,
        request,
        format: ClipboardImageFormat::Png,
    }
}

/// The broker has written, or failed to write, the picture's file. The held
/// frame has served its purpose either way.
pub(super) fn picture_image_captured(
    state: &mut DesktopState,
    capture: u64,
    outcome: DesktopCaptureOutcome,
) -> Option<DesktopAction> {
    let save = generation_state(state)
        .picture_save
        .clone()
        .filter(|save| save.capture == capture)?;
    let PictureSavePhase::Writing { request } = save.phase else {
        return None;
    };
    let written = outcome == DesktopCaptureOutcome::Completed;
    release_picture_frame(state, &save);
    update_generation_state(state, |generation| {
        if written {
            if let Some(save) = generation.picture_save.as_mut() {
                save.phase = PictureSavePhase::Naming;
            }
        } else {
            generation.picture_save = None;
            queue_media_warning(generation, save.output, None, vec![NOT_SAVED.to_owned()]);
        }
    });
    if !written {
        eprintln!("picture_save_ended capture={} saved=false", save.capture);
    }
    Some(answer(request, written))
}

/// Aborts in-flight Starting/writing saves when the lock curtain rises so no pre-lock frame stays
/// held, keeping the clipboard copy and returning any pending write request to refuse via
/// `picture_save_refused`. Already-written saves awaiting naming are left alone.
pub(super) fn end_picture_save_at_curtain(state: &mut DesktopState) -> Option<u64> {
    let save = generation_state(state).picture_save.clone()?;
    let request = match save.phase {
        PictureSavePhase::Starting => None,
        PictureSavePhase::Writing { request } => Some(request),
        PictureSavePhase::Naming => return None,
    };
    release_picture_frame(state, &save);
    update_generation_state(state, |generation| {
        generation.picture_save = None;
        queue_media_warning(generation, save.output, None, vec![NOT_SAVED.to_owned()]);
    });
    eprintln!("picture_save_ended capture={} saved=false", save.capture);
    request
}

pub(super) fn picture_save_refused(request: u64) -> DesktopAction {
    answer(request, false)
}

/// The saver has ended, or never started. Only a saver that ended well after
/// its picture was written has saved it.
pub(super) fn picture_saver_ended(state: &mut DesktopState, application_id: &str, succeeded: bool) {
    if application_id != PICTURE_SAVER_APPLICATION_ID {
        return;
    }
    let Some(save) = generation_state(state).picture_save.clone() else {
        return;
    };
    release_picture_frame(state, &save);
    let saved = succeeded && save.phase == PictureSavePhase::Naming;
    update_generation_state(state, |generation| {
        generation.picture_save = None;
        if !saved {
            queue_media_warning(generation, save.output, None, vec![NOT_SAVED.to_owned()]);
        }
    });
    eprintln!("picture_save_ended capture={} saved={saved}", save.capture);
    if let Some(picture) = save.saved.filter(|_| saved) {
        report_saved_picture(state, picture);
    }
}

fn report_saved_picture(state: &mut DesktopState, picture: SavedPicture) {
    let name = Path::new(OsStr::from_bytes(&picture.path))
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    let creation = uuid::Uuid::new_v4().simple().to_string();
    let notification = notifications::PublishedNotification {
        key: notifications::NotificationKey {
            instance: creation.clone(),
            id: 1,
        },
        app_name: "SeedDesk".into(),
        desktop_entry: None,
        summary: ui_static("Screenshot saved").to_owned(),
        body: ui_format(
            "{name} is in the Screenshots folder of Pictures and on the clipboard.",
            &[("name", &name)],
        ),
        urgency: 1,
        icon: picture.thumbnail,
        actions: vec![
            notifications::NotificationAction {
                key: SCREENSHOT_EDIT_ACTION.to_owned(),
                label: ui_static("Edit").to_owned(),
            },
            notifications::NotificationAction {
                key: SCREENSHOT_SHOW_ACTION.to_owned(),
                label: ui_static("Show in folder").to_owned(),
            },
        ],
    };
    let key = notification.key.clone();
    let origin = NotificationOrigin::Screenshot {
        creation,
        path: picture.path,
    };
    // The newest picture's notice replaces the one before it, whose count
    // would otherwise be lost and leave it standing in the history.
    update_generation_state(state, retire_screenshot_notices);
    if !publish_owned_notice(state, notification, origin) {
        eprintln!("picture_notice_refused");
        return;
    }
    update_generation_state(state, |generation| {
        generation.screenshot_popup = Some(ScreenshotPopup {
            key,
            seconds: SCREENSHOT_POPUP_SECONDS,
        });
    });
}

/// Decrements the screenshot notice's 1s timer and removes it from both screen and history when
/// expired so repeated screenshots do not bury other notices.
pub(super) fn age_screenshot_popup(state: &mut DesktopState) {
    if generation_state(state).screenshot_popup.is_none() {
        return;
    }
    update_generation_state(state, |generation| {
        let Some(popup) = generation.screenshot_popup.as_mut() else {
            return;
        };
        popup.seconds = popup.seconds.saturating_sub(1);
        if popup.seconds == 0 {
            retire_screenshot_notices(generation);
        }
    });
}

/// Takes every saved picture's notice off the screen and out of the history,
/// keeping an open history's selection on a row that still exists.
fn retire_screenshot_notices(generation: &mut GenerationState) {
    generation.screenshot_popup = None;
    while let Some(index) = generation
        .notifications
        .items
        .iter()
        .position(|record| matches!(record.origin, NotificationOrigin::Screenshot { .. }))
    {
        generation.notifications.remove(index);
    }
    if let Some(center) = generation.notification_center.as_mut() {
        let count = generation.notifications.items.len();
        center.selected = center.selected.min(count.saturating_sub(1));
        center.first = center.first.min(count.saturating_sub(1));
    }
}

/// A path a saved picture's notice may act on: an absolute path to a visible
/// `.png` file, as the saver names one.
pub(super) fn valid_screenshot_path(path: &[u8]) -> bool {
    let path = Path::new(OsStr::from_bytes(path));
    !path.as_os_str().is_empty()
        && path.as_os_str().len() <= MAX_SCREENSHOT_PATH_BYTES
        && path.is_absolute()
        && !path.as_os_str().as_bytes().contains(&0)
        && path.components().all(|component| {
            matches!(
                component,
                std::path::Component::RootDir | std::path::Component::Normal(_)
            )
        })
        && path
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| {
                name.ends_with(".png")
                    && !name.starts_with('.')
                    && !name.chars().any(char::is_control)
            })
}

fn release_picture_frame(state: &mut DesktopState, save: &PictureSave) {
    if save.held_frame().is_some() && state.appearance.held_desktop_frame == save.held_frame() {
        state.appearance.held_desktop_frame = None;
    }
}

/// Whether a picture save still owns everything a new Print would need: the
/// one held frame, and the one save in flight.
pub(super) fn picture_save_pending(generation: &GenerationState) -> bool {
    generation.picture_save.is_some()
}

pub(super) fn validate_picture_save(save: &PictureSave) -> Result<()> {
    if save.frame == 0
        || save.capture == 0
        || save.region.width <= 0
        || save.region.height <= 0
        || matches!(save.phase, PictureSavePhase::Writing { request: 0 })
    {
        bail!("a picture save names no frame, capture, region or request");
    }
    Ok(())
}
