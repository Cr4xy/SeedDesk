#[cfg(test)]
use std::os::unix::ffi::OsStringExt;
use std::{
    borrow::Cow,
    cell::Cell,
    collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque},
    ffi::{CStr, CString, OsStr, OsString},
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    net::Shutdown,
    os::unix::{
        ffi::OsStrExt,
        fs::{DirBuilderExt, FileTypeExt, MetadataExt, OpenOptionsExt, PermissionsExt},
        io::{AsFd, AsRawFd, BorrowedFd, FromRawFd, OwnedFd, RawFd},
        net::{UnixListener, UnixStream},
        process::{CommandExt, ExitStatusExt},
    },
    path::{Path, PathBuf},
    process::{Child, ChildStdin, ChildStdout, Command, ExitStatus, Stdio},
    rc::Rc,
    sync::{
        atomic::{AtomicBool, AtomicU64, AtomicU8, AtomicUsize, Ordering},
        mpsc, Arc, Mutex, Weak,
    },
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use anyhow::{anyhow, bail, ensure, Context, Result};
use seeddesk_wait::descriptor_limit::{AcceptRefusals, Accepted};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use smithay::wayland::shell::wlr_layer::LayerSurface;
use smithay::{
    backend::{
        allocator::{
            dmabuf::Dmabuf,
            format::FormatSet,
            gbm::{GbmAllocator, GbmBufferFlags, GbmDevice},
            Buffer as _, Fourcc,
        },
        drm::{
            compositor::PrimaryPlaneElement,
            exporter::gbm::GbmFramebufferExporter,
            output::{DrmOutput, DrmOutputManager, DrmOutputRenderElements},
            DrmDevice, DrmDeviceFd, DrmError, DrmEvent, DrmNode, NodeType,
        },
        egl::{EGLContext, EGLDisplay},
        input::{ButtonState, KeyState, Keycode},
        renderer::{
            damage::OutputDamageTracker,
            element::{
                memory::MemoryBuffer,
                render_elements,
                solid::{SolidColorBuffer, SolidColorRenderElement},
                surface::{render_elements_from_surface_tree, WaylandSurfaceRenderElement},
                utils::{CropRenderElement, RescaleRenderElement},
                Element, Id, Kind, RenderElement, RenderElementStates, UnderlyingStorage,
            },
            gles::{Capability as GlesCapability, GlesRenderer, GlesTexProgram, GlesTexture},
            sync::Fence as _,
            utils::{
                on_commit_buffer_handler, Buffer as SurfaceBuffer, CommitCounter, DamageBag,
                DamageSet, DamageSnapshot, OpaqueRegions, RendererSurfaceStateUserData,
            },
            Bind, ExportMem, Frame as _, ImportDma, ImportMem, Offscreen, Renderer, RendererSuper,
            TextureFilter,
        },
        session::{libseat::LibSeatSession, Event as SessionEvent, Session},
        udev::{UdevBackend, UdevEvent},
    },
    delegate_compositor, delegate_content_type, delegate_dmabuf, delegate_drm_syncobj,
    delegate_fractional_scale, delegate_idle_inhibit, delegate_output,
    delegate_pointer_constraints, delegate_pointer_gestures, delegate_presentation,
    delegate_relative_pointer, delegate_shm, delegate_viewporter, delegate_xdg_activation,
    delegate_xdg_decoration, delegate_xwayland_shell,
    desktop::{
        find_popup_root_surface, get_popup_toplevel_coords,
        utils::{
            bbox_from_surface_tree, send_frames_surface_tree,
            surface_presentation_feedback_flags_from_states,
            take_presentation_feedback_surface_tree, under_from_surface_tree,
            with_surfaces_surface_tree, OutputPresentationFeedback,
        },
        PopupKeyboardGrab, PopupKind, PopupManager, PopupPointerGrab, PopupUngrabStrategy,
        WindowSurfaceType,
    },
    input::{
        keyboard::{
            xkb, FilterResult, KeyboardHandle, KeyboardTarget, KeysymHandle, LedState,
            ModifiersState, XkbConfig,
        },
        pointer::{
            ButtonEvent as SeatButtonEvent, CursorIcon, CursorImageStatus, CursorImageSurfaceData,
            Focus, GesturePinchBeginEvent as SeatGesturePinchBeginEvent,
            GesturePinchEndEvent as SeatGesturePinchEndEvent,
            GesturePinchUpdateEvent as SeatGesturePinchUpdateEvent,
            GestureSwipeBeginEvent as SeatGestureSwipeBeginEvent,
            GestureSwipeEndEvent as SeatGestureSwipeEndEvent,
            GestureSwipeUpdateEvent as SeatGestureSwipeUpdateEvent, MotionEvent as SeatMotionEvent,
            PointerHandle, RelativeMotionEvent,
        },
        touch::{
            DownEvent as SeatTouchDownEvent, MotionEvent as SeatTouchMotionEvent, TouchHandle,
            UpEvent as SeatTouchUpEvent,
        },
        Seat, SeatHandler, SeatState,
    },
    output::{Mode as OutputMode, Output, PhysicalProperties, Scale as OutputScale},
    reexports::{
        calloop::{
            self,
            channel::{self, Event as ChannelEvent},
            generic::Generic,
            ping::make_ping,
            timer::{TimeoutAction, Timer},
            EventLoop, EventSource, Interest, LoopHandle, Mode, PostAction, RegistrationToken,
        },
        drm::{
            control::{connector, crtc, Mode as DrmMode, ModeTypeFlags},
            Device as _,
        },
        rustix::fs::OFlags,
        wayland_protocols::{
            ext::data_control::v1::server::{
                ext_data_control_device_v1::{self, ExtDataControlDeviceV1},
                ext_data_control_manager_v1::ExtDataControlManagerV1,
                ext_data_control_source_v1::ExtDataControlSourceV1,
            },
            wp::presentation_time::server::wp_presentation_feedback,
            xdg::{
                decoration::zv1::server::zxdg_toplevel_decoration_v1::Mode as DecorationMode,
                foreign::zv2::server::{
                    zxdg_exported_v2::{self, ZxdgExportedV2},
                    zxdg_exporter_v2::{self, ZxdgExporterV2},
                    zxdg_imported_v2::{self, ZxdgImportedV2},
                    zxdg_importer_v2::{self, ZxdgImporterV2},
                },
                shell::server::xdg_toplevel,
                toplevel_drag::v1::server::{
                    xdg_toplevel_drag_manager_v1::{self, XdgToplevelDragManagerV1},
                    xdg_toplevel_drag_v1::{self, XdgToplevelDragV1},
                },
            },
        },
        wayland_server::{
            backend::{protocol::ProtocolError, ClientData, ClientId, DisconnectReason, GlobalId},
            delegate_global_dispatch,
            protocol::{
                wl_buffer,
                wl_data_device::{self, WlDataDevice},
                wl_data_device_manager::{self, DndAction, WlDataDeviceManager},
                wl_data_source::{self, WlDataSource},
                wl_output, wl_seat,
                wl_surface::WlSurface,
            },
            Client, DataInit, Dispatch, Display, DisplayHandle, GlobalDispatch, New, Resource,
        },
    },
    utils::{
        Buffer as BufferCoord, DeviceFd, IsAlive, Logical, Monotonic, Physical,
        Point as SmithayPoint, Rectangle as SmithayRectangle, Scale as SmithayScale, Serial,
        Size as SmithaySize, Time as SmithayTime, Transform, SERIAL_COUNTER,
    },
    wayland::{
        buffer::BufferHandler,
        compositor::{
            self, Blocker, BlockerState, BufferAssignment, CompositorClientState,
            CompositorHandler, CompositorState, RectangleKind, RegionAttributes, SurfaceAttributes,
        },
        content_type::ContentTypeState,
        cursor_shape::CursorShapeManagerState,
        dmabuf::{
            get_dmabuf, DmabufFeedbackBuilder, DmabufGlobal, DmabufHandler, DmabufState,
            ImportNotifier,
        },
        drm_syncobj::{
            supports_syncobj_eventfd, DrmSyncPoint, DrmSyncobjCachedState, DrmSyncobjHandler,
            DrmSyncobjState,
        },
        fractional_scale::{self, FractionalScaleHandler, FractionalScaleManagerState},
        idle_inhibit::{IdleInhibitHandler, IdleInhibitManagerState},
        output::{OutputHandler, OutputManagerState},
        pointer_constraints::{
            with_pointer_constraint, PointerConstraint, PointerConstraintsHandler,
            PointerConstraintsState,
        },
        pointer_gestures::PointerGesturesState,
        presentation::{PresentationFeedbackCachedState, PresentationState, Refresh},
        relative_pointer::RelativePointerManagerState,
        seat::WaylandFocus,
        selection::{
            data_device::{
                clear_data_device_selection, current_data_device_selection_userdata,
                request_data_device_client_selection, set_data_device_focus,
                set_data_device_selection, start_dnd, with_source_metadata, ClientDndGrabHandler,
                DataDeviceHandler, DataDeviceState, DataDeviceUserData, DataSourceUserData,
                ServerDndGrabHandler, DND_ICON_ROLE,
            },
            SelectionHandler, SelectionSource, SelectionTarget,
        },
        shell::{
            is_toplevel_equivalent, is_valid_parent,
            xdg::{
                decoration::{XdgDecorationHandler, XdgDecorationState},
                dialog::{XdgDialogHandler, XdgDialogState},
                PopupSurface, PositionerState, SurfaceCachedState, ToplevelSurface,
                XdgShellHandler, XdgShellState, XdgToplevelSurfaceData,
            },
        },
        shm::{ShmHandler, ShmState},
        tablet_manager::TabletSeatHandler,
        viewporter::ViewporterState,
        xdg_activation::{
            XdgActivationHandler, XdgActivationState, XdgActivationToken, XdgActivationTokenData,
        },
        xwayland_shell::{XWaylandShellHandler, XWaylandShellState},
    },
    xwayland::{
        xwm::{settings::Value as XSettingValue, Reorder, ResizeEdge, WmWindowProperty, XwmId},
        X11Surface, X11Wm, XWayland, XWaylandClientData, XWaylandEvent, XwmHandler,
    },
};
use smithay_drm_extras::drm_scanner::{DrmScanEvent, DrmScanner};
use tracing::{debug, error, info, info_span, warn};
use uuid::Uuid;

use crate::generation_bundle::{
    application_bundle_entry, fold_generation_bundle, GenerationArtifactDigest,
    DESKTOP_BUNDLE_ENTRY, RENDERER_BUNDLE_ENTRY,
};
use crate::protocol_servers::{
    application_performance::{
        seeddesk_application_performance_manager_v1::{
            self, SeeddeskApplicationPerformanceManagerV1 as ApplicationPerformanceManager,
        },
        seeddesk_application_performance_recorder_v1::{
            self, SeeddeskApplicationPerformanceRecorderV1 as ApplicationPerformanceRecorder,
        },
    },
    host_card::{
        seeddesk_host_card_manager_v1::{self, SeeddeskHostCardManagerV1 as HostCardManager},
        seeddesk_host_card_v1::{self, SeeddeskHostCardV1 as HostCard},
    },
    press_trigger::{
        seeddesk_press_trigger_manager_v1::{
            self, SeeddeskPressTriggerManagerV1 as PressTriggerManager,
        },
        seeddesk_press_trigger_v1::{self, SeeddeskPressTriggerV1 as PressTrigger},
    },
    shell::{
        seeddesk_inlay_v1::{self, SeeddeskInlayV1},
        seeddesk_shell_v1::{self, SeeddeskShellV1},
    },
    widget_inspector::{
        seeddesk_widget_inspector_manager_v1::{
            self, SeeddeskWidgetInspectorManagerV1 as WidgetInspectorManager,
        },
        seeddesk_widget_inspector_v1::{self, SeeddeskWidgetInspectorV1 as WidgetInspector},
        seeddesk_widget_pick_v1::{self, SeeddeskWidgetPickV1 as WidgetPick},
        seeddesk_window_process_pick_v1::{self, SeeddeskWindowProcessPickV1 as WindowProcessPick},
    },
    window_menu::{
        seeddesk_window_menu_manager_v1::{self, SeeddeskWindowMenuManagerV1 as WindowMenuManager},
        seeddesk_window_menu_v1::{self, SeeddeskWindowMenuV1 as WindowMenu},
    },
};
use crate::repository_apps::valid_repository_app_id;
use crate::{
    application_crash::{
        ApplicationCrashReport, ApplicationExitOutcome, ApplicationProcessRole,
        APPLICATION_CRASH_DIRECTORY, APPLICATION_CRASH_EVIDENCE_FILE, APPLICATION_CRASH_SCHEMA,
        APPLICATION_CRASH_SUMMARY_FILE, MAX_APPLICATION_CRASH_CAPSULES,
        MAX_APPLICATION_CRASH_EVIDENCE_BYTES, MAX_APPLICATION_CRASH_SUMMARY_BYTES,
    },
    application_frames::InputKind,
    application_performance_protocol::{
        decode_process_role_roots, ApplicationProcessRoleRoot,
        APPLICATION_PERFORMANCE_PROTOCOL_VERSION,
    },
    authentication,
    desktop_observation::{
        DesktopObservation, ObservedComposition, ObservedFrameCompletionKind, ObservedLaunch,
        ObservedOutput, ObservedProcess, ObservedWindow, DESKTOP_OBSERVATION_SCHEMA,
        MAX_OBSERVED_LAUNCHES, MAX_OBSERVED_WINDOWS,
    },
    desktop_protocol::{
        bounded_client_app_id, bounded_window_title, capture_device_size, capture_fitting_scale,
        clipboard_conversion_for, composition_identity, derived_clipboard_mime_types,
        key_repeat_schedule, oriented_display_size, repository_catalog_identity,
        valid_scale_percent, validate_application_environment, validate_application_registry,
        validate_background_job_timeout, validate_build_identity, validate_capture_stream,
        validate_clipboard_contents, validate_clipboard_read, validate_display_configuration,
        validate_generation_samples, validate_idle_inhibitors, validate_input_method_policy,
        validate_keyboard_policy, validate_launch_activation_source,
        validate_launch_activation_target, validate_launch_parameters, validate_migration,
        validate_policy, validate_repository_catalog, ApplicationDisplayServer,
        ApplicationEndSessionParticipant, ApplicationIdleInhibitor, ApplicationInhibitor,
        ApplicationSessionControl, ApplicationSource, ApplicationSpec, ApplicationValue,
        ApplicationWorkingDirectory, AuthenticationOutcome, BackgroundJobOutcome, BoxCorner,
        BoxFill, BoxShape, CaptureFinishFailure, CaptureFinishStatus, ClipboardContent,
        ClipboardConversion, ClipboardConversionOutcome, ClipboardImageFormat, ClipboardSource,
        ClipboardText, ConfinedApplication, ContentPicture, ContentScaling, CredentialFault,
        CursorPresentation, CursorSpan, DesktopAction, DesktopAppearance,
        DesktopApplicationInstance, DesktopCapture, DesktopCaptureAudioLoss,
        DesktopCaptureCursorMode, DesktopCaptureDestination, DesktopCaptureOutcome,
        DesktopCaptureSource, DesktopDisplay, DesktopEvent, DesktopInlay,
        DesktopPointerButtonState, DesktopPolicy, DesktopServiceOrigin, DesktopServiceProcess,
        DesktopServiceRequestSource, DesktopState, DesktopWindow, DisplayAdaptiveSync,
        DisplayAdaptiveSyncState, DisplayChange, DisplayChangeOutcome, DisplayConfiguration,
        DisplayFrameCount, DisplayMode, DisplayOrientation, EndSessionPhase, FullScreenEffect,
        GenerationManifest, GpuScene, HeldDesktopFrame, InputInterest, KeyPress, KeyRepeatPolicy,
        KeyboardPolicy, LaunchActivationSource, LaunchActivationTarget, LaunchSize,
        MovePressOrigin, ParticipantState, PointerConstraintPolicy, PointerCursor, PointerPress,
        RasterImage, RasterSceneElement, RepositoryCatalog, ScenePlane, ScenePrimitive, SceneRect,
        SessionCredential, SessionDirective, SessionHidDevice, ShapedBox, ShortcutKeyState,
        ShortcutModifiers, SolidSceneElement, WallClockTime, WindowArrival, WindowContentFit,
        WindowDecoration, WindowMenuEntry, WindowPointerInput, WindowPresentation, WindowRequest,
        WindowSize, WindowSizeLimits, WindowStateRequest, WindowVisualTransform,
        DESKTOP_API_VERSION, DESKTOP_STATE_SCHEMA, IDLE_INHIBITOR_BROKER_ENV,
        IDLE_INHIBITOR_WIRE_VERSION, MAX_APPLICATIONS, MAX_APPLICATION_INHIBITOR_GROUPS,
        MAX_APPLICATION_PARTICIPANT_GROUPS, MAX_APPLICATION_SESSION_CONTROL_ITEMS,
        MAX_BACKGROUND_JOBS, MAX_CAPTURE_DEVICE_PIXELS, MAX_CLIENT_APP_ID_BYTES,
        MAX_CLIPBOARD_TEXT_BYTES, MAX_DESKTOP_ACTIONS, MAX_DESKTOP_SERVICE_MESSAGE_BYTES,
        MAX_DESKTOP_SERVICE_PROGRAM_BYTES, MAX_DESKTOP_SERVICE_REQUESTS, MAX_DISPLAY_MODES,
        MAX_DISPLAY_SCALE_PERCENT, MAX_GENERATION_ARTIFACT_BYTES, MAX_GENERATION_BUNDLE_BYTES,
        MAX_IDLE_INHIBITORS_PER_APPLICATION, MAX_IDLE_INHIBITOR_APPLICATIONS, MAX_INLAYS,
        MAX_PROTOCOL_MESSAGE_BYTES, MAX_REPOSITORY_APPLICATIONS, MAX_WINDOW_PARENT_HANDLES,
        MIN_CAPTURE_FRAME_RATE, REPOSITORY_CATALOG_ARTIFACT, SCENE_UNITS_PER_PIXEL,
        SEEDDESK_DESKTOP_IDENTITY,
    },
    desktop_service::{self, IncomingServiceCall},
    diagnostics::{self, RunIdentity},
    input_thread::{
        InputConsumption, InputMessage, InputThread, KeyboardLedSender, PhysicalActivity,
        RelativePointerMotion,
    },
    model::{CompositorModel, PointerLimit, PointerRegion, Rect, SharedPointer},
    performance::{self, Counter, GenerationSample, KeyedGroup, Phase},
    png,
    resource_control::{
        background_work_control_group, validate_background_work_control_group,
        BACKGROUND_WORK_CPU_IDLE, BACKGROUND_WORK_SOCKET_ENV, BACKGROUND_WORK_SOCKET_PATH,
    },
    scene,
    session_control::{self, ServiceRecord, SERVICE_KINDS},
    shell_protocol::{valid_inlay_role, INLAY_SURFACE_ROLE},
    widget_inspection::{
        place_widget_inventory_payload, place_widget_payload, ui_inventory_revision,
        validate_ui_inventory, validate_widget_inspection, validate_widget_inventory_payload,
        validate_widget_payload, validate_widget_selection, UiInventory, UiInventorySource,
        UiInventorySourceStatus, WidgetInspectionPayload, WidgetInventoryPayload,
        WidgetInventoryProviderReply, WidgetInventoryWindowReply, MAX_UI_INVENTORY_NODES,
        MAX_UI_INVENTORY_SOURCES, MAX_WIDGET_INVENTORY_NODES, UI_INVENTORY_SCHEMA,
        WIDGET_INSPECTOR_PROTOCOL_VERSION,
    },
    window_menu_protocol::{valid_window_menu_label, MAX_WINDOW_MENU_ENTRIES},
    x_drag_bridge::X_DRAG_BRIDGE_ARGUMENT,
    LOCK_ID, SYSTEMCTL_PATH,
};

