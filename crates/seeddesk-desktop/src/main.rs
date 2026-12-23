#[cfg(test)]
use seeddesk_core::desktop_protocol::{ContentScaling, WindowContentFit};
#[allow(dead_code)] // Shared producer/consumer codec; each binary uses its own side.
use seeddesk_desktop_applications::application_handoff;
#[allow(dead_code)] // The holder consumes identities that this generation produces.
use seeddesk_desktop_applications::application_open;
#[allow(dead_code)] // Shared with the holder; recipient verification runs in that binary.
use seeddesk_desktop_applications::file_view;
#[allow(dead_code)] // Shared producer/consumer codec; each binary uses its own side.
use seeddesk_desktop_applications::native_application_payload;
use std::{
    cell::{Cell, OnceCell, RefCell},
    collections::{BTreeMap, BTreeSet, HashMap, VecDeque},
    f32::consts::FRAC_1_SQRT_2,
    ffi::OsStr,
    fs::{self, OpenOptions},
    io::{self, BufRead, Read, Write},
    os::{
        fd::AsFd,
        unix::{
            ffi::{OsStrExt, OsStringExt},
            fs::{MetadataExt, OpenOptionsExt, PermissionsExt},
        },
    },
    path::{Path, PathBuf},
    rc::Rc,
    sync::{Arc, LazyLock, OnceLock},
    time::{Duration, Instant, SystemTime},
};

