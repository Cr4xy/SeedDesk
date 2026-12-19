#!/usr/bin/env python3
"""Black-box SeedDesk VM acceptance harness."""

from __future__ import annotations

import argparse
import base64
from collections.abc import Callable
from contextlib import contextmanager
import ctypes
from dataclasses import dataclass
import errno
import functools
import hashlib
import inspect
import json
import os
from pathlib import Path
import re
import shlex
import shutil
import signal
import socket
import stat
import struct
import subprocess
import sys
import tempfile
import threading
import time
import uuid
import zlib

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, os.fspath(ROOT / "scripts"))
sys.path.insert(0, os.fspath(Path(__file__).resolve().parent))
from process_scope import CommandCancelled, command_main  # noqa: E402
from lock_context import (  # noqa: E402
    acquire_flock,
    acquire_ofd_write_lock_byte,
    clear_holder_set,
    clear_slot_context,
    describe_context,
    LockMode,
    LockPurpose,
    publish_exclusive_context,
    published_holder,
    publish_slot_context,
    read_slot_context,
    release_flock,
    release_ofd_write_lock_byte,
)
from vm_transport import (  # noqa: E402
    ACKNOWLEDGED_QCODE_TO_EVDEV,
    InputStateFollower,
    JsonStateObserver,
    JournalFollower,
    MultiplexedSsh,
    QmpSession,
    TransportMetrics,
)