#[cfg(test)]
use crate::desktop_protocol::scene_identity;

#[cfg(test)]
#[path = "compositor/actual_client_tests.rs"]
mod actual_client_tests;
#[path = "compositor/applications/gpu_access.rs"]
mod application_gpu_access;
#[path = "compositor/applications/isolation.rs"]
mod application_isolation;
#[path = "compositor/applications/lifecycle.rs"]
mod application_lifecycle;
#[path = "compositor/applications/network.rs"]
mod application_network;
#[path = "compositor/applications/process_io.rs"]
mod application_process_io;
#[path = "compositor/applications/registry.rs"]
mod application_registry;
#[path = "compositor/applications/repository_listing.rs"]
mod application_repository_listing;
#[path = "compositor/applications/app_sandbox.rs"]
mod application_sandbox;
#[path = "compositor/applications/user_layer.rs"]
mod application_user_layer;
#[path = "compositor/applications/x_dispatch.rs"]
mod application_x_dispatch;
#[path = "compositor/applications/x_server_sandbox.rs"]
mod application_x_server_sandbox;
#[path = "compositor/applications/x_server_waits.rs"]
mod application_x_server_waits;
#[path = "compositor/hardware/automatic_display_runtime.rs"]
mod automatic_display_runtime;
#[path = "compositor/hardware/charge_threshold.rs"]
mod charge_threshold;
#[path = "compositor/cursor_companion.rs"]
mod cursor_companion;
#[path = "compositor/cursor_fun.rs"]
mod cursor_fun;
#[path = "compositor/cursor_swing.rs"]
mod cursor_swing;
#[path = "compositor/applications/executable_leases.rs"]
mod executable_leases;
#[path = "compositor/focus_retention.rs"]
mod focus_retention;
#[cfg(test)]
#[path = "compositor/footage/mod.rs"]
mod footage;
#[cfg(test)]
#[path = "compositor/footage_client_tests.rs"]
mod footage_client_tests;
#[cfg(test)]
#[path = "compositor/footage_mutator_tests.rs"]
mod footage_mutator_tests;
#[path = "compositor/frame_observation.rs"]
mod frame_observation;
#[path = "compositor/generation/control.rs"]
mod generation_control;
#[path = "compositor/generation/recovery.rs"]
mod generation_recovery;
#[path = "compositor/generation/stream.rs"]
mod generation_stream;
#[path = "compositor/generation/worker.rs"]
mod generation_worker;
#[path = "compositor/hardware/background_steps.rs"]
mod hardware_background_steps;
#[path = "compositor/hardware/broker_frames.rs"]
mod hardware_broker_frames;
#[path = "compositor/hardware/gpu.rs"]
mod hardware_gpu;
#[path = "compositor/hardware/input.rs"]
mod hardware_input;
#[path = "compositor/hardware/output_enable.rs"]
mod hardware_output_enable;
#[path = "compositor/hardware/outputs.rs"]
mod hardware_outputs;
#[path = "compositor/hardware/power.rs"]
mod hardware_power;
#[path = "compositor/hardware/render_mode.rs"]
mod hardware_render_mode;
#[path = "compositor/hardware/routing.rs"]
mod hardware_routing;
#[path = "compositor/hardware/sdr_baseline.rs"]
mod hardware_sdr_baseline;
#[path = "compositor/hardware/seat.rs"]
mod hardware_seat;
#[path = "compositor/hardware/state.rs"]
mod hardware_state;
#[path = "compositor/hardware/touch.rs"]
mod hardware_touch;
#[path = "compositor/hardware/world_input.rs"]
mod hardware_world_input;
#[cfg(test)]
#[path = "compositor/headless/mod.rs"]
mod headless;
#[path = "compositor/services/input_delivery.rs"]
mod input_delivery;
#[path = "compositor/services/input_text.rs"]
mod input_text;
#[path = "compositor/services/insert_text.rs"]
mod insert_text;
#[path = "compositor/services/keyboard_hold.rs"]
mod keyboard_hold;
#[path = "compositor/applications/launch_images.rs"]
mod launch_images;
#[path = "compositor/hardware/monitor_brightness.rs"]
mod monitor_brightness;
#[path = "compositor/hardware/panel_brightness.rs"]
mod panel_brightness;
#[path = "compositor/hardware/physical_modifiers.rs"]
mod physical_modifiers;
#[path = "compositor/services/pointer_assist.rs"]
mod pointer_assist;
#[path = "compositor/services/pointer_hold.rs"]
mod pointer_hold;
#[path = "compositor/hardware/power_controls.rs"]
mod power_controls;
#[path = "compositor/hardware/power_results.rs"]
mod power_results;
#[path = "compositor/hardware/power_service.rs"]
mod power_service;
#[path = "compositor/presentation_tracks.rs"]
mod presentation_tracks;
#[path = "compositor/hardware/sensor_service.rs"]
mod sensor_service;
#[path = "compositor/hardware/session_brightness.rs"]
mod session_brightness;
#[path = "compositor/window_recovery.rs"]
mod window_recovery;

/// Fixed account helper for isolated monitor transactions. The native entry
/// point selects this only for its exact marker; device control is validated
/// again by the helper's closed request protocol.
pub fn run_monitor_brightness_helper() -> i32 {
    monitor_brightness::run_helper()
}

pub use application_sandbox::{
    run_app_egress_launcher, run_app_home_assembly, run_app_open_path_check,
    APP_EGRESS_LAUNCHER_ARGUMENT, APP_HOME_ASSEMBLY_ARGUMENT, APP_OPEN_PATH_CHECK_ARGUMENT,
};
#[path = "compositor/rendering.rs"]
mod rendering;
#[path = "compositor/retained_cursor.rs"]
mod retained_cursor;
#[path = "compositor/runtime/retained_intents.rs"]
mod retained_intents;
#[path = "compositor/runtime/events.rs"]
mod runtime_events;
#[path = "compositor/runtime/host_limits.rs"]
mod runtime_host_limits;
#[path = "compositor/services/service_admission.rs"]
mod service_admission;
#[path = "compositor/services/background.rs"]
mod service_background;
#[path = "compositor/services/capture.rs"]
mod service_capture;
#[path = "compositor/services/capture_encoder.rs"]
mod service_capture_encoder;
#[path = "compositor/services/control.rs"]
mod service_control;
#[path = "compositor/services/cooperation_host.rs"]
mod service_cooperation_host;
#[path = "compositor/services/service_sockets.rs"]
mod service_sockets;
use service_sockets::ServiceSockets;
#[path = "compositor/services/app_calls.rs"]
mod service_app_calls;
#[path = "compositor/services/input_stream.rs"]
mod service_input_stream;
#[path = "compositor/services/service_principals.rs"]
pub(crate) mod service_principals;
#[path = "compositor/services/process_priority.rs"]
mod service_process_priority;
#[path = "compositor/services/resource_control.rs"]
mod service_resource_control;
#[path = "compositor/services/user_bus.rs"]
mod service_user_bus;
#[path = "compositor/services/window_access.rs"]
mod service_window_access;
#[path = "compositor/services/thread_authority.rs"]
mod thread_authority;
#[path = "compositor/services/transfer_mediation.rs"]
mod transfer_mediation;
#[path = "compositor/wayland/client.rs"]
mod wayland_client;
#[path = "compositor/wayland/clipboard_history.rs"]
mod wayland_clipboard_history;
#[path = "compositor/wayland/color_integration.rs"]
mod wayland_color_integration;
#[path = "compositor/wayland/color_management.rs"]
#[allow(dead_code, unused_macros, unused_imports)]
pub(crate) mod wayland_color_management;
#[path = "compositor/wayland/core.rs"]
mod wayland_core;
#[path = "compositor/wayland/data_control.rs"]
mod wayland_data_control;
#[path = "compositor/wayland/data_transfer.rs"]
mod wayland_data_transfer;
#[path = "compositor/wayland/descriptor_accounts.rs"]
mod wayland_descriptor_accounts;
#[path = "compositor/wayland/desktop_tools.rs"]
mod wayland_desktop_tools;
#[path = "compositor/wayland/extensions.rs"]
mod wayland_extensions;
#[path = "compositor/wayland/frame_presentation.rs"]
mod wayland_frame_presentation;
#[path = "compositor/wayland/frames.rs"]
mod wayland_frames;
#[path = "compositor/wayland/hosted_content.rs"]
mod wayland_hosted_content;
#[path = "compositor/wayland/input_method.rs"]
mod wayland_input_method;
#[path = "compositor/wayland/keyboard_delivery.rs"]
mod wayland_keyboard_delivery;
#[path = "compositor/wayland/keyboard_group.rs"]
mod wayland_keyboard_group;
#[path = "compositor/wayland/layer_shell.rs"]
mod wayland_layer_shell;
#[path = "compositor/wayland/move_press.rs"]
mod wayland_move_press;
#[path = "compositor/wayland/popup_grab.rs"]
mod wayland_popup_grab;
#[path = "compositor/wayland/receive_mediation.rs"]
mod wayland_receive_mediation;
#[path = "compositor/wayland/screen_copy.rs"]
mod wayland_screen_copy;
#[path = "compositor/wayland/tablet.rs"]
mod wayland_tablet;
#[path = "compositor/wayland/target_geometry.rs"]
mod wayland_target_geometry;
#[path = "compositor/wayland/window_lists.rs"]
mod wayland_window_lists;
#[path = "compositor/wayland/window_relations.rs"]
mod wayland_window_relations;
#[path = "compositor/wayland/xwayland.rs"]
mod wayland_xwayland;
#[path = "compositor/windows.rs"]
mod windows;

use application_isolation::*;
use application_lifecycle::*;
use application_network::*;
use application_process_io::*;
use application_registry::*;
use application_repository_listing::*;
use application_user_layer::*;
use executable_leases::*;
use generation_control::*;
use generation_recovery::*;
use generation_stream::*;
use generation_worker::*;
use hardware_input::*;
use hardware_power::*;
use hardware_routing::InputRouting;
use hardware_seat::*;
use hardware_state::*;
pub use rendering::*;
use service_admission::*;
use service_capture::*;
use service_capture_encoder::*;
use service_control::*;
use service_process_priority::*;
use service_resource_control::*;
pub use wayland_client::*;
use wayland_clipboard_history::*;
#[cfg(test)]
use wayland_core::*;
use wayland_core::{PendingClientEvent, PendingClientEvents};
pub use wayland_data_transfer::*;
use wayland_descriptor_accounts::*;
use wayland_extensions::*;
use wayland_frame_presentation::*;
use wayland_frames::*;
use wayland_popup_grab::*;
use wayland_receive_mediation::*;
pub use wayland_xwayland::*;
pub use windows::*;

/// The focus one pointer position is delivered with: the surface, where its
/// own corner is shown on the desktop, and how many desktop pixels one of its
/// own is shown as. See `PointerFocusTarget`.
#[derive(Clone, Debug, PartialEq)]
struct PointerFocusSignature<T> {
    surface: T,
    origin: (f64, f64),
    scale: f64,
}

#[derive(Clone, Debug, PartialEq)]
struct PointerDeliverySignature<T> {
    location: crate::model::Point,
    focus: Option<PointerFocusSignature<T>>,
}

#[derive(Clone, Debug)]
struct PendingPointerMotion {
    delivery: PointerDeliverySignature<WlSurface>,
    time: u32,
}

#[derive(Clone, Debug)]
struct PendingRelativePointerMotion {
    focus: PointerFocusSignature<WlSurface>,
    motion: RelativePointerMotion,
}

fn coalesce_pointer_motion<T>(pending: &mut Option<T>, newest: T, retain: bool) -> Option<T> {
    if retain {
        *pending = Some(newest);
        None
    } else {
        // A newly deliverable absolute position supersedes any older retained
        // one, so recovery emits exactly one catch-up rather than replaying a
        // trail the pointer no longer occupies.
        *pending = None;
        Some(newest)
    }
}