use anyhow::{bail, Context, Result};
#[cfg(test)]
use seeddesk_core::desktop_protocol::display_logical_size;
use seeddesk_core::desktop_protocol::{
    event_pointer, is_input_event, write_event_facts, ComposedOutputs, DesktopChanges, WireRequest,
    WireResponse,
};
use seeddesk_core::{
    application_crash::{
        validate_incident_id, ApplicationCrashChatRequest, MAX_APPLICATION_CRASH_HELPER_BYTES,
        MUTATOR_APPLICATION_CRASH_ARGUMENT_PREFIX,
    },
    authentication::wipe,
    build_identity::build_id,
    desktop_protocol::{
        busiest_display_primitives, capture_device_size, capture_fitting_scale,
        composition_identity, device_pixel_scene_units, key_repeat_schedule, oriented_display_size,
        raster_image_identity, repository_catalog_identity, scene_device_pixel, scene_identity,
        shared_composition_ends, validate_application_registry, validate_capture_stream,
        validate_clipboard_contents, validate_clipboard_read, validate_display_configuration,
        validate_display_layout, validate_launch_parameters, validate_policy,
        validate_repository_catalog, ApplicationDisplayServer, ApplicationEndSessionParticipant,
        ApplicationInhibitor, ApplicationSource, ApplicationSpec, ApplicationValue,
        ApplicationWorkingDirectory, AuthenticationOutcome, BackgroundJobOutcome,
        CaptureFinishFailure, ClipboardContent, ClipboardConversion, ClipboardConversionOutcome,
        ClipboardImageFormat, ClipboardSource, ClipboardText, CompositionSplice,
        ConfinedApplication, CredentialFault, CursorPresentation, CursorSpan, DesktopAction,
        DesktopApplicationInstance, DesktopCaptureAudioLoss, DesktopCaptureAudioSource,
        DesktopCaptureCursorMode, DesktopCaptureDestination, DesktopCaptureOutcome,
        DesktopCaptureSource, DesktopDisplay, DesktopEvent, DesktopPointerButtonState,
        DesktopPolicy, DesktopServiceOrigin, DesktopServiceRequestSource, DesktopWindow,
        DisplayAdaptiveSync, DisplayAdaptiveSyncState, DisplayChange, DisplayChangeOutcome,
        DisplayConfiguration, DisplayFrameCount, DisplayMode, DisplayOrientation, EndSessionPhase,
        GenerationManifest, HeldDesktopFrame, InputInterest, InputMethodPolicy, InputTime,
        KeyInputSource, KeyPress, KeyRepeatPolicy, KeyRepeatSchedule, KeyboardHold, KeyboardPolicy,
        LaunchActivationSource, LaunchActivationTarget, LaunchSize, MovePressOrigin,
        ParticipantState, PointerAccelerationProfile, PointerCursor, PointerPolicy, RasterImage,
        RasterSceneElement, RepositoryApplication, RepositoryCatalog, RepositoryPlace, ScenePlane,
        SceneRect, SessionCredential, SessionDirective, SessionPrompt, SessionPromptStyle,
        SessionResponse, ShortcutKeyState, ShortcutModifiers, SolidSceneElement, WallClockTime,
        WindowArrival, WindowDecoration, WindowFrame, WindowOverlay, WindowOverlayInput,
        WindowPickPurpose, WindowPointerInput, WindowRequest, WindowStateRequest,
        DESKTOP_API_VERSION, DESKTOP_STATE_SCHEMA, MAX_CAPTURE_STREAM_PIXELS,
        MAX_DESKTOP_RASTER_BYTES, MAX_DESKTOP_SCENE_ELEMENTS, MAX_DESKTOP_WAKE_MICROS,
        MAX_DISPLAY_SCALE_PERCENT, MAX_LAUNCH_PARAMETER_BYTES, MAX_PROTOCOL_MESSAGE_BYTES,
        MAX_RASTER_IMAGE_EXTENT, MAX_RASTER_IMAGE_PIXELS, MAX_RASTER_SCENE_ELEMENTS,
        MAX_SCENE_ELEMENTS, MAX_SESSION_SECRET_BYTES, MIN_DESKTOP_WAKE_MICROS,
        MIN_DISPLAY_SCALE_PERCENT, REPOSITORY_APP_COMMAND_ARGV_PARAMETER,
        REPOSITORY_APP_OPEN_PATH_PARAMETER, SCENE_UNITS_PER_PIXEL, TRUSTED_CONTROLLER_PATH,
    },
    icon,
    model::{Point, Rect},
    performance::GenerationSample,
    session_control::{INHIBIT_IDLE, INHIBIT_LOGOUT},
    shell_protocol::{MUTATOR_CLIENT_APP_ID, TRAY_ICON_ROLE},
    widget_inspection::{
        validate_widget_inspection, validate_widget_inventory_payload, WidgetAuthentication,
        WidgetAuthenticationCompletion, WidgetAuthenticationPhase, WidgetAuthenticationPrompt,
        WidgetAuthenticationResult, WidgetInspection, WidgetInteractionState, WidgetInventoryNode,
        WidgetInventoryPayload, WidgetInventoryProviderReply, WidgetInventoryWindowReply,
        WidgetNode, WidgetRegion, WidgetSelection, WidgetSource, WidgetSourcePurpose, WidgetSpan,
        WidgetTextSelection, WidgetValue, MAX_UI_INVENTORY_NODES, MAX_UI_INVENTORY_SOURCES,
        MAX_WIDGET_INSPECTION_BYTES, MAX_WIDGET_INVENTORY_NODES, MAX_WIDGET_LABEL_CHARS,
        MAX_WIDGET_NODES,
    },
};
use seeddesk_ui::text_edit::{
    text_field_command, Editor, TextFieldCommand, TextFieldEdit, TextFieldKey, TextFieldModifiers,
};
use seeddesk_ui::ButtonInteraction;
use serde::{Deserialize, Serialize};

macro_rules! widget_source {
    ($purpose:ident) => {
        WidgetSource::at(
            build_id(),
            file!(),
            line!(),
            column!(),
            WidgetSourcePurpose::$purpose,
        )
    };
}

/// Const-friendly location placed beside each drawing function because `WidgetSource` owns strings
/// (non-const) and the hierarchy is built separately from the twenty places that draw it, so
/// callers get the draw site rather than the description site.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct WidgetSite {
    file: &'static str,
    line: u32,
    column: u32,
    purpose: WidgetSourcePurpose,
}

impl WidgetSite {
    fn source(self) -> WidgetSource {
        WidgetSource::at(build_id(), self.file, self.line, self.column, self.purpose)
    }
}