from vm_acceptance.application_notifications import (  # noqa: E402
    verify_standard_application_notifications,
)
from vm_acceptance.capture_portals import (  # noqa: E402
    PORTAL_X11_LAUNCH_MARKER,
    await_portal_delivery_after_resume,
    portal_indicator_frame,
    start_portal_x11_source_from_terminal,
    stop_portal_from_indicator,
    verify_application_capture_portals,
)
from vm_acceptance.configuration import (  # noqa: E402
    AGENT_MODELS,
    ARTIFACTS,
    BACKGROUND_WORK_MINIMUM_NICE_ENV,
    BACKEND_ACCENTS,
    CACHE,
    CACHE_FAILURE_MARKER,
    GUEST_HOST_KEY_ALIAS,
    CACHE_MARKER,
    CACHE_BUILD_FINISHING_SECONDS,
    CACHE_PROVISIONING_SECONDS,
    CACHE_READY_MARKER,
    CACHE_SCHEMA,
    CLAUDE_CHAT_MODEL,
    CODEX_CHAT_MODEL,
    CODEX_STREAM_FENCE_HELD,
    CODEX_STREAM_FENCE_MESSAGES,
    CODEX_STREAM_FENCE_RELEASE,
    Clock,
    EXPANDED_TRANSCRIPT_SAMPLE_DEADLINE_SECONDS,
    EXPANDED_TRANSCRIPT_SAMPLE_SECONDS,
    GUEST_DISK_SIZE,
    GUEST_X_SERVER,
    HOST_COLLISION_LOG,
    HOST_COLLISION_SOCKET,
    HOST_COLLISION_WRAPPER,
    HOST_DESKTOP_ACTIVE_COMMAND,
    HOST_DESKTOP_LOG,
    HOST_DESKTOP_SERVICE,
    HOST_DESKTOP_STOP_MESSAGE,
    HOST_DESKTOP_SWITCH_KEY,
    HOST_DESKTOP_TTY,
    HOST_DESKTOP_VT,
    HOST_DESKTOP_WRAPPER,
    HOST_SESSION_RECORD,
    INSTALLED_X_SERVER,
    INSTALLED_X_SERVER_PATH_COMPONENTS,
    MAX_RETAINED_PPM_BYTES,
    MODEL_PROVIDER_IDS,
    MUTATOR_CHAT_START_TIMEOUT_SECONDS,
    MUTATOR_DIAGNOSTIC_TIMEOUT_SECONDS,
    MUTATOR_PERFORMANCE_INTERVAL_SECONDS,
    PERFORMANCE_SNAPSHOT_DROP_IN,
    PERFORMANCE_SNAPSHOT_SECONDS_ENV,
    PROVIDER_ACTIVITY_AFTER,
    PROVIDER_ACTIVITY_BEFORE,
    PROVIDER_ACTIVITY_CALLS,
    PROVIDER_ACTIVITY_LINES,
    PROVIDER_ACTIVITY_MARKER,
    PROVIDER_ACTIVITY_TRIGGER,
    PROVIDER_ACTIVITY_TURN_TIMEOUT_SECONDS,
    PROVISIONED_CACHE_LOCK_NAME,
    PROVISIONED_CACHE_LOCK_POLL_SECONDS,
    PROVISIONED_CACHE_LOCK_REPORT_SECONDS,
    PROVISIONED_CACHE_RETAINED_PAIRS,
    PROVISIONED_CACHE_TURNSTILE_NAME,
    READ_ONLY_TRANSPORT_RETRY_SECONDS,
    SCREENDUMP_READY_POLL_SECONDS,
    SCREENDUMP_READY_SECONDS,
    SSH_TRANSPORT_RETRY_INTERVAL_SECONDS,
    SYSTEM_CLOCK,
    VM_LOCK_PATH_ENV,
    VM_SLOT_GUEST_CPUS,
    VM_SLOT_MAXIMUM,
    VM_SLOT_POLL_INTERVAL,
    VM_SLOT_PORT_BASE,
    VM_SLOT_PORT_SPAN,
    X_CLIENT_INPUT_EVENT_SECONDS,
    X_SERVER_BUILD,
    X_SERVER_DECOYS,
    X_SERVER_DECOY_MARKER,
    X_SERVER_VERSION,
)
from vm_acceptance.consent import (  # noqa: E402
    verify_raw_diagnostic_consent,
)
from vm_acceptance.core import (  # noqa: E402
    CacheFileChanged,
    ExactCacheFile,
    ExactCacheReferences,
    FileIdentity,
    LayerTermination,
    arm_parent_death_signal,
    cached_image,
    detached_guest_process,
    preflight,
    require,
    require_background_work_process_priority,
    run,
    sha256_file,
)
from vm_acceptance.desktop_app_launches import (  # noqa: E402
    verify_a_background_half_measures_before_anything_is_opened,
    verify_an_installed_desktop_action_runs,
    verify_a_repository_app_starts_from_the_start_menu,
)
from vm_acceptance.desktop_apps import (  # noqa: E402
    recorded_x_device_scales,
    verify_the_desktop_application_environment,
)
from vm_acceptance.desktop_helpers import (  # noqa: E402
    connected_displays,
    desktop_folder_icon,
    display_logical_size,
    verify_a_menu_hears_the_display_it_is_drawn_on,
    verify_a_subsurface_inherits_its_parent_scale,
    verify_arranged_desktop_survives_a_restart,
    verify_the_desktop_shows_and_opens_what_it_holds,
)
from vm_acceptance.explicit_synchronisation import (  # noqa: E402
    verify_clients_can_say_when_a_buffer_is_drawn,
    verify_x_servers_take_the_explicit_synchronisation_path,
)
from vm_acceptance.failure_artifacts import (  # noqa: E402
    MAX_VM_ARTIFACT_JANITOR_ENTRIES,
    VmActiveArtifactJanitorResult,
    VmArtifactRunLease,
    _png_chunk,
    _ppm_png_bytes,
    _record_vm_artifact_janitor_errors,
    _vm_failure_directory_mode,
    compact_vm_failure_frames,
    new_vm_artifact_directory,
    prune_orphaned_vm_active_artifacts,
    prune_vm_failure_artifacts,
    publish_vm_failure_artifacts,
    retain_dnd_probe_evidence,
    retire_bulky_vm_run_inputs,
    rewritten_vm_failure,
    run_vm_artifact_janitor,
)
from vm_acceptance.desktop_reload import desktop_cleanup_phase, desktop_reload_phase  # noqa: E402
from vm_acceptance.focused_desktop import (  # noqa: E402
    desktop_services_phase,
    desktop_shell_and_input_phase,
)
from vm_acceptance.focused_desktop_experiments import (  # noqa: E402
    verify_session_polkit_authentication,
)
from vm_acceptance.focused_mutator import (  # noqa: E402
    mutator_lifecycle_phase,
)
from vm_acceptance.focused_vkms import (  # noqa: E402
    vkms_acceptance_phase,
)
from vm_acceptance.full_media import (  # noqa: E402
    full_media_and_hardware_phase,
)
from vm_acceptance.full_mutator_conversations import (  # noqa: E402
    full_mutator_conversation_phase,
)
from vm_acceptance.full_mutator_shell import (  # noqa: E402
    full_mutator_shell_phase,
)
from vm_acceptance.full_protocols import (  # noqa: E402
    full_protocol_phase,
)
from vm_acceptance.full_reload import (  # noqa: E402
    full_reload_and_vt_phase,
)
from vm_acceptance.full_shell_input import (  # noqa: E402
    full_shell_and_input_phase,
)
from vm_acceptance.full_shutdown import (  # noqa: E402
    full_shutdown_phase,
)
from vm_acceptance.guest import (  # noqa: E402
    Guest,
    hmp_screendump_path,
)
from vm_acceptance.guest_preflight_fixture_backend import (  # noqa: E402
    verify_gnome_terminal_is_absent,
)
from vm_acceptance.interactive_exchange import (  # noqa: E402
    require_terminal_marker,
    verify_interactive_exchange_primitives,
)
from vm_acceptance.journal import (  # noqa: E402
    await_journal_event,
    await_screen_captures,
    completed_application_crash_origin,
    journal_event_count,
    journal_events,
    journal_record,
    journal_snapshot,
    paste_accounts,
    screen_captures,
    wait_for_guest_path,
    wait_for_journal,
    wait_for_pasted_attachment_publication,
    wait_for_vt9_lifecycle,
)
from vm_acceptance.keyboard import (  # noqa: E402
    DEFAULT_KEY_HOLD_SECONDS,
    held_key,
    hold_key,
    hold_key_after_client_acknowledges,
    hold_key_until_frame,
    press_backspace,
    press_key,
    press_key_after_guest_acknowledges,
    press_key_chord_after_guest_acknowledges,
    press_print,
    require_guest_key_state,
    send_key_batch_after_guest_acknowledges,
    send_key_transition,
    send_key_transition_after_guest_acknowledges,
    switch_display_vt,
    tap_key,
    type_text,
)
from vm_acceptance.launch import (  # noqa: E402
    HOST_LIMIT_EVENTS,
    INOTIFY_INSTANCE_FLOOR,
    INOTIFY_INSTANCE_LIMIT,
    INOTIFY_INSTANCE_LIMIT_FILE,
    generation_application_arguments,
    host_limit_decisions,
    inotify_instance_limit,
    launch_command,
    sibling_generation_artifact,
    verify_the_session_left_enough_inotify_instances,
)
from vm_acceptance.media import (  # noqa: E402
    VIDEOS_DIRECTORY,
    audio_tone_levels,
    await_saved_recording,
    copy_one_screen,
    guest_output_monitor_sample,
    record_screen_with_audio_choice,
    recording_event_count,
    recording_probe,
    recording_streams,
    require_audio_sync,
    saved_recordings,
    verify_a_recording_becomes_a_playable_file,
    verify_a_running_recording_is_framed_outside_what_it_records,
    verify_active_window_recording_is_isolated_and_tracks_identity,
    verify_guest_output_audio_observation,
    verify_recording_audio_and_quality,
    verify_recording_lock_privacy,
    x_clipboard,
)
from vm_acceptance.mutator_chat import (  # noqa: E402
    await_mutator_diagnostic,
    chat_identity,
    chat_spend,
    chat_worktree,
    deferred_workspace_is_absent,
    fake_provider_activity_command,
    mutator_chat_created_count,
    prepare_chat_messages,
    prepared_messages,
    prepared_sidecar_path,
    require_chat_cost,
    send_first_chat_message,
    settled_prepared_messages,
    spend_sidecar_path,
    start_chat_with_model,
    transcript_path,
    verify_widget_picker_scanout,
    verify_all_backends_reach_one_declared_tool_bridge,
    verify_the_worktree_path_opens_seeddesk_file_explorer,
    workspace_materialized_sidecar_path,
)
from vm_acceptance.mutator_pointer import (  # noqa: E402
    click_mutator_position,
    click_mutator_position_with_relative_traversal,
    mutator_wheel_event,
    mutator_window_height,
    mutator_window_width,
    pointer_correction,
    probe_pointer,
    scroll_mutator_down_one_wheel_step,
)
from vm_acceptance.mutator_process import (  # noqa: E402
    MERGE_MANAGER_COMMAND_PREFIXES,
    MUTATOR_AGENT_PATTERNS,
    MUTATOR_ARCHIVE_ROW_RISE,
    MUTATOR_CHAT_AGENT_CHILD,
    MUTATOR_CHAT_ROWS,
    MUTATOR_MANAGER_ROW_RISE,
    MUTATOR_NEW_APP_BUTTON,
    MUTATOR_NEW_APP_FORM_PATTERN,
    MUTATOR_SEND_TIME,
    application_client_pid,
    application_started_pids,
    chat_agent_pid,
    mapped_window_rectangle,
    mutator_chat_host_pid,
    mutator_frontend_pid,
    mutator_guardian_pids,
    mutator_session_processes,
    parse_mutator_guardians,
    parse_process_forest,
    process_forest,
    process_is_descendant,
    process_set_is_gone,
    process_survivor_report,
    resume_recorded_conversations,
    submit_existing_chat_message,
    surviving_mapped_window_rectangle,
    wait_for_process_set_gone,
)
from vm_acceptance.mutator_ui import (  # noqa: E402
    ExpandedTranscriptPerformanceSample,
    application_work_tally,
    await_application_performance,
    current_performance_snapshot,
    open_the_mutator_window,
    performance_session_counter,
    expanded_transcript_shortfall,
    sample_expanded_transcript_until_responsive,
    verify_canonical_desktop_observation,
    verify_expanded_provider_activity_remains_responsive,
    verify_provider_activity_is_interleaved_and_scrollable,
    verify_the_first_codex_turn_streams_and_completes,
    verify_the_fault_bundle_opens_its_mutator,
)
from vm_acceptance.network_attribution import (  # noqa: E402
    verify_application_network_activity_is_attributed,
)
from vm_acceptance.output_pointer_grid import (  # noqa: E402
    verify_each_snapshot_grid_has_one_public_pointer_rectangle,
)
from vm_acceptance.performance_record import (  # noqa: E402
    verify_performance_record,
)
from vm_acceptance.pointer import (  # noqa: E402
    OutputSpaces,
    absolute_axis,
    click_left,
    click_left_after_guest_acknowledges,
    click_left_until_window_menu_closes,
    click_pointer_button_after_guest_acknowledges,
    click_right,
    desktop_point,
    double_click_left,
    guest_pointer_space,
    hold_left_after_guest_acknowledges,
    hold_pointer_button_after_guest_acknowledges,
    latest_wayland_socket,
    move_mouse_relative,
    place_pointer_absolutely,
    place_pointer_with_relative_mouse,
    release_left_after_guest_acknowledges,
    release_pointer_button_after_guest_acknowledges,
    send_pointer_motion,
    settle_full_vm_pointer_after_resume,
    steer_pointer,
    wait_for_guest_pointer_button_state,
)
from vm_acceptance.portals import (  # noqa: E402
    application_bus_address,
    approve_portal_picker,
    await_portal_client,
    begin_approved_screencast,
    close_portal_session,
    portal_picker_frame,
    portal_pointer_on_primary,
    portal_stream_is_ready,
    read_portal_client_state,
    start_portal_client,
)
from vm_acceptance.protocol_clients import (  # noqa: E402
    verify_a_client_can_hold_the_pointer,
    verify_the_managed_x_server_is_the_one_seeddesk_built,
    verify_touch_devices_reach_a_client,
)
from vm_acceptance.guest_facts import GuestHostKey  # noqa: E402
from vm_acceptance.provisioning import (  # noqa: E402
    PROVISIONED_CACHE_ENTRY,
    ProvisionedImageLease,
    ProvisionedImageSession,
    _acquire_provisioned_cache_flock,
    _provisioned_cache_entries,
    _unlink_unchanged_cache_entry,
    _validate_provisioned_image,
    artifact_assignment,
    build_provisioned_image,
    cache_identity,
    ensure_guest_host_key,
    ensure_ssh_key,
    host_desktop_session_probe,
    provisioned_cache_entry_lock,
    provisioned_cache_lock,
    provisioning_cloud_config,
    prune_provisioned_cache,
    ARTIFACT_SHARE_TAG,
    runtime_setup_command,
    ssh_command,
    try_prune_provisioned_cache,
    validate_provisioned_image,
    validated_ssh_public_key,
    wait_for_ssh,
)
from vm_acceptance.screenshots import (  # noqa: E402
    RECORDING_NOTICE_SECONDS,
    open_snipping_tool,
    press_snipping_key,
    press_snipping_key_before_pointer,
    probe_inactive_pointer_then_reactivate,
    snip,
)
from vm_acceptance.session_devices import (  # noqa: E402
    verify_input_is_followed_apart_from_rendering,
    verify_the_desktop_opens_no_hid_device_it_was_not_told_to,
    verify_the_desktop_user_can_open_the_sound_devices,
)
from vm_acceptance.session_shutdown import (  # noqa: E402
    open_start_shutdown_confirmation,
    settle_shutdown_probe_prompt,
    verify_polite_start_shutdown,
)
from vm_acceptance.shell_session import (  # noqa: E402
    X_PAIRING_PROBE,
    X_PAIRING_PROBE_GEOMETRY,
    X_PAIRING_PROBE_WINDOWS,
    X_SURFACE_PAIRING_FAULTS,
    close_popup_probe,
    launch_popup_probe,
    start_terminal_from_structured_desktop_entry,
    verify_a_window_can_stand_across_two_screens,
    verify_a_window_stands_on_the_rectangle_it_was_given,
    verify_application_context_menu,
    verify_every_process_of_a_launch_names_the_application_it_belongs_to,
    verify_the_focused_window_wears_a_border,
    verify_the_lock_screen_holds_the_session_shut,
    verify_the_menu_pastes_what_an_application_copied,
    verify_two_x_servers_pair_their_own_surfaces,
)
from vm_acceptance.shell_window import (  # noqa: E402
    verify_bar_tab_menu,
)
from vm_acceptance.slot_locking import (  # noqa: E402
    admitted_vm_slot,
    claim_vm_slot,
    ensure_vm_slot_lock,
    release_vm_slot,
    slot_port,
    vm_slot_lock_path,
)
from vm_acceptance.terminal import (  # noqa: E402
    launch_seedterm_from_desktop_menu,
    type_terminal_command,
    submit_terminal_command,
    unlock_session_if_needed,
)
from vm_acceptance.terminal_bus_lifetime import (  # noqa: E402
    BUS_LIFETIME_PROBE,
    bus_lifetime_probe_calls,
    start_bus_lifetime_probe_from_the_focused_terminal,
    verify_a_descendant_keeps_the_focused_terminals_bus,
)
from vm_acceptance.touch_input import (  # noqa: E402
    park_pointer_on_the_desktop,
    qmp_multitouch_event,
    send_multitouch_frame,
    touch_axis,
    verify_touchscreen_and_touchpad_input,
)
from vm_acceptance.visual import (  # noqa: E402
    CURSOR_PROBE_WINDOW_COLOR,
    POINTER_LOCK_COMPANION_WINDOW_COLOR,
    POINTER_LOCK_CURSOR_HINT,
    POINTER_LOCK_PROBE_WINDOW_COLOR,
    POINTING_HAND_PALM_ROW,
    POINTING_HAND_STEM_ROWS,
    POINTING_HAND_STEM_TOP,
    TEXT_BEAM_STEM_ROWS,
    TEXT_BEAM_STEM_TOP,
    band_probe,
    bar_clock_is_drawn,
    bar_clock_pixels,
    bar_frame_rate_pixels,
    bar_strip,
    bar_strip_color_pixels,
    blank_rect,
    caret_bounds,
    changed_pixels_above_the_bar,
    client_ink,
    color_bounds,
    complete_screendump,
    cursor_tip,
    distinct_colors,
    focused_bar_button,
    frames_differ_beyond_the_caret_and_clock,
    full_vm_pointer_region,
    menu_mark_strip,
    message_text_right_edge,
    mutator_agent_stop_is_visible,
    mutator_shaded,
    mutator_window_origin,
    pixel_matches,
    pointing_hand_tip,
    ppm_box_color_count,
    ppm_color_components,
    ppm_color_count,
    ppm_image,
    ppm_pixel,
    ppm_region,
    ppm_region_beyond_the_bar_readings,
    ppm_region_color_count,
    ppm_summary,
    provider_activity_toggle_boxes,
    new_app_caret_bounds,
    resize_arrow_tip,
    scanout_area_above_the_bar,
    selection_outline_box,
    selection_outline_size,
    settle_caret,
    settle_caret_departure,
    settle_frame,
    settle_message_field,
    solid_component_bounds,
    solid_color_marks,
    text_beam_tip,
    wait_for_complete_screendump,
    wears_border_bands,
    wears_color,
    window_frame_bounds,
    window_menu_panel,
    window_menu_row_center,
    window_menu_row_pixels,
)
from vm_acceptance.visual_constants import (  # noqa: E402
    ACTION_OUTCOME_TIMEOUT,
    BAR_CLOCK_BOX_WIDTH,
    BAR_CLOCK_MINIMUM_VISIBLE_PIXELS,
    BAR_CLOCK_TEXT_MIN_CHANNEL,
    BAR_FRAME_RATE_BOX_LEFT,
    BAR_FRAME_RATE_BOX_RIGHT,
    BAR_FRAME_RATE_COLOR,
    BAR_READINGS_BOX_WIDTH,
    BAR_WINDOW_STRIP_LEFT,
    BROKER_CURSOR_COLOR,
    BWRAP_PROBE_COMMAND,
    CHAT_HOST_EPOCH_PATTERN,
    CHAT_HOST_NONCE_PATTERN,
    CHAT_HOST_SOCKET_TOKEN_PATTERN,
    CURSOR_BOTTOM_ROW,
    CURSOR_FILL_COLOR,
    CURSOR_OUTLINE_COLOR,
    CURSOR_TOP_ROW,
    DESKTOP_ACTION_MARKER,
    DESKTOP_ACTION_ROW,
    DESKTOP_BACKGROUND_COLOR,
    DESKTOP_FOLDER_COLOR,
    DESKTOP_STATE_PATH,
    DESKTOP_STORE_SCHEMA,
    FAULT_VT_RETURN_TIMEOUT,
    FOCUS_BORDER_COLOR,
    FOCUS_BORDER_WIDTH,
    FULL_VM_POINTER_REGION_MINIMUM_Y,
    GENERATION_RELOAD_TIMEOUT,
    SEEDTERM_APPLICATION_ID,
    GUEST_BUTTON_PROBE,
    KEY_REPEAT_DELAY_SECONDS,
    LOCK_COOLDOWN_SECONDS,
    LOCK_CURTAIN_COLOR,
    LOCK_INTRUDER_MARKER,
    LOCK_INTRUDER_MARKER_NAME,
    LOCK_PROMPT_TEXT_PIXELS,
    LOCK_REFUSED_COLOR,
    MENU_BAR_COLOR,
    MENU_BAR_HEIGHT,
    MENU_LIST_PIXELS,
    MENU_MARK_COLUMNS,
    MENU_MARK_CURSOR_ROWS,
    MENU_PANEL_ABSENT,
    MENU_PANEL_COLOR,
    MENU_PANEL_DRAWN,
    MENU_ROW_SELECTED_COLOR,
    MENU_ROW_SELECTED_PIXELS,
    MENU_SIZE_ENTRY_PATH,
    MUTATOR_AGENT_BUBBLE_COLOR,
    MUTATOR_AGENT_STOP_COLOR,
    MUTATOR_AGENT_STOP_MIN_PIXELS,
    MUTATOR_AGENT_RESPONSE_STALL_SECONDS,
    MUTATOR_ATTENTION_BADGE_COLOR,
    MUTATOR_CARD_FILL_COLOR,
    MUTATOR_CARET_COLOR,
    MUTATOR_CARET_HEIGHT,
    MUTATOR_CARET_SETTLE_SECONDS,
    MUTATOR_CARET_WIDTH,
    MUTATOR_CHAT_LIST_TOP,
    MUTATOR_CHAT_MARKER_RIGHT,
    MUTATOR_CLOSE_ROW,
    MUTATOR_MAPPED_PATTERN,
    MUTATOR_MODAL_SHADE_ALPHA,
    MUTATOR_MODAL_SHADE_COLOR,
    MUTATOR_NEW_APP_BUTTON_BOX,
    MUTATOR_NEW_APP_CARET_COLOR,
    MUTATOR_NEW_APP_CARET_HEIGHT,
    MUTATOR_NEW_APP_CARET_WIDTH,
    MUTATOR_NEW_CHAT_BUTTON_BOX,
    MUTATOR_PENDING_CONFIRMATION_COLOR,
    MUTATOR_POINT_CENTER_FROM_RIGHT,
    MUTATOR_POINT_CENTER_Y,
    MUTATOR_SELECTION_COLOR,
    MUTATOR_SIDEBAR_WIDTH,
    MUTATOR_SWITCH_LIST_ROW,
    MUTATOR_UNMAPPED_PATTERN,
    MUTATOR_WINDOW_LIST_ROWS,
    MUTATOR_WORKSPACE_SPACE_CRITICAL_COLOR,
    NOTIFICATION_CARD_COLOR,
    NOTIFICATION_CENTER_COLOR,
    NOTIFICATION_SELECTED_COLOR,
    NOTIFICATION_UNREAD_COLOR,
    POINTER_ROW_TOLERANCE,
    POINTER_STALLED_STEPS,
    POINTER_STALL_MINIMUM_STEP,
    POINTER_STEERING_STEPS,
    PORTAL_INDICATOR_COLOR,
    PORTAL_INDICATOR_GAP,
    PORTAL_INDICATOR_HEIGHT,
    PORTAL_INDICATOR_STOP_WIDTH,
    PORTAL_PICKER_BUTTON_HEIGHT,
    PORTAL_PICKER_CARD_GAP,
    PORTAL_PICKER_CARD_HEIGHT,
    PORTAL_PICKER_HEADER,
    PORTAL_PICKER_INSET,
    PORTAL_PICKER_PADDING,
    PORTAL_PICKER_PANEL_MAX_HEIGHT,
    PORTAL_PICKER_PANEL_MAX_WIDTH,
    PROVIDER_ACTIVITY_COMMAND_COLOR,
    PROVIDER_ACTIVITY_TOGGLE_COLOR,
    PROVIDER_ACTIVITY_TOGGLE_HEIGHT,
    PROVIDER_ACTIVITY_TOGGLE_WIDTH,
    RECORDING_COLOR,
    RECORDING_FRAME_GAP,
    RECORDING_FRAME_THICKNESS,
    RESIZE_ARROW_REACH,
    SECOND_DISPLAY_DEVICE,
    SHELL_TEXT_COLOR,
    SHUTDOWN_PANEL_COLOR,
    SHUTDOWN_PROBE_ENTRY_PATH,
    SHUTDOWN_PROBE_PROMPT_COLOR,
    SHUTDOWN_PROBE_STATE,
    SNIP_OUTLINE_COLOR,
    TERMINAL_TITLE_BAR_ROW,
    TRUSTED_CONTROLLER_PATH,
    USAGE_SPENT_COLOR,
    WINDOW_CARRY_EDGE_GAP,
    WINDOW_CARRY_GRAB_TOLERANCE,
    WINDOW_CARRY_RETURN_TOLERANCE,
    WINDOW_FOCUSED_BUTTON_COLOR,
    WINDOW_FOCUSED_BUTTON_EDGE_COLOR,
    WINDOW_FRAME_SEARCH,
    WINDOW_FRAME_TOLERANCE,
    WINDOW_MENU_PADDING,
    WINDOW_MENU_PANEL_COLOR,
    WINDOW_MENU_ROW_HEIGHT,
    WINDOW_MENU_SEPARATOR_HEIGHT,
    WINDOW_TITLE_BAR_CLEAR_ROWS,
    WINDOW_TITLE_BAR_COLOR,
    WINDOW_TITLE_BAR_HEIGHT,
    WINDOW_TITLE_BAR_PROBE,
    WINDOW_TITLE_BUTTON_WIDTH,
    X_GEOMETRY_HEIGHT,
    X_GEOMETRY_PROGRAM,
    X_GEOMETRY_WIDTH,
)
from vm_acceptance.vm_config import (  # noqa: E402
    ABSOLUTE_POINTER_DEVICE,
    GRAPHICS_VM_MODES,
    KEYBOARD_DEVICE,
    POINTER_DEVICE_DISPLAY,
    POINTER_DEVICE_HEAD,
    RELATIVE_POINTER_DEVICE,
    REQUIRED_VM_APPLICATIONS,
    addressed_by_display,
    graphics_arguments,
    validate_vm_arguments,
)
from vm_acceptance.wayland import (  # noqa: E402
    plant_system_x_server_decoys,
    require_no_system_x_server_ran,
    verify_a_render_device_decision_was_recorded,
)
from vm_acceptance.wayland_presentation import (  # noqa: E402
    verify_ordered_wayland_presentation,
)
from vm_acceptance.x_server_refusal import (  # noqa: E402
    verify_an_unusable_managed_x_server_refuses_x11,
)
from vm_acceptance.xwayland import (  # noqa: E402
    LAUNCH_TEMPORARY_FILE,
    MACHINE_TEMPORARY_FILE,
    SESSION_TEMPORARY_DIRECTORY,
    X11_WINDOW_CONFIGURED,
    await_terminal_shell,
    record_temporary_directory_of_focused_launch,
    running_xwayland_displays,
    start_xlogo_from_the_terminal,
    terminal_x_display,
    terminal_x_displays,
    verify_a_hardcoded_x11_display_stays_with_its_launch,
    verify_application_runtime_directory,
    verify_native_file_explorer_runtime,
    verify_one_temporary_directory_belongs_to_the_whole_session,
    verify_the_clipboard_crosses_display_servers,
    verify_the_desktop_login_session,
    verify_the_x_window_manager_is_named_before_its_application_starts,
    verify_x11_application,
    verify_x11_file_drag_and_drop,
)
from vm_acceptance import runner as runner_module  # noqa: E402
from vm_acceptance.registry import (  # noqa: E402
    PROFILED_MODULES,
    PROFILED_VM_VERIFIER_MODE_OWNERSHIP,
    SCENARIO_HELPER_REGISTRY,
    SCENARIO_PHASE_REGISTRY,
    VERIFIER_REGISTRY,
    VM_SCENARIO_GRAPHS,
)