fn pointer_delivery_is_redundant<T: PartialEq>(
    delivered: Option<&PointerDeliverySignature<T>>,
    actual_focus: Option<&T>,
    requested: &PointerDeliverySignature<T>,
    grabbed: bool,
) -> bool {
    delivered == Some(requested)
        // Grabbed seats keep grab focus while hit-testing underneath; treating that mismatch as
        // focus damage floods slow clients.
        && (grabbed || actual_focus == requested.focus.as_ref().map(|focus| &focus.surface))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PointerRouteChange {
    PointerMoved,
    /// The pointer is exactly where it was, and the desktop underneath it
    /// changed: a menu opened, a window appeared or went away, the generation
    /// moved something.
    DesktopMoved,
}

/// Held presses ignore DesktopMoved (e.g. a right-click menu opening under a stationary cursor must
/// not steal the release) unless no surface is held.
fn pointer_route_may_move(
    change: PointerRouteChange,
    buttons_held: bool,
    seat_holds_a_surface: bool,
) -> bool {
    match change {
        PointerRouteChange::PointerMoved => true,
        PointerRouteChange::DesktopMoved => !buttons_held || !seat_holds_a_surface,
    }
}

/// Keeps route when the surface under the pointer also covers the press origin, preventing mouse
/// jitter from selecting into a menu opened under the cursor.
fn held_press_keeps_its_route<T: PartialEq>(
    under_pointer: Option<&T>,
    under_press_origin: Option<&T>,
) -> bool {
    under_pointer.is_some() && under_pointer == under_press_origin
}

/// Only Smithay's physical `implicit_press` on `moving` itself is taken over (never popup grabs or
/// client DnD gestures); taking a press held on a different window would leave that window deaf to
/// the pointer.
fn a_move_takes_over_its_press(
    implicit_press: bool,
    pressed_window: Option<u64>,
    moving: u64,
) -> bool {
    implicit_press && pressed_window == Some(moving)
}

/// Generation snapshots may follow the shared cursor ahead of the input queue.
/// Client routing must wait for the ordered physical event and its raw motion.
#[derive(Default)]
struct PointerPositions {
    generation: crate::model::Point,
    input: crate::model::Point,
}

impl PointerPositions {
    fn observe_for_generation(&mut self, position: crate::model::Point) {
        self.generation = position;
    }

    fn deliver(&mut self, position: crate::model::Point) {
        self.input = position;
        self.generation = position;
    }
}

/// Kept separate because `position` overwrites (latest wins) while `relative` accumulates (every
/// delta is real hand travel distance).
#[derive(Default)]
struct PendingPointerInput {
    position: Option<(crate::model::Point, u32)>,
    relative: Option<RelativePointerMotion>,
}

struct PointerConstraintCandidate {
    surface: WlSurface,
    /// Where the constrained surface's own coordinates begin on screen. A
    /// client states its region in them, and the pointer is held in the
    /// desktop's.
    origin: SmithayPoint<i32, Logical>,
    /// The part of the window that belongs to the client. A region is cut back
    /// to it, so a client cannot confine the pointer onto chrome the generation
    /// drew around it. For a fitted window it is the picture, never its bars.
    bounds: Rect,
    /// Desktop pixels per surface pixel: one for every ordinary window, and
    /// the factor a fitted picture is shown at. A region and a cursor hint
    /// the client states in its own units are measured through it as well.
    scale: f64,
}

/// A pointer constraint the broker has granted, kept so that it can be taken
/// back without asking who has it.
#[derive(Clone)]
struct GrantedPointerConstraint {
    surface: WlSurface,
    origin: SmithayPoint<i32, Logical>,
    /// Cached at grant time because the constraint can end after the surface is already destroyed.
    client_scale: f64,
    /// Where the pointer stood when the desktop borrowed it from this hold,
    /// while it is borrowed: the program still holds the pointer as far as it
    /// can tell, and this is where the pointer goes back to so that it does.
    lent_from: Option<crate::model::Point>,
}

/// One top-level application reporter's last bounded role-root replacement.
/// Process identities stay only in broker memory; the performance snapshot
/// receives the aggregate partition they produce, never these roots.
#[derive(Clone, Debug)]
struct RegisteredApplicationProcessRoles {
    application_id: String,
    launch_pid: u32,
    roots: Vec<ApplicationProcessRoleRoot>,
}

pub struct WaylandState {
    display_handle: DisplayHandle,
    /// Per-client outbound socket backpressure records, maintained for every
    /// client created on this display by [`WaylandDisplayObserver`].
    client_backpressure: Arc<WaylandClientRegistry>,
    /// The monotonic, content-free fact recorded directly beside libinput.
    /// Timeout policy remains in the replaceable desktop generation.
    physical_activity: Arc<PhysicalActivity>,
    keyboard_led_sender: Option<KeyboardLedSender>,
    compositor: CompositorState,
    shm: ShmState,
    _output_manager: OutputManagerState,
    source_colors: wayland_color_integration::NativeColorDescriptions,
    _viewporter: ViewporterState,
    _fractional_scale: FractionalScaleManagerState,
    _presentation: PresentationState,
    /// Lets a surface declare that it shows a game, a video or a photo, which
    /// decides with the person's display settings whether a display it covers
    /// may vary its refresh rate.
    _content_type: ContentTypeState,
    /// Lets a surface ask for its frames to be shown without waiting for
    /// vertical blank. Honoured only for the window covering a whole display.
    _tearing_control: GlobalId,
    /// The standard native Wayland request for holding compositor idle policy
    /// off. The broker retains only resource/surface lifetime; the generation
    /// decides that these requests suppress automatic locking.
    _idle_inhibit: IdleInhibitManagerState,
    idle_inhibiting_surfaces: Vec<NativeIdleInhibitor>,
    /// Standard inhibitors held through one of the private application buses,
    /// reconciled by `Runtime` from broker-tracked launches.
    dbus_idle_inhibitors: Vec<ApplicationIdleInhibitor>,
    /// Something happened that can change which inhibitors count, such as a
    /// commit on a surface holding one. Whether the account did change is
    /// settled against [`Self::announced_idle_inhibitors`].
    idle_inhibitors_changed: bool,
    /// The account the generation was last told had changed, for as long as
    /// every state it is handed still carries exactly that account.
    announced_idle_inhibitors: Option<Vec<ApplicationIdleInhibitor>>,
    xdg_shell: XdgShellState,
    /// Standard, revocable handles by which a client can name one of its
    /// toplevels to an out-of-process desktop service. The broker owns only the
    /// surface-to-handle fact; the generation decides what a handle means to a
    /// particular feature.
    _xdg_exporter: GlobalId,
    exported_parent_handles: Vec<ExportedParentHandle>,
    _xdg_importer: GlobalId,
    _xdg_dialog: XdgDialogState,
    imported_parents: Vec<wayland_window_relations::ImportedParent>,
    foreign_parent_bindings: Vec<wayland_window_relations::ForeignParentBinding>,
    /// Broker echoes the client's requested mode as `WindowDecoration` and leaves policy to the
    /// generation; without this global, toolkits expecting server-side decorations draw no title
    /// bar at all.
    _xdg_decoration: XdgDecorationState,
    _xdg_toplevel_drag_manager: GlobalId,
    /// Live xdg-toplevel-drag objects, keyed by the data source they wrap.
    toplevel_drags: Vec<ToplevelDragSession>,
    /// Required so clients and X servers learn which GPU node to render on; without it, an X server
    /// guesses a node it may lack permission to open and falls back to software.
    dmabuf: DmabufState,
    /// Advertised global, scanout device, and render-node format/modifier offer; kept `None` until
    /// a graphics device exists because feedback naming no device is worse than omitting the
    /// global.
    dmabuf_global: Option<DmabufGlobal>,
    /// Xwayland lacks dmabuf tranche preference ordering, so it is offered only formats the render
    /// daemon also imports.
    x_dmabuf_global: Option<DmabufGlobal>,
    /// A headless scenario's program is told its GPU buffers were imported.
    #[cfg(test)]
    imports_every_dmabuf: bool,
    /// How often `forget_controlled_popup` ran, for a test that shows an X
    /// menu the launch limit refused costs nothing when it goes.
    #[cfg(test)]
    forget_controlled_popup_runs: usize,
    dmabuf_device: Option<DrmNode>,
    dmabuf_offer: Option<DmabufOffer>,
    /// Explicit GPU timeline sync needed by stacks like NVIDIA that omit implicit dmabuf fences
    /// (preventing stale-buffer flicker after commit); `None` until a graphics device exists
    /// because timelines import on a device.
    explicit_sync: Option<DrmSyncobjState>,
    /// Bounds blocking fallback workers when the kernel accepts syncobj without eventfd wakeup so
    /// the compositor loop never blocks.
    explicit_sync_fallback_workers: Arc<AtomicUsize>,
    /// What each launch makes the broker keep open, and the share of the
    /// descriptor table it is held to.
    descriptor_accounts: DescriptorAccounts,
    /// Queued dmabuf imports awaiting the renderer on `Runtime`, answered by
    /// `Runtime::import_pending_dmabufs` before the raising dispatch returns.
    pending_dmabuf_imports: Vec<(Dmabuf, ImportNotifier)>,
    /// Holds the xwayland-shell protocol global and template for per-server tables; nothing is ever
    /// paired through this instance directly.
    xwayland_shell: XWaylandShellState,
    /// Per-server pairing tables: SeedDesk runs one Xwayland per app, so serials collide across
    /// servers and tables must drop on server exit.
    xwayland_shell_servers: HashMap<XwmId, XWaylandShellState>,
    /// Server selected by Smithay via `XwmHandler::xwm_state` before every shell-state lookup,
    /// routing both pairing paths to that X server's own table.
    xwayland_shell_server: Option<XwmId>,
    /// Fallback table used if no server was named (unreachable while Smithay names one), preventing
    /// unattributed pairings from polluting any real server's table.
    xwayland_shell_unattributed: XWaylandShellState,
    /// Desktop shell extension for non-window surfaces (tray icons, applets, readouts), kept alive
    /// for the entire session.
    _shell: GlobalId,
    /// Ordered broker-side history of adopted `RetainedScenePayload` deltas
    /// per `(plane, for_capture, scene_id)` so intermediate compositions
    /// between VBlanks or captures never get dropped before reaching the daemon.
    retained_scene_history: rendering::daemon_host::RetainedSceneStreamHistory,
    /// One entry per running X server, and one running X server per launched
    /// application that asked for one.
    xwayland: Vec<XwaylandInstance>,
    clipboard_offer: Option<ClipboardOffer>,
    /// Monotonic clipboard revision; async client reads with stale revisions must not overwrite
    /// newer selections.
    clipboard_revision: u64,
    clipboard_client_source: Option<SelectionSource>,
    transfer_receives: TransferReceives,
    clipboard_intent: u64,
    /// Newest generation picture job, independent of the selection being preserved.
    clipboard_picture_job: u64,
    /// Whether the generation asked the clipboard history to keep that job's copy.
    clipboard_picture_remember: bool,
    clipboard_history: ClipboardHistory,
    /// Returns a fully materialized client clipboard to the event loop, where
    /// the broker can atomically become its new owner.
    clipboard_capture_sender: channel::Sender<FinishedClipboardCapture>,
    clipboard_spool_directory: PathBuf,
    clipboard_capture_workers: ClipboardCaptureWorkers,
    /// Cached generation-converted representations of the current selection by media type; must be
    /// cleared whenever the selection changes.
    clipboard_derived: DerivedClipboard,
    /// Pastes standing open on a derived media type nothing has produced yet.
    /// Filled inside a Wayland dispatch and drained by the event loop, which
    /// is the only place the registry and launch machinery are reachable.
    pending_clipboard_conversions: Vec<PendingClipboardConversion>,
    /// Mirrors Smithay's focused clipboard client (Smithay doesn't expose it) to seed data devices
    /// created after focus.
    clipboard_focus: Option<ClientId>,
    /// Event-loop handle stored on `WaylandState` (rather than only `Runtime`) so Wayland dispatch
    /// can drive multi-round-trip X11 selection transfers.
    loop_handle: LoopHandle<'static, Runtime>,
    /// Window-menu extension global; the broker relays client declarations and picks while
    /// generation policy decides menu display and actions.
    _window_menu_manager: GlobalId,
    /// The live window menus, one per surface its client asked for one on.
    /// Kept here rather than only in each object's own data so the broker can
    /// go from a canonical window to the entries its client declared.
    window_menus: Vec<WindowMenu>,
    /// Lets a client declare a control of its own whose primary press the
    /// rest of the desktop never sees, such as a button that starts pointing
    /// at a widget anywhere on the desktop.
    _press_trigger_manager: GlobalId,
    press_triggers: Vec<PressTrigger>,
    /// Lets the Mutator and Settings say one of their surfaces shows
    /// something the person decides (`seeddesk-host-card-v1`).
    _host_card_manager: GlobalId,
    /// Surfaces allowed to declare a host card, until surface destruction.
    host_cards: Vec<HostCardSurface>,
    /// Lets a window of one launch show content of another
    /// (`seeddesk-hosted-content-v1`).
    _hosted_content_manager: GlobalId,
    hosted_contents: Vec<wayland_hosted_content::HostedContent>,
    /// Recent physical/agent presses on app surfaces; required evidence before xdg-activation may
    /// grant keyboard focus or a service launch may join a controlled family.
    recent_user_intents: VecDeque<PhysicalUserIntent>,
    /// The standard activation global and the broker-authenticated grants it
    /// issued. Smithay owns the opaque protocol objects; the parallel bounded
    /// queue carries only the facts SeedDesk independently verified.
    xdg_activation: XdgActivationState,
    activation_grants: VecDeque<ActivationGrant>,
    /// Generic content-free application phase reporting. Each recorder is
    /// bound to the immutable application identity on its Wayland client.
    _application_performance_manager: GlobalId,
    /// Transient role roots reported by an authenticated top-level process and
    /// independently confined to the exact application launch it belongs to.
    application_process_roles:
        BTreeMap<DesktopApplicationInstance, RegisteredApplicationProcessRoles>,
    /// Widget-inspection global; the broker translates surface/resource IDs, the generation drives
    /// queries/presentation, and each client runs its own hit test.
    _widget_inspector_manager: GlobalId,
    widget_inspectors: Vec<WidgetInspector>,
    pointer_assist: pointer_assist::AssistedPointer,
    target_geometry_provider: Option<WidgetInspector>,
    last_target_geometry: Option<crate::desktop_protocol::DesktopTargetGeometry>,
    active_desktop_pick: Option<ActiveDesktopPick>,
    window_sessions: Vec<service_window_access::WindowSession>,
    pending_app_calls: Vec<service_app_calls::PendingAppCall>,
    next_app_call_query: u32,
    window_input_in_progress: Vec<crate::window_access::RemoteWindowInput>,
    confirmed_window_popups: Vec<service_window_access::ConfirmedWindowPopup>,
    window_popup_origins: Vec<service_window_access::WindowPopupOrigin>,
    window_launch_origins:
        BTreeMap<DesktopApplicationInstance, service_window_access::RemoteInputOrigin>,
    window_device_pool: Vec<service_window_access::WindowDevices>,
    window_keyboard_focus: Vec<(
        smithay::reexports::wayland_server::protocol::wl_keyboard::WlKeyboard,
        WlSurface,
    )>,
    window_pointer_focus: Vec<(
        smithay::reexports::wayland_server::protocol::wl_pointer::WlPointer,
        WlSurface,
        Serial,
    )>,
    keyboard_repeat: (i32, i32),
    retained_input: focus_retention::RetainedInput,
    next_widget_pick_id: u64,
    /// Buffered during Wayland dispatch so no policy runs inside protocol callbacks.
    pending_client_events: PendingClientEvents,
    window_probes: Vec<window_recovery::PendingWindowProbe>,
    seat_state: SeatState<Self>,
    data_device: DataDeviceState,
    /// The clipboard for programs with no window, such as `wl-copy` and
    /// `wl-paste`, in both data-control protocols. Each reads and replaces the
    /// same selection as `data_device`.
    data_control: smithay::wayland::selection::ext_data_control::DataControlState,
    wlr_data_control: smithay::wayland::selection::wlr_data_control::DataControlState,
    /// Canonical surface handle and sole announced output for a core Wayland drag icon; Smithay
    /// owns the grab/transfer while the broker renders and scales the icon.
    client_dnd_icon: Option<ClientDndIcon>,
    /// Most recent `wl_pointer.set_cursor` surface, hotspot, and sole announced output; kept
    /// independently of temporary shell cursor overrides so app cursors resume without another
    /// client request.
    client_cursor_surface: Option<ClientCursorSurface>,
    /// Whether a client is dragging something right now. The icon above says
    /// nothing about it: a drag may carry no picture at all, and one that does
    /// still has to be recognised before its first frame.
    active_drag: Option<crate::desktop_protocol::ActiveDrag>,
    next_drag_id: u64,
    /// Exact implicit-grab role while delegating one synchronous StartDrag.
    drag_start_pointer: bool,
    /// Deferred out of Wayland dispatch because starting X drag bridges spawns a process.
    x_drag_bridges_requested: bool,
    /// Tracks live core data source roles even before any extension object exists so toplevel-drag
    /// can reject already-used sources.
    data_source_uses: Vec<(WlDataSource, DataSourceUse)>,
    /// How many media type names each live data source has offered, for every
    /// data source protocol, so each offer is held to the same limits.
    offered_mime_names:
        HashMap<smithay::reexports::wayland_server::backend::ObjectId, OfferedMimeNames>,
    seat: Seat<Self>,
    keyboard: KeyboardHandle<Self>,
    desktop_keyboard: crate::desktop_protocol::DesktopKeyboard,
    desktop_input_routing: crate::desktop_protocol::DesktopInputRouting,
    _tablet_manager: smithay::wayland::tablet_manager::TabletManagerState,
    tablet_cursor_tool: Option<u64>,
    tablet_cursor_images: BTreeMap<u64, CursorImageStatus>,
    keyboard_delivery: wayland_keyboard_delivery::KeyboardDeliveryObjects,
    pointer: PointerHandle<Self>,
    touch: TouchHandle<Self>,
    _cursor_shape_manager: CursorShapeManagerState,
    /// Pointer-constraints global; grants are gated by `PointerConstraintPolicy` and whether the
    /// requesting window holds keyboard focus.
    _pointer_constraints: PointerConstraintsState,
    _relative_pointer: RelativePointerManagerState,
    _pointer_gestures: PointerGesturesState,
    /// Text input for every client, and the input-method and virtual-keyboard
    /// globals for the one application the generation names as the seat's
    /// input method.
    input_method: wayland_input_method::InputMethodGlobals,
    /// The pointer the thread following the mouse writes, so a constraint the
    /// loop thread grants reaches the thread that has to honour it.
    physical_pointer: Arc<SharedPointer>,
    /// Whether any client has ever asked to hold the pointer. Until one has,
    /// there is no constraint state anywhere to reconcile and the desktop never
    /// looks for any.
    pointer_constraints_asked: bool,
    /// Caches surface origin so pointer release still places the cursor if the window closes before
    /// release.
    granted_pointer_constraint: Option<GrantedPointerConstraint>,
    /// Cursor requested by the surface under the pointer; resets to the default pointer on surface
    /// leave so stale requests never linger.
    pointer_cursor: PointerCursor,
    /// Whether that ask has changed since a state carrying it was last handed
    /// to the generation. A client naming a cursor for a pointer nobody moved
    /// is news the desktop has no other way of hearing.
    pointer_cursor_changed: bool,
    /// Last motion route sent to clients; deduplicates identical motion/frame pairs when generation
    /// responses arrive faster than input.
    last_pointer_delivery: Option<PointerDeliverySignature<WlSurface>>,
    /// Latest absolute motion buffered while the focused client's socket exceeds high-water;
    /// buttons, focus, keys, configures, and relative scrolling keep ordered delivery.
    pending_pointer_motion: Option<PendingPointerMotion>,
    /// Accumulated hand motion owed to the focused client while its socket is
    /// above the high-water mark, so relative pointer events neither flood a
    /// stalled socket nor lose travel distance.
    pending_relative_pointer_motion: Option<PendingRelativePointerMotion>,
    /// Physical held buttons (oldest first); tracked separately because popups/drags hijack
    /// Smithay's implicit grab.
    pressed_pointer_buttons: Vec<u32>,
    /// Source evidence for each held physical button. Only a serial delivered
    /// to the Wayland seat can authorize an exact native move origin.
    held_pointer_presses: HeldPointerPresses,
    /// Origin of the first held button; kept until the last button releases so chorded presses
    /// don't move it.
    pressed_pointer_origin: Option<crate::model::Point>,
    /// Buttons pressed under a modal claim; their releases are swallowed even if the modal closes
    /// first.
    modal_pointer_buttons: Vec<u32>,
    /// Buttons whose press a client's press trigger held back. Their releases
    /// are held back from clients and the generation alike, so neither ever
    /// sees half of a click the trigger took whole.
    triggered_pointer_buttons: Vec<u32>,
    /// Whether the corresponding touchpad gesture began on a client rather
    /// than under a modal shell claim. Updates and the matching end must
    /// follow the same route as their begin.
    pointer_swipe_routed: Option<u32>,
    pointer_pinch_routed: Option<u32>,
    windows: Vec<WindowRecord>,
    popups: PopupManager,
    /// Only the physical seat's explicit popup chain. A generation-selected
    /// root change retires this authority before the new keyboard enter.
    physical_popup_grab: Option<(u64, smithay::desktop::PopupGrab<Self>)>,
    /// Every surface a client offered the shell instead of a window, oldest
    /// first: tray icons and whatever else a generation reads a role name as.
    inlays: Vec<InlayRecord>,
    /// The standard layer shell's own record of panels; the broker's account
    /// of each is its inlay record.
    layer_shell: smithay::wayland::shell::wlr_layer::WlrLayerShellState,
    focused_layer_surface: Option<u64>,
    window_lists: wayland_window_lists::WindowLists,
    /// Which launches may use third-party desktop tools, and who is copying
    /// the screen.
    desktop_tools: wayland_desktop_tools::DesktopTools,
    open_path_links: Vec<crate::desktop_protocol::OpenPathLinkQuestion>,
    open_path_links_changed: bool,
    screen_copies: wayland_screen_copy::ScreenCopies,
    /// Set when offered inlays change; forces an immediate generation round trip because a new
    /// inlay has no geometry until the generation assigns one.
    inlays_changed: bool,
    /// Set when a window is adopted or first commits a buffer; forces a generation request so the
    /// window gets a layout rectangle before configuration and chrome on its first drawn frame.
    windows_changed: bool,
    next_window_id: u64,
    /// Maps each live Wayland `ClientId` onto the opaque connection identity
    /// reported on every canonical window of that connection.
    client_connections: HashMap<ClientId, u64>,
    next_client_connection: u64,
    next_inlay_id: u64,
    focused_window: Option<u64>,
    state_revision: u64,
    desktop: DesktopWorker,
    desktop_error: Option<String>,
    /// The desktop the generation was asked against when it first failed, kept
    /// beside the error so the rejection and the state that produced it are
    /// reported together rather than one without the other.
    desktop_failure_shape: Option<String>,
    pointer_positions: PointerPositions,
    /// Generation-visible account of active capture streams; the underlying renderer and consumer
    /// streams live on `Runtime`.
    desktop_captures: Vec<DesktopCapture>,
    desktop_service_sockets: Vec<crate::desktop_protocol::DesktopServiceSocketLease>,
    /// Bounded, trusted-launch-resolved state published by standard services
    /// on applications' otherwise private session buses.
    desktop_application_session_control: ApplicationSessionControl,
    desktop_power: crate::desktop_protocol::PowerState,
    /// The newest bar control impulses the generation's answers carried, for every world feed
    /// to take once each.
    world_control_impulses: rendering::world_feed::ImpulseLedger,
    desktop_outputs: Vec<Rect>,
    /// The physical displays behind `desktop_outputs`, in the same order.
    desktop_displays: Vec<DesktopDisplay>,
    desktop_disabled_displays: Vec<DesktopDisplay>,
    desktop_display_change: DisplayChange,
    desktop_prepared_executables: Vec<crate::desktop_protocol::PreparedExecutable>,
    /// Broker-owned background-work unavailability state reported in every
    /// desktop state while the background-work cgroup is absent or invalid.
    desktop_background_work_unavailable: Option<crate::desktop_protocol::BackgroundWorkUnavailable>,
    /// The `wl_output` globals behind `desktop_outputs`, in the same order, so
    /// a window's surface can be told which display it entered.
    desktop_output_globals: Vec<Output>,
    desktop_appearance: DesktopAppearance,
    /// When each transition the adopted appearance carries started.
    presentation_tracks: presentation_tracks::PresentationTracks,
    cursor_swing: cursor_swing::CursorSwingPlayer,
    cursor_fun: cursor_fun::CursorFunPlayer,
    cursor_companion: cursor_companion::CursorCompanionPlayer,
    desktop_scene: Vec<SolidSceneElement>,
    desktop_scene_rasters: Vec<RasterSceneElement>,
    /// Content hash of `desktop_scene` recomputed on every replacement so the generation can
    /// reference an already-composed scene instead of resending it.
    desktop_scene_id: u64,
    /// Monotonic adoption count; kept distinct from desktop_scene_id (a hash that can collide
    /// across A->B->A).
    desktop_scene_revision: u64,
    /// Adoption count for `desktop_appearance.foreground`, kept apart from
    /// `desktop_scene_revision` so foreground updates never re-compose the shell.
    desktop_foreground_revision: u64,
    /// Adoption count for `desktop_appearance.decorative_overlay`, kept apart
    /// from `desktop_scene_revision` so pointer flair never re-composes the shell.
    desktop_overlay_revision: u64,
    /// Generation-declared shell composition used only for application
    /// monitor capture. Consent and capture controls are absent from this
    /// scene; the broker validates and renders it without interpreting why.
    desktop_capture_scene: Vec<SolidSceneElement>,
    desktop_capture_scene_rasters: Vec<RasterSceneElement>,
    desktop_capture_scene_id: u64,
    desktop_capture_scene_revision: u64,
    desktop_capture_scene_plane: ScenePlane,
    /// The desktop's own art under every window, and what it is. It travels
    /// and is compared exactly like the scene, and apart from it: the two
    /// change on entirely different schedules.
    desktop_background: Vec<SolidSceneElement>,
    desktop_background_rasters: Vec<RasterSceneElement>,
    desktop_background_id: u64,
    desktop_background_revision: u64,
    /// Adoption count for `desktop_appearance.unmagnified`, kept apart from
    /// the scene so moving or changing unmagnified art never forces any
    /// display to re-compose its scene.
    desktop_unmagnified_revision: u64,
    /// Content identity of the broker-validated repository app catalog this
    /// desktop state was composed against.
    desktop_repository_catalog_id: String,
    /// Kept separate from appearance so a generation cannot publish its own theme permissions.
    desktop_theme_access: Option<std::sync::Arc<crate::desktop_protocol::DesktopThemeAccess>>,
    desktop_persistent_state: serde_json::Value,
    pending_application_placements: VecDeque<ApplicationPlacement>,
    /// Launches that have been asked for and are not on screen yet, oldest
    /// first, so what a person waits for after pressing a shortcut can be
    /// measured rather than guessed at.
    pending_launch_timings: VecDeque<LaunchTiming>,
    pending_move_request: Option<PendingMoveRequest>,
    /// Client window-management state requests queued for the generation, coalesced to at most the
    /// newest request per window per dispatch cycle.
    pending_window_state_requests: Vec<PendingWindowStateRequest>,
    /// Held keys hidden from clients (value = KeyPress::broker_owned) so releases bypass clients
    /// yet still notify the generation.
    intercepted_keys: HashMap<smithay::backend::input::Keycode, bool>,
    /// Typing the generation asked to have kept for a launch whose window has
    /// not arrived. See [`keyboard_hold`].
    keyboard_hold: keyboard_hold::KeyboardHoldQueue,
    /// The mouse buttons the generation keeps for itself, and the pointer it
    /// holds still for programs. See [`pointer_hold`].
    claimed_pointer_buttons: Vec<u32>,
    pointer_hold: Option<crate::desktop_protocol::PointerHold>,
    claimed_swipe_fingers: Vec<u32>,
    /// Whether the swipe under way began with a claimed finger count, so
    /// that its movements and its end follow its beginning to the
    /// generation rather than to the program under the pointer.
    desktop_swipe: bool,
    pointer_borrowed: bool,
    input_access: crate::desktop_protocol::InputAccess,
    sticky_modifiers: StickyModifiers,
    /// The newest press the claim kept from a program, which the desktop may
    /// hand back as a click once its release has been kept too.
    kept_pointer_click: Option<pointer_hold::KeptPointerClick>,
    redraw_requested: RedrawRequest,
}

/// Per-surface inhibitor count paired with the connection's kernel-resolved launch identity at
/// creation, keeping quota accounting independent of dying clients and isolated per launch.
struct NativeIdleInhibitor {
    surface: WlSurface,
    count: u32,
    application: Option<ApplicationConnectionIdentity>,
}

/// Limits per-output frame composition to affected outputs (crucial for high-FPS single-window
/// repaints); unlocalizable changes fall back to `Everything` to preserve correctness.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
enum RedrawRequest {
    #[default]
    Nothing,
    Everything,
    /// Redraws only outputs intersecting these rects, bounded by `MAX_REDRAW_REGIONS` so heavy
    /// commit bursts fall back to `Everything` rather than checking excessive rectangles.
    Regions(Vec<Rect>),
}

/// How many separate damage rectangles one dispatch cycle keeps apart before
/// it stops distinguishing them. Generous next to any real display count, and
/// small enough that the intersection test stays trivial.
const MAX_REDRAW_REGIONS: usize = 32;

impl RedrawRequest {
    fn everything(&mut self) {
        *self = Self::Everything;
    }

    /// Adds `rectangle` unless already present, preventing repeated single-window repaints in one
    /// dispatch cycle from hitting `MAX_REDRAW_REGIONS`.
    fn region(&mut self, rectangle: Rect) {
        let exhausted = match self {
            Self::Everything => return,
            Self::Nothing => {
                *self = Self::Regions(vec![rectangle]);
                return;
            }
            Self::Regions(regions) => {
                if regions.contains(&rectangle) {
                    return;
                }
                if regions.len() < MAX_REDRAW_REGIONS {
                    regions.push(rectangle);
                    return;
                }
                true
            }
        };
        if exhausted {
            self.everything();
        }
    }

    fn take(&mut self) -> Self {
        std::mem::take(self)
    }
}

/// Signal-safe lock snapshot; a later unlock cannot clear a lock observed when stop was requested.
struct AccountRecoveryLock(AtomicU8);
impl AccountRecoveryLock {
    const LOCKED: u8 = 1;
    const STOP: u8 = 2;
    const PRESERVE: u8 = 4;
    fn new() -> Self {
        Self(AtomicU8::new(Self::LOCKED))
    }
    fn set_locked(&self, locked: bool) {
        if locked {
            let _ = self
                .0
                .try_update(Ordering::SeqCst, Ordering::SeqCst, |state| {
                    Some(
                        state
                            | Self::LOCKED
                            | if state & Self::STOP != 0 {
                                Self::PRESERVE
                            } else {
                                0
                            },
                    )
                });
        } else {
            self.0.fetch_and(!Self::LOCKED, Ordering::SeqCst);
        }
    }
    fn request_stop(&self) {
        let _ = self
            .0
            .try_update(Ordering::SeqCst, Ordering::SeqCst, |state| {
                Some(
                    state
                        | Self::STOP
                        | if state & Self::LOCKED != 0 {
                            Self::PRESERVE
                        } else {
                            0
                        },
                )
            });
    }
    fn preserve_locked(&self) -> bool {
        self.0.load(Ordering::SeqCst) & Self::PRESERVE != 0
    }
}
#[cfg(test)]
#[test]
fn account_restart_cannot_clear_a_lock_observed_at_the_stop_request() {
    let locked = AccountRecoveryLock::new();
    locked.request_stop();
    locked.set_locked(false);
    assert!(locked.preserve_locked());
    let unlocked = AccountRecoveryLock::new();
    unlocked.set_locked(false);
    unlocked.request_stop();
    assert!(!unlocked.preserve_locked());
    // A protection arriving during shutdown makes its outcome uncertain.
    unlocked.set_locked(true);
    unlocked.set_locked(false);
    assert!(unlocked.preserve_locked());
}

struct Runtime {
    loop_handle: LoopHandle<'static, Runtime>,
    wayland: WaylandState,
    session: SeatSession,
    /// The thread that follows the physical input devices. Nothing else in
    /// this process touches libinput; see `crate::input_thread`.
    input: InputThread,
    gpu_policy: hardware_gpu::GpuPolicy,
    render_mode: hardware_render_mode::RenderModeState,
    device_paths: HashMap<libc::dev_t, PathBuf>,
    devices: HashMap<DrmNode, DeviceRuntime>,
    effects_disabled: bool,
    /// The render daemon of a headless session's theme world, whose displays
    /// no device drives.
    #[cfg(test)]
    virtual_world: Option<rendering::daemon_host::RenderDaemonHost>,
    background_steps_armed: bool,
    cursor_sleep_armed: bool,
    cursor_companion_steps_armed: bool,
    /// The headless session harness's displays, which no device scans out.
    /// A real session has only `devices`.
    #[cfg(test)]
    virtual_outputs: BTreeMap<u32, SurfaceRuntime>,
    #[cfg(test)]
    software_rendering: Option<headless::software_rendering::SoftwareRendering>,
    /// What the headless session harness records in place of starting a
    /// program: a real session starts every launch it accepts.
    #[cfg(test)]
    launch_stub: Option<headless::launches::LaunchStub>,
    /// The broker-owned pixels retained by the generation's declarative held
    /// frame, plus the just-released frame kept only until the response's
    /// action has had its one chance to crop it into the clipboard.
    held_desktop: Option<HeldDesktopPixels>,
    retired_held_desktop: Option<HeldDesktopPixels>,
    next_held_desktop_revision: u64,
    /// Frames waiting for this thread to sleep after a long piece of work.
    realtime_rest: hardware_state::realtime_rest::RealtimeRest<(DrmNode, crtc::Handle)>,
    /// Raw HID nodes matching the active generation's declared products,
    /// granted through the installed fixed HID service.
    hid_access: HidDeviceAccess,
    model: CompositorModel,
    pressed_keys: HashMap<String, HashSet<smithay::backend::input::Keycode>>,
    input_routing: InputRouting,
    /// Opt-in deterministic input-event admission observation; no production copy.
    #[cfg(test)]
    headless_input_events: Option<Vec<headless::input_probe::InputAdmission>>,
    tablets: wayland_tablet::Tablets,
    /// Pointer input mouse keys made, applied ahead of the pointer thread's
    /// on the next drain, which is the same turn of the loop that carried out
    /// the desktop's answer asking for it.
    synthetic_input: VecDeque<InputMessage>,
    /// Mouse keys' presses, counted down from the top so they never meet the
    /// pointer thread's own count of the hand's presses.
    keypad_press_sequence: u64,
    /// The buttons mouse keys are holding down, which only they may let go.
    keypad_buttons: Vec<u32>,
    application_session: ApplicationSession,
    /// logind session record each launch enters (governing privilege requests); `None` where
    /// unavailable, preserving refusal behavior.
    login_session: Option<LoginSession>,
    /// The broker endpoint private-bus services connect to after atomically
    /// changing a per-launch record. The connection carries no bytes; kernel
    /// peer credentials resolve it to `application_children`.
    application_session_control_notify: PathBuf,
    /// A periodic safety scan releases a record whose helper was killed before
    /// it could connect to the notification socket.
    last_application_session_control_scan: Instant,
    application_idle_inhibitor_socket: PathBuf,
    /// Live helper connections keyed by a broker-minted identifier. Kernel
    /// peer PID/start-time identity and socket EOF, rather than application
    /// text or a mutable file, own each lifetime.
    application_idle_inhibitor_connections: BTreeMap<u64, ApplicationIdleInhibitorConnection>,
    /// Reason X11 cannot start (missing, unusable, or unpinned X server); Wayland and the desktop
    /// keep running while X11 launches report this exact refusal.
    xwayland_refusal: Option<String>,
    /// What ends an X server that holds up the desktop, started with the
    /// first X server's window manager. See [`application_x_server_waits`].
    x_server_waits: Option<application_x_server_waits::XServerWaits>,
    /// Whether the person was told this session that X11 programs draw
    /// without the graphics card. Once is enough: every later X server runs
    /// on the same machine with the same drivers.
    x_acceleration_notice_given: bool,
    application_children: Vec<ApplicationChild>,
    /// Counter-only kernel accounting for each registered launch. It is
    /// broker-owned because attaching programs and making child cgroups are
    /// privileged; applications receive only its numeric publication.
    application_network: ApplicationNetworkAccounting,
    /// Every process's storage counters, read with the broker's privilege on
    /// a thread of its own; applications receive only its publication.
    process_io: ProcessIoAccounting,
    /// Broker-owned live state, status publication, and off-event-loop Retry
    /// worker for background-work resource control.
    background_work: BackgroundWorkController,
    /// Handle to activate dedicated cores on the process-priority endpoint
    /// once Retry adopts a valid background-work partition.
    process_priority: Option<ProcessPriorityHandle>,
    /// The one bounded worker which freezes raw evidence after a failed
    /// SeedDesk-built application process. Failure to prepare it never costs
    /// the desktop session; it only costs that session automatic capsules.
    application_crash_recorder: Option<ApplicationCrashRecorder>,
    /// Bounded application-originated calls whose opaque bytes are currently
    /// being decided by generation policy.
    desktop_service_requests: Vec<PendingDesktopServiceRequest>,
    desktop_service_limits: DesktopServiceLimits,
    /// One lazy helper with broker-owned process, control and executable custody.
    cooperation_host: Option<service_cooperation_host::CooperationHost>,
    transfer_mediations: transfer_mediation::TransferMediationRuntime,
    input_streams: BTreeMap<u64, service_input_stream::InputStream>,
    startup_service_calls: Vec<StartupServiceCall>,
    service_principal_relays: service_principals::ServicePrincipalRelays,
    thread_authorities: thread_authority::ThreadAuthorities,
    /// Monotonic request ID; 0 is never issued so a default value cannot match a live request.
    next_desktop_service_request: u64,
    service_sockets: ServiceSockets,
    /// The capture streams this session is composing frames for. A stream
    /// outlives the generation that asked for one, exactly as a launched
    /// application does: it is the broker that owns the renderer behind it.
    capture_streams: Vec<CaptureStream>,
    pending_capture_starts: BTreeMap<u64, PendingCaptureStart>,
    /// One-shot image encodes off the compositor thread, sharing the stream renderer budget; exact
    /// request/launch scope lets disconnect, exit, Lock, Stop, and VT loss revoke writes even after
    /// the FD leaves the loop.
    image_captures: BTreeMap<u64, ActiveImageCapture>,
    capture_encoder: CaptureEncoder,
    capture_completion_sender: channel::Sender<FinishedCapture>,
    /// Bounded registered processes doing generation-requested work without a
    /// window. Their lifecycle is broker-owned, while the operation and all
    /// of its validated arguments remain generation policy.
    background_jobs: Vec<BackgroundJob>,
    background_job_completion_sender: channel::Sender<FinishedBackgroundJob>,
    /// Declared clipboard conversions whose program is running right now, with
    /// the pastes waiting on each. Bounded by
    /// [`MAX_CLIPBOARD_CONVERSION_WORKERS`].
    clipboard_conversions: Vec<RunningClipboardConversion>,
    clipboard_conversion_sender: channel::Sender<FinishedClipboardConversion>,
    /// Per-app background-half history; entries appear on first start and persist for the session
    /// because the broker uses this history (not the process itself) to decide the next start.
    background_halves: BTreeMap<String, BackgroundHalfHistory>,
    capture_started_sender: channel::Sender<u64>,
    image_completion_sender: channel::Sender<FinishedImageCapture>,
    #[cfg(test)]
    application_runtime_root: PathBuf,
    session_filesystems: crate::session_filesystems::SessionFilesystems,
    /// What the Wayland listeners share for a full descriptor table.
    wayland_accepting: WaylandAccepting,
    /// Host descriptors used only by the sealed X server fixture.
    #[cfg(test)]
    machine_root: OwnedFd,
    #[cfg(test)]
    machine_x11_directory: Option<OwnedFd>,
    /// The adopted session namespace inherited by account helpers.
    broker_mount_namespace: OwnedFd,
    /// What names the next one. It only ever counts up, so a launch never
    /// inherits the directory — or the sockets — of one that came before it.
    next_application_runtime: u64,
    retired_application_directories: Vec<PathBuf>,
    application_host: ApplicationHost,
    application_registry: ApplicationRegistry,
    executable_leases: ExecutableLeasePool,
    pending_launch_registry_directories: Vec<(RegistrationToken, PathBuf)>,
    pending_launch_completions: Vec<RegistrationToken>,
    registry_image_lifecycle: RegistryImageLifecycle,
    /// Launches waiting for the person's answer about a link or protected
    /// place on the path they were opened on.
    open_path_link_questions: OpenPathLinkQuestions,
    #[cfg(test)]
    harness_open_path_places: Option<seeddesk_core::protected_places::ProtectedPlaces>,
    executable_snapshot_changed: bool,
    /// The catalog the generation is handed: its own, with the person's user
    /// application layer laid over it.
    repository_catalog: RepositoryCatalog,
    /// The catalog the active generation brought, an app preview's changes
    /// included, before the user application layer is laid over it. Every
    /// later change to either starts from this.
    generation_repository_catalog: RepositoryCatalog,
    user_applications: UserApplicationLayer,
    /// The watch on the person's list of asset repositories, and whether the
    /// layer still has to be laid again for a change to it.
    repository_listing: RepositoryListingState,
    /// Temporary repository previews hide only their expected persistent entries.
    repository_preview_suppression: BTreeMap<String, ExpectedUserApplication>,
    generation_catalog: GenerationCatalog,
    desktop_store: DesktopStore,
    display_trial: Option<hardware_outputs::DisplayTrial>,
    /// A kept display transaction whose write the loop is not waiting for.
    display_save: Option<hardware_outputs::DisplaySave>,
    /// Connected outputs whose scanout resources were deliberately released.
    /// They never participate in rendering, capture, input geometry or model
    /// output indexing until an explicit configuration enables them again.
    disabled_outputs: BTreeMap<String, DisabledOutput>,
    #[cfg(test)]
    refused_virtual_enables: BTreeSet<String>,
    next_display_trial: u64,
    active_generation: ActiveGenerationIdentity,
    active_bundled_replacement: Option<ActiveBundledApplicationReplacement>,
    active_generation_snapshot: Option<CandidateSnapshot>,
    generation_snapshot_sender: channel::Sender<GenerationSnapshotFinished>,
    application_registry_preparing: Option<PreparingApplicationRegistryChange>,
    /// A prepared application change waiting, on the loop, for the desktop
    /// generation to answer what it is still answering before it is handed
    /// the new catalog. See [`Runtime::desktop_ready_for_handover`].
    application_registry_prepared: Option<ApplicationRegistryPreparationFinished>,
    #[cfg(test)]
    application_registry_commit_held: bool,
    /// What the broker remembers between credential checks: the one that is
    /// running, and how long the next one has to wait.
    authentication: SessionAuthentication,
    power: PowerRuntime,
    /// How a clipboard read's own thread reports what the selection's owner
    /// wrote, and how the reads the broker answers without waiting for
    /// anybody reach the generation on a later turn of the loop.
    clipboard_read_sender: channel::Sender<FinishedClipboardRead>,
    reload_preparing: Option<PreparingGenerationReload>,
    reload_pending: Option<PendingGenerationReload>,
    #[cfg(test)]
    candidate_warmup_hold: Option<CandidateWarmupHold>,
    desktop_recovery: Option<PendingDesktopRecovery>,
    desktop_recovery_state: DesktopRecoveryState,
    /// The one trusted semantic-inventory request currently being answered
    /// through generation policy and opt-in application providers.
    pending_ui_inventory: Option<PendingControlledUiInventory>,
    next_ui_inventory_request: u64,
    running: Arc<AtomicBool>,
    logout_requested: bool,
    recovery_lock: Arc<AccountRecoveryLock>,
    render_submission: RenderSubmissionState,
    input_suspended: bool,
    /// Permanent seat loss: wait only for VT return or the bounded drain.
    seat_lost_at: Option<Instant>,
    /// Coalesced pointer-motion dirty flag (one round trip per completed page flip) so high-rate
    /// mice cannot saturate the loop and starve client frame callbacks; position is read at
    /// dispatch time for current coordinates.
    desktop_motion_owed: bool,
    input_consumption: InputConsumption,
    input_generation: crate::desktop_observation::ObservedInputGeneration,
    ready_sent: bool,
    desktop_restored: bool,
    started: Instant,
    /// When the interval the next frame report covers began. The clock tick
    /// that ends one interval starts the next from the same reading, so the
    /// reports tile the session without gaps or overlap.
    frame_sample: Instant,
    desktop_wake: Option<PendingDesktopWake>,
    /// Baseline for the next wake-up's elapsed time; spans the previous round trip so animation
    /// integrates at wall speed, and is cleared whenever a wake run ends so idle stretches are
    /// never billed.
    desktop_wake_clock: Option<Instant>,
    /// Everything waiting for the desktop generation, and the one request it
    /// is answering. See `generation/stream.rs`.
    desktop_work: DesktopWorkQueue,
    retained_desktop_intents: retained_intents::RetainedDesktopIntents,
    /// Set while the action a retained desktop intent redeemed is carried
    /// out: the person's input stands behind it.
    redeemed_desktop_intent: bool,
    run_id: String,
    /// The bounded worker recording this session's costs. Measurement itself
    /// is unconditional and global; process sampling and publication never
    /// run on the compositor loop.
    performance: performance::SnapshotWorker,
}

const APPLICATION_SESSION_CONTROL_SAFETY_SCAN: Duration = Duration::from_secs(1);

struct PendingGenerationReload {
    target: GenerationTarget,
    response: Option<ControlledReloadResponse>,
}

struct PreparingGenerationReload {
    id: Uuid,
    target: GenerationTarget,
    response: Option<ControlledReloadResponse>,
    snapshot: Option<Result<CandidateSnapshot>>,
    superseded: bool,
    /// The one bound the candidate's snapshot and its warm-up share, so the
    /// short commit that follows still fits a controlled request's window.
    deadline: OperationDeadline,
    warmup: CandidateWarmup,
}

/// The candidate generation started and handed its first restore off the
/// loop, while the standing generation keeps serving the session.
enum CandidateWarmup {
    NotStarted,
    Running,
    Finished(Result<Box<WarmedCandidate>>),
}

/// A candidate past its first restore: its live session services are
/// prepared, nothing of it is published, and the commit restores it once more
/// with the desktop as it stands then.
struct WarmedCandidate {
    snapshot: CandidateSnapshot,
    repository_catalog: RepositoryCatalog,
    worker: DesktopWorker,
}

/// A headless test's hand on the warm-up thread: it is told the started
/// candidate's process, and the first restore waits for its release.
#[cfg(test)]
struct CandidateWarmupHold {
    started: mpsc::SyncSender<libc::pid_t>,
    release: mpsc::Receiver<()>,
}

struct GenerationSnapshotFinished {
    id: Uuid,
    outcome: GenerationPreparation,
}

enum GenerationPreparation {
    Snapshot(Result<Box<CandidateSnapshot>>),
    Warmup(Result<Box<WarmedCandidate>>),
}

struct PreparingApplicationRegistryChange {
    id: Uuid,
    request: PendingApplicationRegistryChange,
    superseded: bool,
}

struct PendingControlledUiInventory {
    request: u64,
    sources_total: usize,
    sources_complete: bool,
    windows: Vec<(u64, String)>,
    response: mpsc::SyncSender<GenerationControlResponse>,
    /// Alive for exactly as long as the reader that asked for this collection
    /// is still waiting for it. Nothing else in the broker holds a strong
    /// reference, so a reader that is gone is a collection that is over.
    reader: Weak<()>,
    /// Timeout after which the broker stops waiting on the generation for this collection; because
    /// only one collection is answered at a time, an unbounded wait would reject every later read
    /// for the session.
    deadline: Instant,
    /// The worker process the collection was dispatched to. A worker replaced
    /// since, by the recovery a failed dispatch runs, was never asked, so the
    /// collection ends with the worker rather than waiting on its successor.
    worker: Option<u32>,
}

enum PendingApplicationRegistryChange {
    DirectPreview {
        preview_id: String,
        build_id: String,
        removed: BTreeSet<String>,
        expected_user_applications: BTreeMap<String, ExpectedUserApplication>,
        expected_active_generation: Option<ExpectedActiveGeneration>,
        response: Option<ControlledReloadResponse>,
    },
    ExecutableReplacement {
        request_id: String,
        build_id: String,
        response: Option<ControlledReloadResponse>,
    },
    UserApplications {
        /// The entries the change installs or replaces, which must be laid
        /// over the standing desktop for it to be accepted.
        installed: BTreeSet<String>,
        response: Option<ControlledReloadResponse>,
    },
}

/// The wake-up a generation asked for and has not been given yet: the timer
/// that marks it due, and the deadline that timer holds. Delivery waits for
/// queued physical input, so a release can cancel an overdue repeat.
struct PendingDesktopWake {
    /// The loop timer that marks it due, when the loop's timers measure
    /// behaviour time. Under the harness's mocked clock it has none: the
    /// wake-up is due once that clock reaches `deadline`.
    timer: Option<RegistrationToken>,
    deadline: Instant,
    due: Rc<Cell<bool>>,
}

impl PendingDesktopWake {
    fn register<Data: 'static>(
        handle: &LoopHandle<'static, Data>,
        deadline: Instant,
    ) -> Result<Self> {
        let due = Rc::new(Cell::new(false));
        if !crate::clock::behaviour_is_real() {
            return Ok(Self {
                timer: None,
                deadline,
                due,
            });
        }
        let fired = Rc::clone(&due);
        let timer = handle
            .insert_source(Timer::from_deadline(deadline), move |_, _, _| {
                fired.set(true);
                TimeoutAction::Drop
            })
            .map_err(|error| anyhow!("{error}"))?;
        Ok(Self {
            timer: Some(timer),
            deadline,
            due,
        })
    }

    fn cancel<Data>(self, handle: &LoopHandle<'_, Data>) {
        // A fired timer already removed its registration. Its token must not
        // reach remove after another source may have reused that slot.
        if let Some(timer) = self.timer.filter(|_| !self.due.get()) {
            handle.remove(timer);
        }
    }

    fn take_due(pending: &mut Option<Self>) -> Option<Self> {
        if pending.as_ref().is_some_and(|wake| {
            wake.due.get() || (wake.timer.is_none() && crate::clock::behaviour() >= wake.deadline)
        }) {
            pending.take()
        } else {
            None
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum WakeRearm {
    /// The pending wake-up already comes no later than the one asked for.
    Keep,
    Cancel,
    Arm(Instant),
}

/// Deadline only moves earlier because desktops repeat the same wake request on unrelated events,
/// which would starve animations if re-armed.
fn wake_rearm(pending: Option<Instant>, request: Option<u64>, now: Instant) -> WakeRearm {
    let Some(micros) = request else {
        return WakeRearm::Cancel;
    };
    let deadline = now + Duration::from_micros(micros);
    match pending {
        Some(pending) if pending <= deadline => WakeRearm::Keep,
        _ => WakeRearm::Arm(deadline),
    }
}

struct ControlledReloadResponse {
    sender: mpsc::SyncSender<GenerationControlResponse>,
    lifecycle: Arc<AtomicU8>,
}

struct ActiveGenerationIdentity {
    candidate_id: String,
    build_id: String,
    activation_token: String,
    renderer_executable: PathBuf,
}

/// Identity of the last committed bundled-app replacement; kept separate from
/// ActiveGenerationIdentity because replacing app bytes activates no desktop generation, and
/// dropped by every commit path so stale replacements cannot validate.
struct ActiveBundledApplicationReplacement {
    request_id: String,
    build_id: String,
    /// Exactly the application IDs the committed replacement named: the same
    /// sorted, unique list its answer carried.
    applications: Vec<String>,
    activation_token: String,
}

/// Enforces one canonical wire form (strictly sorted, unique IDs) because the ID set is part of the
/// confirmed identity; reordered or duplicate lists are a different request.
fn sorted_unique_application_ids(applications: &[String]) -> bool {
    applications.windows(2).all(|pair| pair[0] < pair[1])
}

fn confirm_bundled_replacement_identity(
    active: Option<&ActiveBundledApplicationReplacement>,
    request_id: &str,
    build_id: &str,
    applications: &[String],
    activation_token: &str,
    replacement_pending: bool,
) -> GenerationControlResponse {
    if replacement_pending {
        return GenerationControlResponse::Rejected {
            version: GENERATION_CONTROL_VERSION,
            reason: "a generation reload is armed; a bundled application replacement cannot be confirmed until it finishes"
                .to_owned(),
        };
    }
    match active {
        Some(active)
            if active.request_id == request_id
                && active.build_id == build_id
                && active.applications.as_slice() == applications
                && active.activation_token == activation_token =>
        {
            GenerationControlResponse::BundledApplicationsConfirmed {
                version: GENERATION_CONTROL_VERSION,
                request_id: active.request_id.clone(),
                build_id: active.build_id.clone(),
                applications: active.applications.clone(),
                activation_token: active.activation_token.clone(),
            }
        }
        _ => GenerationControlResponse::Rejected {
            version: GENERATION_CONTROL_VERSION,
            reason:
                "no bundled application replacement of that request, build, application set, and token is behind the active registry"
                    .to_owned(),
        },
    }
}

fn confirm_active_identity(
    active: &ActiveGenerationIdentity,
    candidate_id: &str,
    activation_token: &str,
    replacement_pending: bool,
) -> GenerationControlResponse {
    if replacement_pending {
        GenerationControlResponse::Rejected {
            version: GENERATION_CONTROL_VERSION,
            reason: "a generation reload is armed; active identity cannot be confirmed until it finishes"
                .to_owned(),
        }
    } else if active.candidate_id == candidate_id && active.activation_token == activation_token {
        GenerationControlResponse::Confirmed {
            version: GENERATION_CONTROL_VERSION,
            candidate_id: candidate_id.to_owned(),
            build_id: active.build_id.clone(),
            activation_token: activation_token.to_owned(),
        }
    } else {
        GenerationControlResponse::Rejected {
            version: GENERATION_CONTROL_VERSION,
            reason: "candidate ID or activation token is no longer active".to_owned(),
        }
    }
}

/// A broker start that found no room on the disk for its program copies.
/// `run` ends with it, and the broker then exits with
/// [`crate::BROKER_EXIT_NO_ROOM`] so its supervisor can say so plainly.
#[derive(Debug)]
pub struct NoRoomToStart {
    pub needed_mib: u64,
}

impl std::fmt::Display for NoRoomToStart {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            formatter,
            "The disk that holds your home folder is full: SeedDesk needs about {} MiB free to start. Free some room, then log in again.",
            self.needed_mib
        )
    }
}

impl std::error::Error for NoRoomToStart {}

pub fn start_failed_for_room(error: &anyhow::Error) -> bool {
    error.downcast_ref::<NoRoomToStart>().is_some()
}

fn copy_failed_for_room(error: &anyhow::Error) -> bool {
    error.downcast_ref::<NoRoomForActiveCopy>().is_some()
        || error.chain().any(|cause| {
            cause
                .downcast_ref::<io::Error>()
                .and_then(io::Error::raw_os_error)
                .is_some_and(|code| code == libc::ENOSPC || code == libc::EDQUOT)
        })
}

fn start_room_needed_mib(initial_directory: &Path) -> u64 {
    fs::read_dir(initial_directory)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|entry| entry.metadata().ok())
        .filter(fs::Metadata::is_file)
        .map(|metadata| metadata.len())
        .sum::<u64>()
        .div_ceil(1024 * 1024)
}