macro_rules! widget_site {
    ($purpose:ident) => {
        WidgetSite {
            file: file!(),
            line: line!(),
            column: column!(),
            purpose: WidgetSourcePurpose::$purpose,
        }
    };
}

// The release build refuses a production executable carrying this marker
// (`seeddesk_core::test_only_features`).
#[cfg(feature = "fault-injection")]
seeddesk_core::test_only_feature_marker!("seeddesk-desktop/fault-injection");

use seeddesk_stall_client as stall_client;
mod stalls;

use seeddesk_lock_card as lock_card;

use seeddesk_desktop_applications::autostart_observation;
/// Private modules keep generation-only D-Bus pieces out of the shared library;
/// `seeddesk_core::icon` is shared with Mutator and the broker because none of the three standing
/// binaries reaches it (see `crates/seeddesk-workflow/src/preview_closure.rs`), and changes here
/// are still carried by a preview.
use seeddesk_portal_service::appearance;
mod appearance_import {
    pub use seeddesk_portal_service::appearance_import::*;
    #[cfg(test)]
    pub fn prepare(path: &str, scratch: &std::path::Path) -> Result<(), String> {
        seeddesk_portal_service::appearance_import::prepare_for_test(path, scratch)
    }
    #[cfg(test)]
    mod tests {
        #[test]
        fn decoder_child() {
            let Ok(source) = std::env::var("SEEDDESK_IMAGE_TEST_SOURCE") else {
                return;
            };
            let scratch = std::env::var_os("SEEDDESK_IMAGE_TEST_SCRATCH").unwrap();
            seeddesk_portal_service::appearance_import::run(
                &source,
                std::path::Path::new(&scratch),
            );
        }
    }
}
mod accessibility {
    pub(crate) use seeddesk_shell_accessibility::accessibility::*;
    #[cfg(test)]
    pub(crate) fn publish(
        _root: &std::path::Path,
        _services: &std::path::Path,
        _uid: u32,
    ) -> anyhow::Result<()> {
        Ok(())
    }
}
mod camera {
    pub(crate) use seeddesk_portal_service::camera::*;
    #[cfg(test)]
    pub(crate) fn adopt(_uid: u32) {}
}
use seeddesk_portal_service::camera_observer;
mod cue {
    pub use seeddesk_shell_status::cue::*;
    #[cfg(test)]
    pub fn play_event_with(event: Event, seed: u64, pan: f64) -> bool {
        seeddesk_shell_status::sound::record_playback_for_test();
        seeddesk_shell_status::cue::play_event_with(event, seed, pan)
    }