# The case graph is the one source for complete mode execution, focused case
# closure, scenario observation, and registry consistency checks.
VM_MODE_CASES = VM_SCENARIO_GRAPHS


def _run_vm_layer(args: argparse.Namespace, session: ProvisionedImageSession) -> int:
    return runner_module._run_vm_layer(args, session, VM_MODE_CASES)


def execute_vm_layer(
    args: argparse.Namespace, mode: str, session: ProvisionedImageSession
) -> int:
    return runner_module.execute_vm_layer(
        args, mode, session, VM_MODE_CASES
    )


def spawn_vm_layer(
    args: argparse.Namespace, mode: str, session: ProvisionedImageSession
) -> runner_module.mode_scheduler.ModeWorker:
    return runner_module.spawn_vm_layer(args, mode, session, VM_MODE_CASES)


def _run_vm_attempt(args: argparse.Namespace) -> int:
    return runner_module._run_vm_attempt(args, VM_MODE_CASES)


def main() -> int:
    import test_capabilities
    test_capabilities.initialize_reports()
    parser = argparse.ArgumentParser()
    parser.add_argument(
        "--mode",
        dest="modes",
        action="append",
        choices=tuple(VM_MODE_CASES),
        required=True,
    )
    parser.add_argument(
        "--case",
        action="append",
        help=(
            "run a declared case and its fixture prerequisites; repeat it to run "
            "several cases, and every prerequisite they share once, in one guest "
            "in declared order; valid only with one --mode"
        ),
    )
    parser.add_argument(
        "--keep-going",
        action="store_true",
        help="diagnostic only: continue independent cases in a fresh guest after a failure",
    )
    parser.add_argument(
        "--repeat",
        type=int,
        help=(
            "run the selected case this many times from one snapshot taken "
            "after its prerequisites; diagnostic only"
        ),
    )
    parser.add_argument(
        "--repetition-first",
        type=int,
        help=(
            "the number the first repetition carries, so an exact earlier "
            "repetition can be replayed alone"
        ),
    )
    repetition_profiles = parser.add_mutually_exclusive_group()
    repetition_profiles.add_argument(
        "--repetition-profile",
        help="the declared machine each repetition runs on",
    )
    repetition_profiles.add_argument(
        "--repetition-profile-plan",
        help="ordered profile:count groups summing to --repeat, sharing one prerequisite snapshot",
    )
    parser.add_argument(
        "--repetition-seed",
        help="the recorded seed every repetition's machine and jitter derive from",
    )
    parser.add_argument("--compositor", type=Path, required=True)
    parser.add_argument("--controller", type=Path, required=True)
    parser.add_argument("--desktop", type=Path, required=True)
    parser.add_argument("--renderer", type=Path, required=True)
    parser.add_argument("--xwayland", type=Path, required=True)
    parser.add_argument("--wayland-probe", type=Path, required=True)
    parser.add_argument("--shutdown-probe", type=Path, required=True)
    parser.add_argument("--mutator-seed", type=Path, default=None)
    parser.add_argument(
        "--application", action="append", type=artifact_assignment, default=[]
    )
    parser.add_argument("--fault-compositor", type=Path, required=True)
    parser.add_argument("--fault-controller", type=Path, required=True)
    parser.add_argument("--fault-desktop", type=Path, required=True)
    parser.add_argument("--fault-renderer", type=Path, required=True)
    parser.add_argument(
        "--fault-application", action="append", type=artifact_assignment, default=[]
    )
    args = parser.parse_args()
    try:
        runner_module.validate_case_selection(args, VM_MODE_CASES)
    except ValueError as error:
        parser.error(str(error))
    return _run_vm_attempt(args)