fn start_error_for_room(error: anyhow::Error, initial_directory: &Path) -> anyhow::Error {
    if copy_failed_for_room(&error) {
        let needed_mib = start_room_needed_mib(initial_directory);
        error.context(NoRoomToStart { needed_mib })
    } else {
        error
    }
}

pub fn run() -> Result<()> {
    // First, so that everything below can count on it, and everything started
    // from here on goes through the spawn paths that hand children the login's
    // limit back. A refusal leaves the login's limit, which works until it fills.
    let descriptor_limit = seeddesk_core::descriptor_limit::raise_for_broker();
    let credentials = crate::broker_credentials::BrokerCredentials::current();
    credentials.validate_session(unsafe { libc::geteuid() })?;
    ensure!(crate::spawner::installed(), "Root work is due: SeedDesk's installed host spawner is missing; run sudo make run-fast from your terminal to install it");
    let startup_started = crate::clock::measurement();
    let identity = RunIdentity::from_environment();
    // Before anything is written or started: the generation and every
    // program inherit these streams, and a login holder older than its own
    // journal stream outlives every restart that replaces this broker.
    let filed = diagnostics::file_output_in_journal();
    diagnostics::initialize(&identity);
    if let Err(error) = filed {
        warn!(event = "journal_output_unavailable", %error);
    }
    let descriptor_table = descriptor_limit.as_ref().map_or_else(
        |_| seeddesk_core::descriptor_limit::usage().0,
        |limit| Some(limit.soft),
    );
    match descriptor_limit {
        Ok(limit) => info!(
            event = "broker_descriptor_limit",
            login_soft = limit.ordinary,
            soft = limit.soft,
            hard = limit.hard
        ),
        Err(error) => warn!(event = "broker_descriptor_limit_unchanged", %error),
    }
    let _layout = crate::locations::RuntimeLocations::from_session()
        .context("verify the broker's session runtime layout")?;
    crate::session_provenance::start();
    // The login this desktop was started into decides the one virtual terminal
    // it drives, so that is fixed before anything asks which one it is.
    let login = crate::login_session::LoginSession::from_process_environment()
        .context("read the login this desktop was started into")?;
    adopt_session_vt(login.vt)?;
    let root_span = info_span!(
        "seeddesk_run",
        run_id = %identity.run_id,
        build_id = %identity.build_id,
        pid = identity.pid,
        vt = login.vt
    );
    let _guard = root_span.enter();
    info!(
        event = "startup",
        stage = "begin",
        lock_id = LOCK_ID,
        kernel_release = %fs::read_to_string("/proc/sys/kernel/osrelease").unwrap_or_else(|_| "unavailable".to_owned()).trim(),
        "starting SeedDesk"
    );
    login.check_seat_environment(|name| std::env::var(name).ok())?;
    inject_startup_fault()?;
    runtime_host_limits::inspect_host_limits();

    // Before any native child or service worker can start: generations and
    // broker helpers inherit the desktop group, while application launches
    // retain explicit destinations below the login scope.
    let application_session = ApplicationSession::from_environment(&identity.run_id)?;
    let login_session = Some(
        LoginSession::adopt(&application_session, login)
            .context("take up the login this desktop was started into")?,
    );
    if let Some(login) = &login_session {
        crate::session_provenance::observe_login(application_session.uid, login.cgroup_procs());
    }

    let mut event_loop: EventLoop<'static, Runtime> =
        EventLoop::try_new().context("create Smithay event loop")?;
    let display: Display<WaylandState> = Display::new().context("create Wayland display")?;
    let display_handle = display.handle();
    // Keep this guard in `run`, declared after the event loop: it is dropped
    // before the loop gives up the display it observes.
    let wayland_display_observer = WaylandDisplayObserver::install(&display_handle)?;
    let wayland_clients = wayland_display_observer.clients();
    let desktop_path = PathBuf::from(
        std::env::var_os("SEEDDESK_DESKTOP_WORKER")
            .context("SEEDDESK_DESKTOP_WORKER is missing from the managed service")?,
    );
    let performance =
        performance::SnapshotWorker::create(&required_absolute_path("SEEDDESK_PERFORMANCE")?)
            .context("prepare the performance snapshot directory")?;
    info!(
        event = "performance_recording_started",
        directory = %performance.directory().display(),
        interval_seconds = performance::snapshot_interval().as_secs()
    );
    let background_work_state = insert_background_work_source(application_session.uid)
        .context("verify session authority for background resource control")?;
    let (_priority_socket, process_priority) =
        insert_process_priority_source(application_session.uid, background_work_state.cpus())
            .context("start process priority control")?;
    let (background_work_retry_sender, background_work_retry_source) =
        channel::channel::<crate::resource_control::BackgroundWorkState>();
    let background_work = BackgroundWorkController::new(
        background_work_state,
        service_runtime_directory()?,
        background_work_retry_sender,
    );
    let application_crash_recorder = match ApplicationCrashRecorder::start(application_session.gid)
    {
        Ok(recorder) => Some(recorder),
        Err(error) => {
            error!(
                event = "application_crash_recorder_unavailable",
                error = %format_args!("{error:#}"),
                "application failures remain isolated but cannot prepare frozen evidence"
            );
            None
        }
    };
    // The fixed session recipe also prepares the shared launch storage before
    // any application or helper can request its own workspace.
    let (session_temp_directory, _session_temp_handle) = crate::spawner::prepare_session()
        .context("hold the installed session temporary directory")?;
    let application_host = ApplicationHost::from_environment()?;
    // Before any application can ask for an X display, so the launcher every
    // X server is started through is in place, or the refusal is known.
    let xwayland_refusal = install_xwayland_launcher(&application_session, &application_host);
    #[cfg(test)]
    let application_runtime_root = PathBuf::from(crate::locations::SPAWNER_LAUNCH_DIRECTORY);
    let session_filesystems = crate::session_filesystems::SessionFilesystems::start(
        application_session.uid,
        application_session.gid,
    )?;
    let mut application_network = ApplicationNetworkAccounting::new(&service_runtime_directory()?)?;
    application_network.attach(event_loop.handle());
    let process_io =
        ProcessIoAccounting::new(&service_runtime_directory()?, application_session.uid);
    #[cfg(test)]
    let machine_x11_directory = ensure_x11_socket_directory(&application_session)
        .and_then(|()| {
            OpenOptions::new()
                .read(true)
                .open(X11_SOCKET_DIRECTORY)
                .with_context(|| format!("hold {X11_SOCKET_DIRECTORY} open"))
        })
        .map(OwnedFd::from);
    #[cfg(test)]
    let machine_x11_directory = match machine_x11_directory {
        Ok(directory) => Some(directory),
        Err(error) => {
            error!(
                event = "x11_socket_directory_unavailable",
                error = %format_args!("{error:#}"),
                "no application of this session can be offered an X display; the session is otherwise unaffected"
            );
            None
        }
    };
    #[cfg(test)]
    let machine_root = OwnedFd::from(
        OpenOptions::new()
            .read(true)
            .open("/")
            .context("hold the machine's filesystem root open")?,
    );
    let broker_mount_namespace = OwnedFd::from(
        OpenOptions::new()
            .read(true)
            .open("/proc/thread-self/ns/mnt")
            .context("retain the mount namespace this broker stands in")?,
    );
    info!(
        event = "session_temp_directory_ready",
        path = %session_temp_directory.display()
    );
    let generation_catalog = GenerationCatalog::from_environment()?;
    let desktop_store = DesktopStore::from_environment()?;
    let initial_candidate_id = generation_catalog.candidate_id(&GenerationTarget::Canonical)?;
    let repository_catalog = read_repository_catalog(
        &application_host.initial_directory,
        BundledApplicationOrigin::IndependentSource,
        &application_host.active_directory,
        &application_session,
        None,
    )
    .context("read initial repository app catalog")
    .map_err(|error| start_error_for_room(error, &application_host.initial_directory))?;
    let desktop = DesktopWorker::start(
        &desktop_path,
        &application_session,
        broker_mount_namespace.as_raw_fd(),
        login_session
            .as_ref()
            .map(LoginSession::generation_cgroup_procs),
    )
    .context("start initial desktop generation")?;
    let initial_build_id = repository_catalog.build_id.clone();
    info!(
        event = "desktop_generation_started",
        initial = true,
        pid = desktop.pid(),
        build_id = %desktop.manifest.build_id,
        path = %desktop.path.display()
    );
    let mut application_registry = prepare_application_registry(
        &desktop.manifest,
        &repository_catalog,
        &application_host.initial_directory,
        BundledApplicationOrigin::IndependentSource,
        &application_host.active_directory,
        &application_session,
        None,
    )
    .context("activate initial generation application registry")
    .map_err(|error| start_error_for_room(error, &application_host.initial_directory))?;
    // What the person installed beside the generation's own applications,
    // laid over them before the generation is first handed a catalog.
    let generation_repository_catalog = repository_catalog;
    let mut user_applications =
        UserApplicationLayer::open(user_application_store_beside(&desktop_store.path));
    // Watch before reading so concurrent repository removals are not missed.
    let repository_listing = RepositoryListingState::watching(&application_session.home);
    user_applications.listing = RepositoryListing::read(&application_session.home);
    let repository_catalog = lay_kept_user_applications(
        &mut application_registry,
        &mut user_applications,
        &generation_repository_catalog,
        &desktop.manifest,
        &application_session,
    );
    let executable_leases = ExecutableLeasePool::new(&application_host.active_directory)?;
    let (clipboard_capture_sender, clipboard_capture_source) =
        channel::channel::<FinishedClipboardCapture>();
    let mut wayland = WaylandState::new(
        display_handle.clone(),
        Arc::clone(&wayland_clients),
        event_loop.handle(),
        desktop,
        clipboard_capture_sender,
    )?;
    if let Some(table) = descriptor_table {
        wayland
            .descriptor_accounts
            .set_limits(DescriptorLimits::for_table(table));
    }
    wayland.clipboard_spool_directory = desktop_store
        .path
        .parent()
        .expect("settings directory")
        .join("clipboard-spool");
    let (clipboard_history_sender, clipboard_history_source) =
        channel::channel::<ClipboardHistoryOutcome>();
    wayland.clipboard_history = ClipboardHistory::open(
        desktop_store
            .path
            .parent()
            .expect("settings directory")
            .join("clipboard-history"),
        clipboard_history_sender,
    );
    wayland.desktop_repository_catalog_id = repository_catalog_identity(&repository_catalog);
    wayland.desktop_background_work_unavailable = background_work.unavailable();
    // The first state the generation ever sees already carries what the last
    // session left it, so nothing has to be applied a second time later.
    wayland
        .desktop_persistent_state
        .clone_from(&desktop_store.contents.generation);
    if std::env::var("SEEDDESK_RECOVERY_LOCKED").as_deref() == Ok("1") {
        wayland.desktop_power.lock_required = true;
        performance::recorder().set_private_input(true);
    }
    info!(
        event = "startup_stage",
        stage = "wayland_initialized",
        elapsed_ms = crate::clock::measured_since(startup_started).as_millis()
    );

    // libseat reads once, as it opens the seat, whether the login is active,
    // and misses an activation that completes while it takes its devices.
    if let Some(login) = &login_session {
        login.settle_activation(application_session.uid);
    }
    let (mut session, notifier) = LibSeatSession::new()
        .context("take control of the adopted login through libseat logind")?;
    let seat_name = session.seat();
    ensure!(
        seat_name == crate::SEAT_NAME,
        "libseat selected a different seat than the adopted login"
    );
    info!(
        event = "startup_stage",
        stage = "session_initialized",
        seat = %seat_name,
        elapsed_ms = crate::clock::measured_since(startup_started).as_millis()
    );
    let udev_backend = UdevBackend::new(&seat_name).context("initialize udev DRM monitor")?;
    let device_paths = udev_backend
        .device_list()
        .map(|(device_id, path)| (device_id, path.to_path_buf()))
        .collect::<HashMap<_, _>>();
    let connected_paths = connected_device_paths(&udev_backend);
    if connected_paths.is_empty() {
        bail!("no DRM card has a connected output; connect a monitor and verify /sys/class/drm/card*-*/status");
    }
    let loop_handle = event_loop.handle();
    let devices = HashMap::new();
    // The pointer the mouse thread writes and every frame draws from. It was
    // made with the Wayland state, which is the third holder: a client granted
    // the pointer is held to its region by this same value.
    let pointer = Arc::clone(&wayland.physical_pointer);
    let (wake_loop, input_ready) =
        make_ping().context("create the pointer input thread's wakeup")?;
    let input = InputThread::start(
        &mut session,
        seat_name.clone(),
        Arc::clone(&pointer),
        Arc::clone(&wayland.physical_activity),
        wayland.keyboard.led_state(),
        wayland.desktop.manifest.policy.pointer,
        wake_loop,
    )
    .context("start the pointer input thread")?;
    wayland.keyboard_led_sender = Some(input.keyboard_led_sender());
    info!(
        event = "startup_stage",
        stage = "input_initialized",
        elapsed_ms = crate::clock::measured_since(startup_started).as_millis()
    );
    let running = Arc::new(AtomicBool::new(true));
    let stop_requested = Arc::new(AtomicBool::new(false));
    let recovery_lock = Arc::new(AccountRecoveryLock::new());
    for signal in [signal_hook::consts::SIGTERM, signal_hook::consts::SIGINT] {
        let snapshot = Arc::clone(&recovery_lock);
        let stop = Arc::clone(&stop_requested);
        // The handler records the recovery lock before publishing the stop.
        unsafe {
            signal_hook::low_level::register(signal, move || {
                snapshot.request_stop();
                stop.store(true, Ordering::SeqCst);
            })
        }?;
    }

    let initially_active = session.is_active();
    let (generation_snapshot_sender, generation_snapshot_source) =
        channel::channel::<GenerationSnapshotFinished>();
    let (authentication_sender, authentication_source) =
        channel::channel::<FinishedAuthentication>();
    let (capture_completion_sender, capture_completion_source) =
        channel::channel::<FinishedCapture>();
    let (background_job_completion_sender, background_job_completion_source) =
        channel::channel::<FinishedBackgroundJob>();
    let (clipboard_conversion_sender, clipboard_conversion_source) =
        channel::channel::<FinishedClipboardConversion>();
    let (capture_encode_sender, capture_encode_source) = channel::channel();
    let (capture_started_sender, capture_started_source) = channel::channel::<u64>();
    let (image_completion_sender, image_completion_source) =
        channel::channel::<FinishedImageCapture>();
    let (clipboard_read_sender, clipboard_read_source) =
        channel::channel::<FinishedClipboardRead>();
    let desktop_service_source = start_desktop_service_relay(
        &desktop_service::socket_path(application_session.uid),
        application_session.uid,
    )?;
    let mut gpu_policy = hardware_gpu::GpuPolicy::default();
    gpu_policy.refresh();
    let desktop_service_limits = DesktopServiceLimits::load(&application_session.home)?;
    let mut runtime = Runtime {
        gpu_policy,
        render_mode: hardware_render_mode::RenderModeState::of_session(),
        loop_handle,
        wayland,
        session: SeatSession::LibSeat(session),
        input,
        device_paths,
        devices,
        effects_disabled: false,
        #[cfg(test)]
        virtual_world: None,
        background_steps_armed: false,
        cursor_sleep_armed: false,
        cursor_companion_steps_armed: false,
        #[cfg(test)]
        virtual_outputs: BTreeMap::new(),
        #[cfg(test)]
        software_rendering: None,
        #[cfg(test)]
        launch_stub: None,
        held_desktop: None,
        retired_held_desktop: None,
        next_held_desktop_revision: 1,
        realtime_rest: Default::default(),
        hid_access: HidDeviceAccess::default(),
        model: CompositorModel::sharing(pointer),
        pressed_keys: HashMap::new(),
        input_routing: InputRouting::default(),
        #[cfg(test)]
        headless_input_events: None,
        tablets: wayland_tablet::Tablets::default(),
        synthetic_input: VecDeque::new(),
        keypad_press_sequence: u64::MAX,
        keypad_buttons: Vec::new(),
        xwayland_refusal,
        x_server_waits: None,
        x_acceleration_notice_given: false,
        application_session,
        login_session,
        application_session_control_notify: PathBuf::new(),
        last_application_session_control_scan: crate::clock::behaviour(),
        application_idle_inhibitor_socket: service_runtime_directory()?.join("idle-inhibit"),
        application_idle_inhibitor_connections: BTreeMap::new(),
        application_children: Vec::new(),
        application_network,
        process_io,
        background_work,
        process_priority: Some(process_priority),
        application_crash_recorder,
        desktop_service_requests: Vec::new(),
        desktop_service_limits,
        transfer_mediations: transfer_mediation::TransferMediationRuntime::default(),
        input_streams: BTreeMap::new(),
        startup_service_calls: Vec::new(),
        service_principal_relays: service_principals::ServicePrincipalRelays::default(),
        thread_authorities: thread_authority::ThreadAuthorities::default(),
        next_desktop_service_request: 1,
        service_sockets: ServiceSockets::new(),
        capture_streams: Vec::new(),
        pending_capture_starts: BTreeMap::new(),
        image_captures: BTreeMap::new(),
        capture_encoder: CaptureEncoder::new(capture_encode_sender),
        capture_completion_sender,
        cooperation_host: None,
        background_jobs: Vec::new(),
        background_job_completion_sender,
        clipboard_conversions: Vec::new(),
        clipboard_conversion_sender,
        background_halves: BTreeMap::new(),
        capture_started_sender,
        image_completion_sender,
        #[cfg(test)]
        application_runtime_root,
        session_filesystems,
        wayland_accepting: WaylandAccepting::new(),
        #[cfg(test)]
        machine_root,
        #[cfg(test)]
        machine_x11_directory,
        broker_mount_namespace,
        next_application_runtime: 1,
        retired_application_directories: Vec::new(),
        application_host,
        application_registry,
        executable_leases,
        pending_launch_registry_directories: Vec::new(),
        pending_launch_completions: Vec::new(),
        registry_image_lifecycle: RegistryImageLifecycle::default(),
        open_path_link_questions: OpenPathLinkQuestions::default(),
        #[cfg(test)]
        harness_open_path_places: None,
        executable_snapshot_changed: false,
        repository_catalog,
        generation_repository_catalog,
        user_applications,
        repository_listing,
        repository_preview_suppression: BTreeMap::new(),
        generation_catalog,
        desktop_store,
        display_trial: None,
        display_save: None,
        disabled_outputs: BTreeMap::new(),
        #[cfg(test)]
        refused_virtual_enables: BTreeSet::new(),
        next_display_trial: 1,
        active_generation: ActiveGenerationIdentity {
            candidate_id: initial_candidate_id,
            build_id: initial_build_id,
            activation_token: Uuid::new_v4().to_string(),
            renderer_executable: desktop_path.with_file_name(RENDERER_BUNDLE_ENTRY),
        },
        active_bundled_replacement: None,
        active_generation_snapshot: None,
        generation_snapshot_sender,
        application_registry_preparing: None,
        application_registry_prepared: None,
        #[cfg(test)]
        application_registry_commit_held: false,
        power: PowerRuntime::new(),
        authentication: SessionAuthentication::new(authentication_sender, CredentialCheck::Pam),
        clipboard_read_sender,
        reload_preparing: None,
        #[cfg(test)]
        candidate_warmup_hold: None,
        reload_pending: None,
        desktop_recovery: None,
        desktop_recovery_state: DesktopRecoveryState::default(),
        pending_ui_inventory: None,
        next_ui_inventory_request: 1,
        running,
        logout_requested: false,
        recovery_lock,
        render_submission: RenderSubmissionState::new(initially_active),
        // libinput must be resumed on the first libseat activation too when the
        // process was constructed while VT9 was inactive.
        input_suspended: !initially_active,
        seat_lost_at: None,
        desktop_motion_owed: false,
        input_consumption: InputConsumption::default(),
        input_generation: crate::desktop_observation::ObservedInputGeneration::NotRequired,
        ready_sent: false,
        desktop_restored: false,
        started: startup_started,
        frame_sample: crate::clock::measurement(),
        desktop_wake: None,
        desktop_wake_clock: None,
        desktop_work: DesktopWorkQueue::default(),
        retained_desktop_intents: retained_intents::RetainedDesktopIntents::default(),
        redeemed_desktop_intent: false,
        run_id: identity.run_id.clone(),
        performance,
    };
    if let Some(login) = runtime.login_session.as_ref() {
        runtime.power.follow_login(&login.id, login.greeter_seat());
    }
    runtime.register_power_publications()?;
    runtime.watch_render_mode();

    // Before the socket exists, so the first client to connect already sees the
    // device it should be rendering on rather than binding without one.
    for path in connected_paths {
        runtime.ensure_graphics_device(&path)?;
    }
    runtime.reconcile_dmabuf_global();
    runtime.enable_source_color_management();
    info!(
        event = "startup_stage",
        stage = "graphics_initialized",
        devices = runtime.devices.len(),
        elapsed_ms = crate::clock::measured_since(startup_started).as_millis()
    );
    let socket_name = insert_wayland_sources(&mut event_loop, display)?;
    // Exposed for anything that reaches this session from outside a launch —
    // the acceptance harness's own probes do — while every launch is given a
    // socket bound by the fixed spawner inside its own launch namespace.
    expose_wayland_socket(&socket_name, runtime.application_session.uid)?;
    insert_repository_listing_source(&event_loop.handle(), &mut runtime.repository_listing);
    runtime.application_session_control_notify = insert_application_session_control_source(
        &mut event_loop,
        runtime.application_session.uid,
    )?;
    event_loop
        .handle()
        .insert_source(
            generation_snapshot_source,
            |event, _, runtime| match event {
                ChannelEvent::Msg(finished) => runtime.finish_generation_snapshot(finished),
                ChannelEvent::Closed => error!(
                    event = "generation_snapshot_channel_closed",
                    "generation snapshot preparation is no longer available"
                ),
            },
        )
        .map_err(|error| anyhow!("insert generation snapshot channel: {error}"))?;
    event_loop
        .handle()
        .insert_source(authentication_source, |event, _, runtime| match event {
            ChannelEvent::Msg(finished) => runtime.finish_session_authentication(finished),
            ChannelEvent::Closed => error!(
                event = "session_authentication_channel_closed",
                "credential checks can no longer be answered"
            ),
        })
        .map_err(|error| anyhow!("insert session authentication channel: {error}"))?;
    event_loop
        .handle()
        .insert_source(
            background_work_retry_source,
            |event, _, runtime| match event {
                ChannelEvent::Msg(state) => runtime.finish_background_work_retry(state),
                ChannelEvent::Closed => error!(
                    event = "background_work_retry_channel_closed",
                    "background-work recovery retries can no longer be answered"
                ),
            },
        )
        .map_err(|error| anyhow!("insert background-work retry channel: {error}"))?;
    event_loop
        .handle()
        .insert_source(clipboard_read_source, |event, _, runtime| match event {
            ChannelEvent::Msg(finished) => runtime.finish_clipboard_read(finished),
            ChannelEvent::Closed => error!(
                event = "clipboard_read_channel_closed",
                "clipboard reads can no longer be answered"
            ),
        })
        .map_err(|error| anyhow!("insert clipboard read channel: {error}"))?;
    event_loop
        .handle()
        .insert_source(clipboard_capture_source, |event, _, runtime| match event {
            ChannelEvent::Msg(finished) => runtime.finish_clipboard_capture(finished),
            ChannelEvent::Closed => error!(
                event = "clipboard_preservation_channel_closed",
                "client clipboards can no longer be preserved after their application closes"
            ),
        })
        .map_err(|error| anyhow!("insert clipboard preservation channel: {error}"))?;
    event_loop
        .handle()
        .insert_source(clipboard_history_source, |event, _, runtime| match event {
            ChannelEvent::Msg(outcome) => runtime.finish_clipboard_history_work(outcome),
            ChannelEvent::Closed => error!(
                event = "clipboard_history_channel_closed",
                "copies can no longer be kept in the clipboard history"
            ),
        })
        .map_err(|error| anyhow!("insert clipboard history channel: {error}"))?;
    event_loop
        .handle()
        .insert_source(capture_completion_source, |event, _, runtime| match event {
            ChannelEvent::Msg(finished) => runtime.finish_desktop_capture(finished),
            ChannelEvent::Closed => error!(
                event = "capture_completion_channel_closed",
                "capture streams can no longer report how they ended"
            ),
        })
        .map_err(|error| anyhow!("insert capture stream completion channel: {error}"))?;
    event_loop
        .handle()
        .insert_source(
            background_job_completion_source,
            |event, _, runtime| match event {
                ChannelEvent::Msg(finished) => runtime.finish_background_job(finished),
                ChannelEvent::Closed => error!(
                    event = "background_job_completion_channel_closed",
                    "background jobs can no longer report how they ended"
                ),
            },
        )
        .map_err(|error| anyhow!("insert background job completion channel: {error}"))?;
    event_loop
        .handle()
        .insert_source(
            clipboard_conversion_source,
            |event, _, runtime| match event {
                ChannelEvent::Msg(finished) => runtime.finish_clipboard_conversion(finished),
                ChannelEvent::Closed => error!(
                    event = "clipboard_conversion_channel_closed",
                    "derived clipboard representations can no longer report themselves"
                ),
            },
        )
        .map_err(|error| anyhow!("insert clipboard conversion channel: {error}"))?;
    event_loop
        .handle()
        .insert_source(capture_started_source, |event, _, runtime| match event {
            ChannelEvent::Msg(capture) => {
                runtime.dispatch_desktop_event(DesktopEvent::DesktopCaptureStarted { capture });
            }
            ChannelEvent::Closed => error!(
                event = "capture_started_channel_closed",
                "generic captures can no longer report that they began"
            ),
        })
        .map_err(|error| anyhow!("insert capture-start channel: {error}"))?;
    event_loop
        .handle()
        .insert_source(image_completion_source, |event, _, runtime| match event {
            ChannelEvent::Msg(finished) => runtime.finish_image_capture(finished),
            ChannelEvent::Closed => error!(
                event = "image_capture_channel_closed",
                "one-shot captures can no longer report completion"
            ),
        })
        .map_err(|error| anyhow!("insert image-capture completion channel: {error}"))?;
    event_loop
        .handle()
        .insert_source(capture_encode_source, |event, _, runtime| {
            if let ChannelEvent::Msg(finished) = event {
                runtime.finish_capture_encoding(finished);
            }
        })
        .map_err(|error| anyhow!("insert capture encoding completion: {error}"))?;
    insert_desktop_service_source(&event_loop, desktop_service_source)?;
    insert_generation_control_source(
        &mut event_loop,
        &runtime.generation_catalog.control_socket,
        runtime.application_session.uid,
        &runtime.generation_catalog.directory,
    )?;
    insert_application_idle_inhibitor_source(
        &mut event_loop,
        &runtime.application_idle_inhibitor_socket,
        runtime.application_session.uid,
    )?;
    // Intentional no-op wakeup callback: pointer-thread updates are applied in one post-dispatch
    // batch so a mouse reporting faster than display refresh costs one loop turn instead of one per
    // report.
    event_loop
        .handle()
        .insert_source(input_ready, |_, _, _runtime| {})
        .map_err(|error| anyhow!("insert pointer input wakeup: {error}"))?;

    event_loop
        .handle()
        .insert_source(notifier, |event, _, runtime| {
            runtime.handle_session_event(event)
        })
        .map_err(|error| anyhow!("insert libseat notifier: {error}"))?;

    event_loop
        .handle()
        .insert_source(udev_backend, move |event, _, runtime| {
            runtime.process_udev(event)
        })
        .map_err(|error| anyhow!("insert udev monitor: {error}"))?;

    if let Some(interval) = diagnostics::watchdog_interval() {
        event_loop
            .handle()
            .insert_source(Timer::from_duration(interval), move |_, _, _runtime| {
                if let Err(error) = diagnostics::notify_systemd("WATCHDOG=1") {
                    error!(event = "watchdog_notify_failed", %error);
                }
                TimeoutAction::ToDuration(interval)
            })
            .map_err(|error| anyhow!("insert event-loop watchdog: {error}"))?;
    } else {
        bail!("WATCHDOG_USEC is missing; run SeedDesk through its managed service");
    }

    let (saved, receipts) = make_ping().context("create the desktop store's wakeup")?;
    event_loop
        .handle()
        .insert_source(receipts, |(), (), _| {})
        .map_err(|error| anyhow!("insert the desktop store's wakeup: {error}"))?;
    wake_loop_when_saved(saved);

    // The tick is a real loop timer: the headless session never reaches
    // it and dispatches the tick itself.
    event_loop
        .handle()
        .insert_source(
            Timer::from_deadline(next_wall_second_deadline(crate::clock::wall())),
            move |_, _, runtime| {
                // Compute the next deadline before dispatching so slow tick work does not skip a
                // wall-clock second.
                let now = crate::clock::wall();
                let deadline = next_wall_second_deadline(now);
                runtime.dispatch_wall_clock_tick(now);
                // After the clock, so the frame the new reading composes is
                // counted where it happens: in the interval now beginning.
                runtime.dispatch_frame_statistics_tick();
                // Polled on the 1s timer because nothing else in the loop detects HID hotplug; kept
                // outside the clock phase as unrelated work, and a no-op when no HID devices are
                // declared.
                runtime.refresh_session_hid_access();
                // An already-passed deadline fires at once, so a tick the work
                // delayed past a crossing still shows every second in turn.
                TimeoutAction::ToInstant(deadline)
            },
        )
        .map_err(|error| anyhow!("insert wall-clock tick source: {error}"))?;

    // Every application is told `:0`, and that has to reach its own launch's
    // X server. Without it a program that insists on `:0` finds no display;
    // the session and every other program are unaffected.
    if crate::spawner::installed() {
        match application_x_dispatch::bind_dispatcher(Path::new(
            seeddesk_core::launches::X11_DIRECTORY,
        )) {
            Ok(listener) => {
                // Populated right after insertion before dispatch; must stay level-triggered like
                // every loop listener so connections left past the turn's bound keep the socket
                // readable.
                let own = Rc::new(Cell::new(None));
                let inserted = Rc::clone(&own);
                let token = event_loop
                    .handle()
                    .insert_source(
                        Generic::new(listener, Interest::READ, Mode::Level),
                        move |_, listener, runtime| {
                            Ok(runtime.dispatch_x_clients(listener.as_ref(), own.get()))
                        },
                    )
                    .map_err(|error| anyhow!("insert the :0 dispatcher: {error}"))?;
                inserted.set(Some(token));
            }
            Err(error) => error!(
                event = "x_dispatch_unavailable",
                %error,
                "X11 programs reach their displays only by the number they were given"
            ),
        }
    }

    if initially_active {
        runtime.start_initial_session()?;
        runtime.synchronize_active_desktop()?;
    } else {
        info!(
            event = "waiting_for_session_activation",
            "VT9 is not active yet"
        );
    }
    info!(
        event = "startup_stage",
        stage = "event_sources_ready",
        elapsed_ms = crate::clock::measured_since(startup_started).as_millis()
    );
    // Request the initial snapshot without waiting for its process baseline
    // or storage. Its first process reading establishes the baseline rather
    // than charging the first full interval for the process's whole lifetime.
    runtime.request_performance_snapshot();

    // Promote only the broker's main KMS/vblank loop thread after startup
    // workers and EGL/shader threads have spawned under SCHED_OTHER so none of
    // those background threads inherit SCHED_RR.
    let turn_watch =
        performance::stall_watch::Watch::start(performance::stall_watch::Site::BrokerLoop)
            .map(Rc::new);
    if let Some(watch) = &turn_watch {
        event_loop
            .handle()
            .insert_source(LoopWake(Rc::clone(watch)), |(), (), _| {})
            .map_err(|error| anyhow!("insert the loop's stall watch: {error}"))?;
    }
    promote_broker_kms_loop_thread();
    let mut realtime_restorer = RealtimeRestorer::new(event_loop.get_signal());

    while runtime.running.load(Ordering::SeqCst) && !stop_requested.load(Ordering::SeqCst) {
        let timeout = runtime
            .loop_timeout()
            .into_iter()
            .chain(realtime_restorer.due_in())
            .min();
        observed_loop_turn(
            &mut event_loop,
            &mut runtime,
            timeout,
            turn_watch.as_deref(),
        )?;
        // The services' own observations poll power as they arrive; what
        // the broker itself changed this turn is followed here.
        runtime.follow_power_inputs();
        runtime.maintain_performance_snapshot();
        realtime_restorer.maintain();
    }

    let stopping = if runtime.logout_requested {
        "STOPPING=1\nSEEDDESK_LOGOUT=1".to_owned()
    } else {
        match crate::locations::RuntimeLocations::from_session()
            .map_err(|error| std::io::Error::other(format!("{error:#}")))
            .and_then(|layout| crate::session_supervisor::broker_state(layout.runtime_directory()))
        {
            Ok(state) if state.restart_pid == std::process::id() && state.restart_nonce != 0 => {
                // A pending lock request also keeps recovery locked: the
                // generation may not yet have committed its lock appearance.
                let locked = runtime.wayland.desktop_appearance.lock_screen
                    || runtime.wayland.desktop_power.lock_required
                    || runtime.recovery_lock.preserve_locked();
                format!(
                    "STOPPING=1\nSEEDDESK_RESTART_NONCE={}\nSEEDDESK_LOCKED={}",
                    state.restart_nonce,
                    u8::from(locked)
                )
            }
            _ => "STOPPING=1\nSTATUS=orderly shutdown".to_owned(),
        }
    };
    if let Err(error) = diagnostics::notify_systemd(&stopping) {
        warn!(event = "stopping_notify_failed", %error);
    }
    // Stops active capture streams on shutdown by closing their inputs so writer programs finish
    // and flush playable recordings up to the stop point.
    runtime.stop_every_desktop_capture();
    runtime.stop_every_background_job();
    runtime.stop_cooperation_host();
    runtime.stop_every_clipboard_conversion();
    runtime.stop_every_background_half();
    runtime.stop_input();
    info!(
        event = "shutdown",
        uptime_ms = crate::clock::measured_since(runtime.started).as_millis(),
        "SeedDesk stopped"
    );
    Ok(())
}