    #[cfg(test)]
    pub fn play_event(event: Event) -> bool {
        seeddesk_shell_status::sound::record_playback_for_test();
        seeddesk_shell_status::cue::play_event(event)
    }
    #[cfg(test)]
    pub fn play_event_at(event: Event, position: f64) -> bool {
        seeddesk_shell_status::sound::record_playback_for_test();
        seeddesk_shell_status::cue::play_event_at(event, position)
    }
}
mod dbus;
use seeddesk_desktop_applications::dbus_activation_payload;
use seeddesk_desktop_applications::dynamic_launcher;
use seeddesk_desktop_input::global_shortcuts;
use seeddesk_portal_service::file_manager;
use seeddesk_private_bus::document_services;
mod fingerprint_reader {
    pub use seeddesk_session_policy::fingerprint_reader::*;
    #[cfg(test)]
    pub fn request() {}
    #[cfg(test)]
    pub fn take() -> Option<Reading> {
        None
    }
}
use seeddesk_session_policy::keyring;
// Tests never read the machine's login session.
#[cfg(not(test))]
use seeddesk_core::login_session::agent as login_agent;
use seeddesk_shell_status::low_space;
mod media {
    pub use seeddesk_shell_status::media::*;
    #[cfg(test)]
    pub fn adopt(_uid: u32) {}
    #[cfg(test)]
    pub fn watch(_directory: std::path::PathBuf) {}
}
mod open_devices {
    pub use seeddesk_shell_status::open_devices::*;
    #[cfg(test)]
    pub fn adopt() {}
}
use seeddesk_shell_notifications::notification_portal;
use seeddesk_shell_notifications::notifications;
mod polkit {
    pub use seeddesk_session_policy::polkit::*;
    #[cfg(test)]
    pub fn begin_private_secret(owner: SecretOwner) {
        seeddesk_session_policy::polkit::use_test_secret();
        seeddesk_session_policy::polkit::begin_private_secret(owner);
    }
}
use seeddesk_desktop_applications::program;
use seeddesk_portal_service::portal;
use seeddesk_portal_service::portal_dbus;
use seeddesk_portal_service::portal_documents;
use seeddesk_portal_service::portal_media;
use seeddesk_portal_service::portal_trash;
use seeddesk_shell_status::printing_attention;
mod removable_media {
    pub use seeddesk_shell_status::removable_media::*;
    #[cfg(test)]
    pub fn start() {
        seeddesk_shell_status::removable_media::isolate_for_test();
        seeddesk_shell_status::removable_media::start();
    }
    #[cfg(test)]
    pub fn session_unlocked(unlocked: bool) {
        seeddesk_shell_status::removable_media::isolate_for_test();
        seeddesk_shell_status::removable_media::session_unlocked(unlocked);
    }
}
mod screen_reader {
    pub(crate) use seeddesk_shell_accessibility::screen_reader::*;
    #[cfg(test)]
    pub(crate) fn start() {}
    #[cfg(test)]
    pub(crate) fn report_key(_key: &ReportedKey) -> bool {
        REPORTED.with(|reported| reported.set(reported.get() + 1));
        false
    }
    #[cfg(test)]
    pub(crate) fn take_reported_keys() -> u32 {
        REPORTED.with(std::cell::Cell::take)
    }
    #[cfg(test)]
    thread_local! {
        static REPORTED: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
    }
}
#[cfg(feature = "fault-injection")]
use seeddesk_portal_service::service_identity;
use seeddesk_portal_service::session_manager;
use seeddesk_private_bus::session_bus_contract;
mod sound {
    pub use seeddesk_shell_status::sound::*;
    #[cfg(test)]
    pub fn play_theme(
        name: &'static str,
        definition: seeddesk_ui::appearance::theme::sounds::Sound,
        options: seeddesk_ui::appearance::theme::sounds::RenderOptions,
    ) -> bool {
        seeddesk_shell_status::sound::record_playback_for_test();
        seeddesk_shell_status::sound::play_theme(name, definition, options)
    }

    #[cfg(test)]
    pub fn adopt(_uid: u32) {}
}
mod system_status {
    pub(crate) use seeddesk_shell_status::system_status::*;
    #[cfg(test)]
    pub(crate) fn adopt() {}
}
use seeddesk_desktop_applications::terminals;
mod theme_audio {
    pub use seeddesk_shell_status::theme_audio::*;
    #[cfg(test)]
    pub fn want(wanted: Wanted) {
        seeddesk_shell_status::theme_audio::record_for_test();
        seeddesk_shell_status::theme_audio::want(wanted);
    }
    #[cfg(test)]
    pub fn keystroke(key: seeddesk_ui::appearance::theme::sounds::Keystroke) {
        seeddesk_shell_status::theme_audio::record_for_test();
        seeddesk_shell_status::theme_audio::keystroke(key);
    }
    #[cfg(test)]
    pub fn other_playback(playing: bool) {
        seeddesk_shell_status::theme_audio::record_for_test();
        seeddesk_shell_status::theme_audio::other_playback(playing);
    }
    #[cfg(test)]
    pub fn allow_synth_voices(allowed: bool) {
        seeddesk_shell_status::theme_audio::record_for_test();
        seeddesk_shell_status::theme_audio::allow_synth_voices(allowed);
    }
    #[cfg(test)]
    pub fn play_synth_voices(
        voices: &[seeddesk_ui::appearance::theme::sounds::SynthVoice],
    ) -> usize {
        seeddesk_shell_status::theme_audio::record_for_test();
        seeddesk_shell_status::theme_audio::play_synth_voices(voices)
    }
    #[cfg(test)]
    pub fn clear_synth_voices() {
        seeddesk_shell_status::theme_audio::record_for_test();
        seeddesk_shell_status::theme_audio::clear_synth_voices();
    }
}
use seeddesk_shell_status::tray;
mod warnings {
    pub use seeddesk_shell_status::warnings::*;
    #[cfg(test)]
    pub fn package_update_command() -> &'static str {
        seeddesk_shell_status::warnings::package_update_command_for_test()
    }
}
use tray::PublishedIcon;
use warnings::{Warning, WarningIdentity};