if __name__ == "__main__":
    # Exclude cgroup `full` CPU/memory/IO pressure time (`vm_acceptance.guest_time`) from
    # `SYSTEM_CLOCK` limits.
    # Must stay in `__main__`, never in `main` (which tests call).
    from vm_acceptance.configuration import SYSTEM_CLOCK, count_guest_time
    from vm_acceptance.guest_time import GuestTime
    guest_time = GuestTime.for_process()
    count_guest_time(guest_time)
    # Its first reading, now: the guests run in forked mode workers, so this
    # process may read the clock next only for the summary below, which then
    # covered nothing ("of 0.0 s").
    SYSTEM_CLOCK.monotonic()
    try:
        exit_status = command_main(main)
    except CommandCancelled as interruption:
        exit_status = 128 + interruption.signal_number
    except LayerTermination as interruption:
        exit_status = 128 + interruption.signum
    except KeyboardInterrupt:
        exit_status = 130
    if guest_time is not None:
        SYSTEM_CLOCK.monotonic()
        counted = guest_time.summary()
        print(f"Guest time: of {counted['wall_seconds']:.1f} s, the job's share of work that waited for a "
              f"processor, memory or the disk came to {counted['stalled_seconds']:.1f} s (control group pressure "
              f"and QEMU CPU runwait), so its limits counted {counted['ran_seconds']:.1f} s.", flush=True)
    raise SystemExit(exit_status)