/// Must be a filesystem socket in the private runtime dir, not an abstract socket, so
/// network-sharing sandboxes cannot reach it.
fn start_desktop_service_relay(
    path: &Path,
    uid: u32,
) -> Result<channel::Channel<IncomingServiceCall>> {
    let (sender, source) =
        channel::sync_channel::<IncomingServiceCall>(MAX_DESKTOP_SERVICE_REQUESTS);
    let listener = desktop_service::bind_listener(path, uid)
        .context("publish the application-to-desktop service relay")?;
    read_desktop_service_calls(listener, uid, sender)
        .context("start the application-to-desktop service relay")?;
    Ok(source)
}

fn read_desktop_service_calls(
    listener: OwnedFd,
    uid: u32,
    sender: channel::SyncSender<IncomingServiceCall>,
) -> io::Result<()> {
    thread::Builder::new()
        .name("seeddesk-desktop-service".to_owned())
        .spawn(move || {
            let mut refusals = AcceptRefusals::new();
            loop {
                let connection = match accept_on_listener_thread(
                    &mut refusals,
                    || desktop_service::accept_service_connection(&listener),
                    None,
                ) {
                    Accepted::Connection { value, .. } => value,
                    Accepted::Paused { .. } => continue,
                    Accepted::Failed(error) => {
                        warn!(
                            event = "desktop_service_call_refused",
                            error = %error,
                            "an invalid application service call was closed"
                        );
                        continue;
                    }
                };
                match desktop_service::read_accepted_call(connection, uid) {
                    Ok(call) => {
                        if !queue_desktop_service_call(&sender, call) {
                            break;
                        }
                    }
                    Err(error) => {
                        if error
                            .downcast_ref::<io::Error>()
                            .is_some_and(|error| error.kind() == io::ErrorKind::Interrupted)
                        {
                            continue;
                        }
                        warn!(
                            event = "desktop_service_call_refused",
                            error = %format_args!("{error:#}"),
                            "an invalid application service call was closed"
                        );
                    }
                }
            }
        })
        .map(drop)
}