use document_services::DOCUMENT_SERVICES_ARGUMENT;
use session_bus_contract::{
    DBUS_ACTIVATE_ARGUMENT, DBUS_ACTIVATE_PAYLOAD_ARGUMENT, OPEN_RESOURCE_ARGUMENT,
    SUCCESSFUL_PROGRAM_EXIT_ARGUMENT_PREFIX,
};

/// Sample names reach a world-readable snapshot and must remain &'static str literals, never user
/// text.
const SAMPLE_REQUEST: &str = "request.total";
const SAMPLE_STATE_MIGRATE: &str = "state.migrate";
const SAMPLE_SCENE_REFRESH: &str = "scene.refresh";
/// One pass of scene composition. A refresh composes again at a coarser detail
/// whenever the scene overruns its element budget, so this count divided by the
/// refresh count is how often the desktop is drawing itself more than once.
const SAMPLE_SCENE_COMPOSE: &str = "scene.compose";
/// One pass of composing cached desktop art under windows; kept between events, so it counts real
/// desktop changes rather than redraws.
const SAMPLE_DESKTOP_COMPOSE: &str = "desktop.compose";
/// Turning one scan of the desktop entries into the Start menu's list. It is
/// filesystem work, so it is worth seeing how often a session pays for it —
/// which should be once, and again whenever a program is installed.
const SAMPLE_MENU_BUILD: &str = "menu.build";

mod desktop;
use desktop::BrokerRequest;
#[cfg(feature = "fault-injection")]
use desktop::{DesktopResponse, DesktopState};
#[cfg(feature = "fault-injection")]
mod gpu_scene_fixture;
// Used by skins (shaped boxes, backdrops, references), shell motion (window transforms), theme
// screen effect (full-screen effect), and gallery/tests (remaining references).
use seeddesk_core::scene_primitives;

fn main() {
    // The sandboxed relay helper hands back only the files mounted by
    // read_only_view::make. Do not start a desktop inside that sandbox.
    if std::env::args_os().nth(1).as_deref()
        == Some(std::ffi::OsStr::new(
            seeddesk_core::read_only_view::READ_ONLY_VIEW_ARGUMENT,
        ))
    {
        let arguments = std::env::args().skip(2).collect::<Vec<_>>();
        std::process::exit(seeddesk_core::read_only_view::send(&arguments));
    }
    if std::env::args_os().nth(1).as_deref()
        == Some(std::ffi::OsStr::new(dynamic_launcher::invocation::ARGUMENT))
    {
        let arguments = std::env::args_os().skip(2).collect::<Vec<_>>();
        if let Err(error) = dynamic_launcher::invocation::run(&arguments) {
            eprintln!("SeedDesk could not open this launcher: {error:#}");
            std::process::exit(1);
        }
        return;
    }
    #[cfg(feature = "fault-injection")]
    if matches!(
        std::env::args().nth(1).as_deref(),
        Some(headless_service_relay::ARGUMENT | headless_service_relay::UNREGISTERED_ARGUMENT)
    ) {
        let register = std::env::args().nth(1).as_deref() == Some(headless_service_relay::ARGUMENT);
        if let Err(error) = headless_service_relay::run(register) {
            eprintln!("Headless service relay failed: {error:#}");
            std::process::exit(1);
        }
        return;
    }
    desktop::run();
}

#[cfg(feature = "fault-injection")]
mod headless_service_relay;