/// Accepts one connection on a listener thread via accept_for_listener, pausing through
/// AcceptRefusals when the FD table is full and logging once to the journal.
pub(crate) fn accept_on_listener_thread<T>(
    refusals: &mut AcceptRefusals,
    accept: impl FnMut() -> io::Result<T>,
    stop: Option<BorrowedFd<'_>>,
) -> Accepted<T> {
    let accepted = seeddesk_core::descriptor_limit::accept_for_listener(refusals, accept, stop);
    #[cfg(test)]
    if matches!(accepted, Accepted::Paused { .. }) {
        listener_pauses::paused();
    }
    accepted
}

/// The pauses of the broker's threaded listeners, for a test that waits for
/// one before it frees the descriptor table.
#[cfg(test)]
pub(crate) mod listener_pauses {
    static PAUSES: seeddesk_wait::Shared<usize> = seeddesk_wait::Shared::new(0);

    pub(super) fn paused() {
        PAUSES.update(|pauses| *pauses += 1);
    }

    pub(crate) fn await_pause(bound: &impl seeddesk_wait::Bound) -> bool {
        PAUSES.wait_until(bound, |pauses| *pauses > 0).is_some()
    }
}

fn insert_desktop_service_source(
    event_loop: &EventLoop<'static, Runtime>,
    source: channel::Channel<IncomingServiceCall>,
) -> Result<()> {
    event_loop
        .handle()
        .insert_source(source, |event, _, runtime| match event {
            ChannelEvent::Msg(call) => runtime.accept_desktop_service_request(call),
            ChannelEvent::Closed => error!(
                event = "desktop_service_channel_closed",
                "application service calls can no longer reach the desktop generation"
            ),
        })
        .map_err(|error| anyhow!("insert desktop service request channel: {error}"))?;
    Ok(())
}

/// 8ms poll used only during un-signaled episodes (pointer-motion backlog draining, recovering
/// desktop, UI inventory, or failed input observer) because socket writability does not signal the
/// pointer queue's lower recovery watermark.
const EPISODE_POLL: Duration = Duration::from_millis(8);

/// Fallback only when installing a service lifetime observer failed.
const LEASE_POLL: Duration = Duration::from_millis(250);

/// How often the loop looks at the console's active virtual terminal while
/// the seat is lost, to notice the session coming back.
const LOST_SEAT_POLL: Duration = Duration::from_millis(100);

impl Runtime {
    /// Returns the soonest maintenance deadline or active un-signaled episode poll interval, or
    /// None when neither exists so an idle desktop sleeps until an event wakes it.
    fn loop_timeout(&self) -> Option<Duration> {
        let now = crate::clock::behaviour();
        let deadlines = [
            self.executable_lease_deadline(),
            self.background_half_deadline(),
            self.repository_listing_deadline(),
            self.wayland.window_session_deadline(),
            self.power_deadline(),
            self.display_trial_deadline(),
            self.application_network.maintenance_deadline(),
        ]
        .into_iter()
        .flatten()
        .map(|deadline| deadline.saturating_duration_since(now));
        let episodes = [
            (self.wayland.pending_pointer_motion.is_some()
                || self.wayland.pending_relative_pointer_motion.is_some()
                || self.input_streams_need_poll()
                || self.desktop_recovery.is_some()
                || self.pending_ui_inventory.is_some())
            .then_some(EPISODE_POLL),
            self.service_lifetimes_need_poll().then_some(LEASE_POLL),
            self.seat_lost_at.is_some().then_some(LOST_SEAT_POLL),
            self.performance.next_due_in(),
        ]
        .into_iter()
        .flatten();
        deadlines.chain(episodes).min()
    }
}

#[cfg(test)]
fn run_loop_turn(
    event_loop: &mut EventLoop<'static, Runtime>,
    runtime: &mut Runtime,
    timeout: Option<Duration>,
) -> Result<()> {
    observed_loop_turn(event_loop, runtime, timeout, None)
}

/// Says when the event loop's wait ends, so that the callbacks the loop runs before its dispatch
/// returns are observed for stalls and its idle sleep is not. It has no descriptor and wakes
/// nothing.
struct LoopWake(Rc<performance::stall_watch::Watch>);

impl calloop::EventSource for LoopWake {
    type Event = ();
    type Metadata = ();
    type Ret = ();
    type Error = std::convert::Infallible;
    const NEEDS_EXTRA_LIFECYCLE_EVENTS: bool = true;

    fn process_events<F>(
        &mut self,
        _: calloop::Readiness,
        _: calloop::Token,
        _: F,
    ) -> std::result::Result<PostAction, Self::Error>
    where
        F: FnMut(Self::Event, &mut Self::Metadata) -> Self::Ret,
    {
        Ok(PostAction::Continue)
    }

    fn register(
        &mut self,
        _: &mut calloop::Poll,
        _: &mut calloop::TokenFactory,
    ) -> calloop::Result<()> {
        Ok(())
    }

    fn reregister(
        &mut self,
        _: &mut calloop::Poll,
        _: &mut calloop::TokenFactory,
    ) -> calloop::Result<()> {
        Ok(())
    }

    fn unregister(&mut self, _: &mut calloop::Poll) -> calloop::Result<()> {
        Ok(())
    }

    fn before_handle_events(&mut self, _: calloop::EventIterator<'_>) {
        self.0.woke();
    }
}

/// Runs one event-loop turn (poll up to timeout, dispatch ready sources, then ordered per-turn
/// maintenance); shared between the live loop (Runtime::loop_timeout) and the headless test harness
/// (zero wait).
fn observed_loop_turn(
    event_loop: &mut EventLoop<'static, Runtime>,
    runtime: &mut Runtime,
    timeout: Option<Duration>,
    watch: Option<&performance::stall_watch::Watch>,
) -> Result<()> {
    // Recorded at turn start without a scoped end so gaps between turns and hangs before the next
    // turn are measured.
    performance::loop_turn_begins();
    {
        let _span = performance::span(Phase::LoopDispatch);
        event_loop
            .dispatch(timeout, runtime)
            .context("dispatch compositor event loop")?;
    }
    // Idle dispatch can legitimately sleep for seconds. The watch began when that sleep ended,
    // so it covers the callbacks above and everything below, gaps between named phases included.
    let _observed = watch.map(performance::stall_watch::Watch::begin);
    // Before anything this wake brought is handed on: a sleep the power
    // service did not see coming still ends locked.
    runtime.lock_after_unseen_sleep();
    // A removed seat notifier cannot report a later VT return. Its independent
    // observation retires a permanently lost session before more work runs.
    runtime.maintain_lost_seat();
    // First desktop work, so answers arriving during dispatch are adopted
    // before this turn's input is routed behind them.
    runtime.receive_desktop_answers();
    runtime.maintain_desktop_recovery();
    runtime.maintain_display_trial();
    runtime.maintain_x_display_readiness();
    runtime.finish_display_save();
    runtime.maintain_executable_leases();
    runtime.apply_input();
    runtime.maintain_input_streams();
    let previous_routing = runtime.wayland.desktop_input_routing;
    runtime.refresh_input_routing();
    if runtime.wayland.desktop_input_routing != previous_routing {
        runtime.dispatch_desktop_event(DesktopEvent::InputRouting {
            input: crate::desktop_protocol::InputRoutingEvent::Changed,
        });
    }
    runtime.publish_key_descriptions(None);
    // Run after the input drain so overdue repeat timers do not fire for keys whose release is
    // already queued.
    runtime.deliver_desktop_wake();
    // After the input drain, because the pointer moving is one of the four
    // things that decide the answer, and the drain is where it moves.
    runtime.synchronize_pointer_constraint();
    runtime.maintain_service_sockets();
    runtime.maintain_desktop_service_requests();
    // The one semantic UI inventory collection is bounded by this loop
    // rather than by the generation answering it, so a collection nobody
    // will ever finish cannot refuse every read after it.
    runtime.maintain_ui_inventory();
    // Runs before reaping and outside seat dispatch (where registry and launch machinery aren't
    // reachable) so pending derived-type clipboard pastes start immediately.
    runtime.start_pending_clipboard_conversions();
    runtime.maintain_transfer_mediations();
    runtime.drain_pending_transfer_receives();
    runtime.maintain_transfer_receives();
    runtime.maintain_application_windows();
    runtime.application_network.maintain_accounts_if_due();
    // Before the halves below, so an app whose repository was just removed
    // is neither started again nor left running.
    runtime.maintain_repository_listing();
    runtime.forward_theme_access_change();
    // After the reaping above, because a half that has just ended is one
    // this turn can already decide the next start for.
    runtime.maintain_background_halves();
    // Reconciles window removals from X11, stopped app X servers, and process reaping before
    // drawing so generation-owned chrome cannot outlive a vanished client surface until a later
    // event.
    runtime.place_what_clients_brought();
    runtime.wayland.maintain_window_sessions();
    runtime.wayland.expire_app_calls();
    // After every focus change this turn could make, the reaping and the
    // removals above included.
    runtime.publish_front_launch();
    runtime.forward_native_idle_inhibitor_change();
    runtime.forward_input_method_change();
    runtime.forward_target_geometry_change();
    runtime.forward_pointer_assistance();
    runtime.forward_pointer_cursor_change();
    runtime.draw_client_damage();
    runtime.maintain_lock_frame_grace();
    runtime.wayland.recover_pointer_motion_from_backpressure();
    // After everything in this turn that can change the clipboard or who may
    // read it, and before the flush that carries it.
    runtime.wayland.deliver_clipboard();
    let _span = performance::span(Phase::ClientFlush);
    runtime
        .wayland
        .display_handle
        .flush_clients()
        .context("flush Wayland clients")?;
    Ok(())
}

#[cfg(test)]
#[path = "compositor/tests/applications_lifecycle.rs"]
mod application_lifecycle_tests;
#[cfg(test)]
#[path = "compositor/tests/applications_registry.rs"]
mod application_registry_tests;
#[cfg(test)]
#[path = "compositor/tests/generation.rs"]
mod generation_tests;
#[cfg(test)]
#[path = "compositor/tests/hardware.rs"]
mod hardware_tests;
#[cfg(test)]
#[path = "compositor/tests/rendering.rs"]
mod rendering_tests;
#[cfg(test)]
#[path = "compositor/tests/services.rs"]
mod service_tests;
#[cfg(test)]
#[path = "compositor/tests/wayland.rs"]
mod wayland_tests;
#[cfg(test)]
#[path = "compositor/tests/windows.rs"]
mod window_tests;

#[cfg(test)]
#[allow(unused_imports)]
use application_lifecycle_tests::*;
#[cfg(test)]
#[allow(unused_imports)]
use application_registry_tests::*;
#[cfg(test)]
#[allow(unused_imports)]
use generation_tests::*;
#[cfg(test)]
#[allow(unused_imports)]
use hardware_tests::*;
#[cfg(test)]
#[allow(unused_imports)]
use service_tests::*;
#[cfg(test)]
#[allow(unused_imports)]
use wayland_tests::*;
#[cfg(test)]
#[allow(unused_imports)]
use window_tests::*;
