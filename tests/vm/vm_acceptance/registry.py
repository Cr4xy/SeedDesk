from __future__ import annotations

import inspect
from . import sshfs_recovery_fixture_methods
from . import protocol_spawner_fixture_methods
from . import protocol_x11_fixture_methods
from . import protocol_scene_fixture_methods
from . import desktop_reload_fixture_methods
from . import desktop_account_fixture_methods
from . import network_shares_native_import
from . import sshfs_setup
from . import protocol_x11_experiments
from . import protocol_capture_experiments
from . import protocol_scene_experiments
from . import protocol_terminal_experiments
from . import desktop_reload_experiments
from . import desktop_accounts_experiments
from . import desktop_terminal_experiments
from . import desktop_services_experiments
from . import desktop_shell_experiments

from . import activation
from . import application_notifications
from . import application_focus
from . import appearance
from . import gpu_scene
from . import gpu_scene_experiments
from . import gpu_scene_fixture_backend
from . import appearance_experiments
from . import appearance_fixture_backend
from . import appearance_sources
from . import application_shortcuts
from . import audio_source
from . import bar_clock
from . import capture_portals
from . import camera_portal
from . import camera_fixture_backend
from . import camera_sources
from . import color_picker
from . import clipboard_payload
from . import consent
from . import core
from . import desktop_app_launches
from . import desktop_apps
from . import desktop_helpers
from . import desktop_process
from . import desktop_shell_input_experiments
from . import display_configuration
from . import display_configuration_experiments
from . import display_configuration_fixture_backend
from . import explicit_synchronisation
from . import explorer_location
from . import failure_artifacts
from . import file_chooser_portal
from . import fixture_backend
from . import sshfs
from . import sshfs_authentication
from . import sshfs_recovery
from . import sshfs_experiments
from . import sshfs_fixture_backend
from . import sshfs_fixtures
from . import sshfs_source
from . import focused_desktop
from . import desktop_terminal
from . import desktop_reload
from . import account_broker
from . import account_settings
from . import account_settings_fixture_backend
from . import account_broker_owner
from . import account_install
from . import account_install_owner
from . import account_install_payload
from . import account_install_packages
from . import display_manager_account
from . import display_manager_owner
from . import display_manager_packages
from . import focused_desktop_experiments
from . import focused_desktop_fixture_backend
from . import focused_mutator
from . import focused_mutator_experiments
from . import focused_mutator_fixture_backend
from . import focused_vkms
from . import focused_vkms_experiments
from . import focused_vkms_fixture_backend
from . import focused_vkms_crc
from . import focused_vkms_fixtures
from . import full_media
from . import full_media_experiments
from . import full_media_fixture_backend
from . import full_media_recording
from . import full_mutator_conversations
from . import full_mutator_shell
from . import mutator_shell_experiments
from . import mutator_shell_fixture_backend
from . import mutator_shell_fixtures
from . import full_protocols
from . import full_terminal
from . import full_capture
from . import full_x11
from . import full_protocols_experiments
from . import full_protocols_fixture_backend
from . import full_protocols_fixtures
from . import full_reload
from . import full_reload_experiments
from . import full_reload_fixture_backend
from . import full_reload_fixtures
from . import full_shell_input
from . import full_shell_input_experiments
from . import full_shell_input_fixture_backend
from . import full_shell_input_source
from . import full_shutdown
from . import full_shutdown_experiments
from . import full_shutdown_fixture_backend
from . import full_shutdown_observations
from . import guest
from . import guest_preflight
from . import guest_facts
from . import guest_recipe_common
from . import guest_preflight_fixture_backend
from . import installed_invocation
from . import interactive
from . import interactive_exchange
from . import journal
from . import autostart
from . import autostart_fixture_backend
from . import autostart_fixtures
from . import keyboard
from . import keyboard_leds
from . import keyboard_leds_fixture_backend
from . import keyboard_leds_probe_qualification
from . import launch
from . import media
from . import mutator_chat
from . import mutator_conversations_experiments
from . import mutator_conversations_fixture_backend
from . import mutator_conversations_fixtures
from . import mutator_pointer
from . import mutator_process
from . import mutator_selection
from . import mutator_selection_experiments
from . import mutator_selection_fixture_backend
from . import mutator_session
from . import mutator_ui
from . import network_shares
from . import network_shares_experiments
from . import network_shares_fixture_backend
from . import network_shares_oracles
from . import network_shares_probe
from . import network_shares_product
from . import network_shares_servers
from . import network_attribution
from . import network_configuration
from . import network_configuration_fixture_backend
from . import optional_providers
from . import output_pointer_grid
from . import pam_unlock
from . import pam_unlock_fixture_backend
from . import pam_unlock_fixtures
from . import unlock_prompt
from . import power
from . import power_experiments, power_fixture_backend, power_source
from . import pointer
from . import performance_record
from . import polkit_services
from . import portals
from . import printing
from . import printing_fixture_backend
from . import printing_probe
from . import printing_sources
from . import process_retirement
from . import protocol_clients
from . import provisioning
from . import reload_refusal
from . import reload_observation
from . import removable_media
from . import removable_diagnostics
from . import resumed_conversation
from . import removable_experiments, removable_fixture_backend, removable_files, removable_source
from . import transfer_devices, transfer_emulator, transfer_experiments, transfer_fixture_backend
from . import transfer_files, transfer_observations, transfer_probe, transfer_source
from . import screenshots
from . import session_devices
from . import session_logout
from . import session_shutdown
from . import shell_session
from . import shell_window
from . import shortcut_experiments
from . import shortcut_fixture_backend
from . import shortcut_source
from . import slot_locking
from . import terminal
from . import terminal_bus_lifetime
from . import touch_input
from . import visual
from . import vm_config
from . import wayland
from . import wayland_presentation
from . import window_control
from . import window_control_experiments
from . import window_control_fixture_backend
from . import window_control_checkpoint
from . import window_control_paste
from . import x_server_refusal
from . import takeover_latency
from . import xwayland
from .scenario_resources import ScenarioResources
from .scenario_graph import (
    VmArtifact,
    VmCase,
    VmCheck,
    VmCaseKind,
    VmCleanup,
    VmFixture,
    VmRepetition,
    VmScenarioGraph,
    VmSideEffect,
)


# Keep modules whose helpers light_observer.observe_scenario_phases wraps explicit for causal traces
# and recorded spans; observer, runner, config, and graph modules sit outside the scan.
PROFILED_MODULES = (
    sshfs_recovery_fixture_methods,
    protocol_spawner_fixture_methods,
    protocol_x11_fixture_methods,
    protocol_scene_fixture_methods,
    desktop_reload_fixture_methods,
    desktop_account_fixture_methods,
    network_shares_native_import,
    sshfs_recovery,
    sshfs_authentication,
    sshfs_setup,
    protocol_x11_experiments,
    protocol_capture_experiments,
    protocol_scene_experiments,
    protocol_terminal_experiments,
    full_x11,
    full_capture,
    full_terminal,
    desktop_reload_experiments,
    desktop_accounts_experiments,
    desktop_terminal_experiments,
    desktop_services_experiments,
    desktop_shell_experiments,
    desktop_reload,
    desktop_terminal,
    application_focus,
    activation,
    application_notifications,
    appearance,
    gpu_scene,
    gpu_scene_experiments,
    gpu_scene_fixture_backend,
    appearance_experiments,
    appearance_fixture_backend,
    appearance_sources,
    application_shortcuts,
    audio_source,
    bar_clock,
    capture_portals,
    color_picker,
    clipboard_payload,
    consent,
    core,
    desktop_app_launches,
    desktop_apps,
    desktop_helpers,
    desktop_process,
    desktop_shell_input_experiments,
    display_configuration,
    display_configuration_experiments,
    display_configuration_fixture_backend,
    explicit_synchronisation,
    explorer_location,
    failure_artifacts,
    file_chooser_portal,
    fixture_backend,
    sshfs,
    sshfs_experiments,
    sshfs_fixture_backend,
    sshfs_source,
    focused_desktop,
    account_broker,
    account_settings,
    account_settings_fixture_backend,
    account_broker_owner,
    account_install,
    account_install_owner,
    account_install_payload,
    account_install_packages,
    display_manager_account,
    display_manager_owner,
    display_manager_packages,
    focused_desktop_experiments,
    focused_desktop_fixture_backend,
    focused_mutator,
    focused_mutator_experiments,
    focused_mutator_fixture_backend,
    focused_vkms,
    focused_vkms_experiments,
    focused_vkms_fixture_backend,
    focused_vkms_crc,
    full_media,
    full_media_experiments,
    full_media_fixture_backend,
    full_media_recording,
    full_mutator_conversations,
    full_mutator_shell,
    mutator_shell_experiments,
    mutator_shell_fixture_backend,
    full_protocols,
    full_protocols_experiments,
    full_protocols_fixture_backend,
    full_reload,
    full_reload_experiments,
    full_reload_fixture_backend,
    full_shell_input,
    full_shell_input_experiments,
    full_shell_input_fixture_backend,
    full_shell_input_source,
    full_shutdown,
    full_shutdown_experiments,
    full_shutdown_fixture_backend,
    full_shutdown_observations,
    guest,
    guest_preflight,
    guest_facts,
    guest_recipe_common,
    guest_preflight_fixture_backend,
    installed_invocation,
    interactive,
    interactive_exchange,
    journal,
    autostart,
    autostart_fixture_backend,
    keyboard,
    keyboard_leds,
    keyboard_leds_fixture_backend,
    keyboard_leds_probe_qualification,
    launch,
    media,
    mutator_chat,
    mutator_conversations_experiments,
    mutator_conversations_fixture_backend,
    mutator_pointer,
    mutator_process,
    mutator_selection,
    mutator_selection_experiments,
    mutator_selection_fixture_backend,
    mutator_session,
    mutator_ui,
    network_shares,
    network_shares_experiments,
    network_shares_fixture_backend,
    network_shares_oracles,
    network_shares_probe,
    network_shares_product,
    network_shares_servers,
    network_attribution,
    optional_providers,
    output_pointer_grid,
    pam_unlock,
    pam_unlock_fixture_backend,
    power,
    power_experiments,
    power_fixture_backend,
    power_source,
    pointer,
    performance_record,
    polkit_services,
    portals,
    network_configuration,
    network_configuration_fixture_backend,
    printing,
    printing_fixture_backend,
    printing_probe,
    printing_sources,
    camera_portal,
    camera_fixture_backend,
    camera_sources,
    process_retirement,
    protocol_clients,
    provisioning,
    reload_refusal,
    reload_observation,
    removable_media,
    removable_experiments,
    removable_fixture_backend,
    removable_files,
    removable_diagnostics,
    transfer_devices,
    transfer_emulator,
    transfer_experiments,
    transfer_fixture_backend,
    transfer_files,
    transfer_observations,
    transfer_probe,
    transfer_source,
    resumed_conversation,
    removable_source,
    screenshots,
    session_devices,
    session_logout,
    session_shutdown,
    shell_session,
    shell_window,
    shortcut_experiments,
    shortcut_fixture_backend,
    shortcut_source,
    slot_locking,
    terminal,
    terminal_bus_lifetime,
    touch_input,
    unlock_prompt,
    visual,
    vm_config,
    wayland,
    wayland_presentation,
    window_control,
    window_control_experiments,
    window_control_fixture_backend,
    window_control_checkpoint,
    window_control_paste,
    x_server_refusal,
    takeover_latency,
    xwayland,
)


VM_SCENARIO_GRAPHS = {
    "vkms": VmScenarioGraph(
        "vkms",
        (
            VmCase(
                "rendering",
                focused_vkms.vkms_acceptance_phase,
                resources=ScenarioResources.RENDERING,
                side_effects=(
                    VmSideEffect.SESSION,
                    VmSideEffect.INPUT,
                    VmSideEffect.GUEST_FILES,
                ),
                artifacts=(
                    VmArtifact.FRAMES,
                    VmArtifact.JOURNAL,
                    VmArtifact.OBSERVER_STATE,
                ),
                cleanup=VmCleanup.RUNNER_GUEST_TEARDOWN,
                applications=(),
            ),
        ),
    ),
    "mutator": VmScenarioGraph(
        "mutator",
        (
            VmCase(
                "guest-preflight",
                guest_preflight.graphical_preflight_phase,
                resources=ScenarioResources.GUEST_PREFLIGHT,
                artifacts=(VmArtifact.PROCESS_STATE,),
                cleanup=VmCleanup.RUNNER_GUEST_TEARDOWN,
                applications=(),
            ),
            VmCase(
                "interactive-exchange",
                focused_mutator.mutator_interactive_exchange_phase,
                resources=ScenarioResources.FOCUSED_MUTATOR,
                depends_on=("guest-preflight",),
                side_effects=(
                    VmSideEffect.SESSION,
                    VmSideEffect.INPUT,
                    VmSideEffect.APPLICATIONS,
                    VmSideEffect.GUEST_FILES,
                    VmSideEffect.VT_STATE,
                ),
                artifacts=(
                    VmArtifact.FRAMES,
                    VmArtifact.JOURNAL,
                    VmArtifact.PROCESS_STATE,
                ),
                cleanup=VmCleanup.RUNNER_GUEST_TEARDOWN,
                applications=(
                    "seedterm",
                ),
            ),
            VmCase(
                "transcript-stress",
                focused_mutator.mutator_transcript_stress_phase,
                resources=ScenarioResources.FOCUSED_MUTATOR,
                depends_on=("guest-preflight",),
                side_effects=(
                    VmSideEffect.SESSION,
                    VmSideEffect.INPUT,
                    VmSideEffect.APPLICATIONS,
                    VmSideEffect.GUEST_FILES,
                    VmSideEffect.MUTATOR_CHATS,
                    VmSideEffect.VT_STATE,
                ),
                artifacts=(
                    VmArtifact.PERFORMANCE,
                    VmArtifact.FRAMES,
                    VmArtifact.JOURNAL,
                    VmArtifact.PROCESS_STATE,
                    VmArtifact.TRANSCRIPTS,
                ),
                cleanup=VmCleanup.CASE_THEN_RUNNER_TEARDOWN,
                kind=VmCaseKind.STRESS,
                applications=("file-explorer",),
            ),
            VmCase(
                "selection-drag",
                mutator_selection.mutator_selection_phase,
                resources=ScenarioResources.MUTATOR_SELECTION,
                depends_on=("guest-preflight",),
                side_effects=(
                    VmSideEffect.SESSION,
                    VmSideEffect.INPUT,
                    VmSideEffect.APPLICATIONS,
                    VmSideEffect.GUEST_FILES,
                    VmSideEffect.MUTATOR_CHATS,
                    VmSideEffect.VT_STATE,
                ),
                artifacts=(
                    VmArtifact.PERFORMANCE,
                    VmArtifact.FRAMES,
                    VmArtifact.JOURNAL,
                    VmArtifact.PROCESS_STATE,
                    VmArtifact.TRANSCRIPTS,
                ),
                cleanup=VmCleanup.CASE_THEN_RUNNER_TEARDOWN,
                kind=VmCaseKind.STRESS,
                applications=(),
            ),
            VmCase(
                "lifecycle",
                focused_mutator.mutator_lifecycle_phase,
                resources=ScenarioResources.FOCUSED_MUTATOR,
                depends_on=("guest-preflight",),
                side_effects=(
                    VmSideEffect.SESSION,
                    VmSideEffect.INPUT,
                    VmSideEffect.GUEST_FILES,
                    VmSideEffect.MUTATOR_CHATS,
                    VmSideEffect.APPLICATIONS,
                    VmSideEffect.RELOAD,
                    VmSideEffect.VT_STATE,
                ),
                artifacts=(
                    VmArtifact.FRAMES,
                    VmArtifact.JOURNAL,
                    VmArtifact.PROCESS_STATE,
                    VmArtifact.TRANSCRIPTS,
                    VmArtifact.PERFORMANCE,
                    VmArtifact.OBSERVER_STATE,
                ),
                cleanup=VmCleanup.CASE_THEN_RUNNER_TEARDOWN,
                applications=("file-explorer",),
            ),
            VmCase(
                "window-control",
                window_control.window_control_phase,
                depends_on=("guest-preflight",),
                side_effects=(
                    VmSideEffect.SESSION,
                    VmSideEffect.INPUT,
                    VmSideEffect.APPLICATIONS,
                    VmSideEffect.GUEST_FILES,
                    VmSideEffect.MUTATOR_CHATS,
                    VmSideEffect.VT_STATE,
                ),
                artifacts=(
                    VmArtifact.FRAMES,
                    VmArtifact.JOURNAL,
                    VmArtifact.PROCESS_STATE,
                    VmArtifact.TRANSCRIPTS,
                ),
                cleanup=VmCleanup.RUNNER_GUEST_TEARDOWN,
                # A controlled application asking for a file gets a real File
                # Explorer window handed to its family.
                applications=("calculator", "file-explorer", "seedterm"),
                resources=ScenarioResources.WINDOW_CONTROL,
            ),
            VmCase(
                "window-control-toolkits",
                window_control.window_control_toolkits_phase,
                depends_on=("guest-preflight",),
                side_effects=(
                    VmSideEffect.SESSION,
                    VmSideEffect.INPUT,
                    VmSideEffect.APPLICATIONS,
                    VmSideEffect.GUEST_FILES,
                    VmSideEffect.MUTATOR_CHATS,
                    VmSideEffect.VT_STATE,
                ),
                artifacts=(
                    VmArtifact.FRAMES,
                    VmArtifact.JOURNAL,
                    VmArtifact.PROCESS_STATE,
                    VmArtifact.TRANSCRIPTS,
                ),
                cleanup=VmCleanup.RUNNER_GUEST_TEARDOWN,
                # A controlled application asking for a file gets a real File
                # Explorer window handed to its family.
                applications=("calculator", "file-explorer", "seedterm"),
                resources=ScenarioResources.WINDOW_CONTROL,
            ),
            VmCase(
                "window-control-cancellation",
                window_control.window_control_cancellation_phase,
                depends_on=("guest-preflight",),
                side_effects=(
                    VmSideEffect.SESSION,
                    VmSideEffect.INPUT,
                    VmSideEffect.APPLICATIONS,
                    VmSideEffect.GUEST_FILES,
                    VmSideEffect.MUTATOR_CHATS,
                    VmSideEffect.VT_STATE,
                ),
                artifacts=(
                    VmArtifact.FRAMES,
                    VmArtifact.JOURNAL,
                    VmArtifact.PROCESS_STATE,
                    VmArtifact.TRANSCRIPTS,
                ),
                cleanup=VmCleanup.RUNNER_GUEST_TEARDOWN,
                # A controlled application asking for a file gets a real File
                # Explorer window handed to its family.
                applications=("calculator", "file-explorer", "seedterm"),
                resources=ScenarioResources.WINDOW_CONTROL,
            ),
            VmCase(
                "takeover-latency",
                window_control.takeover_latency_phase,
                depends_on=("guest-preflight",),
                side_effects=(
                    VmSideEffect.SESSION,
                    VmSideEffect.INPUT,
                    VmSideEffect.APPLICATIONS,
                    VmSideEffect.GUEST_FILES,
                    VmSideEffect.MUTATOR_CHATS,
                    VmSideEffect.VT_STATE,
                ),
                kind=VmCaseKind.STRESS,
                artifacts=(
                    VmArtifact.PERFORMANCE,
                    VmArtifact.FRAMES,
                    VmArtifact.JOURNAL,
                    VmArtifact.PROCESS_STATE,
                    VmArtifact.TRANSCRIPTS,
                ),
                cleanup=VmCleanup.RUNNER_GUEST_TEARDOWN,
                applications=("calculator", "seedterm"),
                resources=ScenarioResources.WINDOW_CONTROL,
            ),
        ),
    ),
    "desktop": VmScenarioGraph(
        "desktop",
        (
            VmCase(
                "guest-preflight",
                guest_preflight.graphical_preflight_phase,
                resources=ScenarioResources.GUEST_PREFLIGHT,
                artifacts=(VmArtifact.PROCESS_STATE,),
                cleanup=VmCleanup.RUNNER_GUEST_TEARDOWN,
                applications=(),
                graphics_outputs=(1, 2),
            ),
            VmCase(
                "autostart",
                autostart.autostart_phase,
                resources=ScenarioResources.AUTOSTART,
                depends_on=("guest-preflight",),
                side_effects=(VmSideEffect.SESSION,
                              VmSideEffect.APPLICATIONS, VmSideEffect.GUEST_FILES,
                              VmSideEffect.VT_STATE),
                artifacts=(VmArtifact.FRAMES, VmArtifact.JOURNAL, VmArtifact.PROCESS_STATE,
                           VmArtifact.OBSERVER_STATE),
                cleanup=VmCleanup.CASE_THEN_RUNNER_TEARDOWN,
                applications=(),
            ),
            VmCase(
                "transfer-devices",
                transfer_devices.transfer_devices_phase,
                resources=ScenarioResources.TRANSFER_DEVICES,
                depends_on=("guest-preflight",),
                side_effects=(VmSideEffect.SESSION, VmSideEffect.INPUT, VmSideEffect.APPLICATIONS,
                              VmSideEffect.GUEST_FILES, VmSideEffect.MEDIA, VmSideEffect.VT_STATE,
                              VmSideEffect.RELOAD),
                artifacts=(VmArtifact.FRAMES, VmArtifact.JOURNAL, VmArtifact.PROCESS_STATE,
                           VmArtifact.OBSERVER_STATE),
                cleanup=VmCleanup.CASE_THEN_RUNNER_TEARDOWN,
                applications=("file-explorer", "seedterm"),
            ),
            # Must run before sshfs: both drive File Explorer, and removable-media attaches/removes
            # an emulated USB disk requiring a session with no leftover File Explorer window.
            VmCase(
                "removable-media",
                removable_media.removable_media_phase,
                resources=ScenarioResources.REMOVABLE_MEDIA,
                depends_on=("guest-preflight",),
                side_effects=(
                    VmSideEffect.SESSION,
                    VmSideEffect.INPUT,
                    VmSideEffect.APPLICATIONS,
                    VmSideEffect.GUEST_FILES,
                    VmSideEffect.MEDIA,
                    VmSideEffect.VT_STATE,
                ),
                artifacts=(VmArtifact.FRAMES, VmArtifact.JOURNAL),
                cleanup=VmCleanup.CASE_THEN_RUNNER_TEARDOWN,
                applications=("file-explorer",),
            ),
            VmCase(
                "network-shares",
                network_shares.network_shares_phase,
                resources=ScenarioResources.NETWORK_SHARES,
                depends_on=("guest-preflight",),
                side_effects=(VmSideEffect.SESSION, VmSideEffect.INPUT, VmSideEffect.APPLICATIONS,
                              VmSideEffect.GUEST_FILES, VmSideEffect.VT_STATE),
                artifacts=(VmArtifact.FRAMES, VmArtifact.JOURNAL),
                cleanup=VmCleanup.CASE_THEN_RUNNER_TEARDOWN,
                applications=("file-explorer", "seedterm"),
            ),
            VmCase(
                "sshfs",
                sshfs.sshfs_phase,
                resources=ScenarioResources.SSHFS,
                depends_on=("guest-preflight",),
                side_effects=(VmSideEffect.SESSION, VmSideEffect.INPUT, VmSideEffect.APPLICATIONS, VmSideEffect.GUEST_FILES, VmSideEffect.VT_STATE, VmSideEffect.PORTALS),
                artifacts=(VmArtifact.FRAMES, VmArtifact.JOURNAL),
                cleanup=VmCleanup.CASE_THEN_RUNNER_TEARDOWN,
                applications=(
                    "file-explorer",
                    "notepad",
                    "seedterm",
                ),
            ),
            VmCase(
                "sshfs-recovery", sshfs_recovery.sshfs_recovery_phase,
                resources=ScenarioResources.SSHFS,
                depends_on=("guest-preflight",),
                side_effects=(VmSideEffect.SESSION, VmSideEffect.INPUT, VmSideEffect.APPLICATIONS,
                              VmSideEffect.GUEST_FILES, VmSideEffect.VT_STATE),
                artifacts=(VmArtifact.FRAMES, VmArtifact.JOURNAL),
                cleanup=VmCleanup.CASE_THEN_RUNNER_TEARDOWN,
                applications=("file-explorer", "seedterm"),
            ),
            VmCase(
                "sshfs-authentication",
                sshfs_authentication.sshfs_authentication_phase,
                resources=ScenarioResources.SSHFS,
                depends_on=("guest-preflight",),
                side_effects=(VmSideEffect.SESSION, VmSideEffect.INPUT, VmSideEffect.APPLICATIONS, VmSideEffect.GUEST_FILES, VmSideEffect.VT_STATE, VmSideEffect.PORTALS),
                artifacts=(VmArtifact.FRAMES, VmArtifact.JOURNAL),
                cleanup=VmCleanup.CASE_THEN_RUNNER_TEARDOWN,
                applications=(
                    "file-explorer",
                    "seedterm",
                ),
            ),
            VmCase(
                "power",
                power.power_phase,
                resources=ScenarioResources.POWER,
                depends_on=("guest-preflight",),
                side_effects=(
                    VmSideEffect.SESSION,
                    VmSideEffect.INPUT,
                    VmSideEffect.APPLICATIONS,
                    VmSideEffect.GUEST_FILES,
                    VmSideEffect.PORTALS,
                    VmSideEffect.POWER_STATE,
                ),
                artifacts=(
                    VmArtifact.FRAMES,
                    VmArtifact.JOURNAL,
                    VmArtifact.PROCESS_STATE,
                    VmArtifact.OBSERVER_STATE,
                ),
                cleanup=VmCleanup.CASE_THEN_RUNNER_TEARDOWN,
                applications=("seedterm",),
            ),
            # The launched session with its shell drawn, and nothing else:
            # every case that needs only a running desktop depends on this
            # rather than on the pointer checks in `shell-input`.
            VmCase(
                "session-ready",
                focused_desktop.desktop_session_ready_phase,
                resources=ScenarioResources.FOCUSED_DESKTOP,
                depends_on=("guest-preflight",),
                side_effects=(
                    VmSideEffect.SESSION,
                    VmSideEffect.APPLICATIONS,
                    VmSideEffect.GUEST_FILES,
                    VmSideEffect.VT_STATE,
                ),
                artifacts=(VmArtifact.FRAMES, VmArtifact.JOURNAL),
                cleanup=VmCleanup.RUNNER_GUEST_TEARDOWN,
                applications=(),
                graphics_outputs=(1, 2),
            ),
            VmCase(
                "shell-input",
                focused_desktop.desktop_shell_and_input_phase,
                resources=ScenarioResources.FOCUSED_DESKTOP,
                depends_on=("session-ready",),
                side_effects=(VmSideEffect.INPUT,),
                artifacts=(VmArtifact.FRAMES, VmArtifact.JOURNAL),
                cleanup=VmCleanup.RUNNER_GUEST_TEARDOWN,
                applications=(),
            ),
            VmCase(
                "appearance",
                appearance.appearance_phase,
                resources=ScenarioResources.APPEARANCE,
                depends_on=("session-ready",),
                side_effects=(VmSideEffect.INPUT, VmSideEffect.GUEST_FILES,
                              VmSideEffect.APPLICATIONS, VmSideEffect.PORTALS, VmSideEffect.RELOAD,
                              VmSideEffect.SESSION),
                artifacts=(VmArtifact.FRAMES, VmArtifact.JOURNAL,
                           VmArtifact.OBSERVER_STATE, VmArtifact.PROCESS_STATE),
                cleanup=VmCleanup.CASE_THEN_RUNNER_TEARDOWN,
                applications=(
                    "seedterm",
                    "settings",
                ),
                graphics_outputs=(2,),
            ),
            VmCase(
                "gpu-scene",
                gpu_scene.gpu_scene_phase,
                resources=ScenarioResources.GPU_SCENE,
                depends_on=("session-ready",),
                side_effects=(VmSideEffect.INPUT, VmSideEffect.GUEST_FILES,
                              VmSideEffect.APPLICATIONS, VmSideEffect.RELOAD, VmSideEffect.SESSION,
                              VmSideEffect.MEDIA),
                artifacts=(VmArtifact.FRAMES, VmArtifact.JOURNAL, VmArtifact.PROCESS_STATE),
                cleanup=VmCleanup.CASE_THEN_RUNNER_TEARDOWN,
                applications=("seedterm",),
            ),
            VmCase(
                "application-shortcuts",
                application_shortcuts.application_shortcuts_phase,
                resources=ScenarioResources.SHORTCUTS,
                depends_on=("session-ready",),
                side_effects=(VmSideEffect.SESSION, VmSideEffect.VT_STATE, VmSideEffect.INPUT, VmSideEffect.APPLICATIONS, VmSideEffect.GUEST_FILES, VmSideEffect.PORTALS),
                artifacts=(VmArtifact.FRAMES, VmArtifact.JOURNAL, VmArtifact.OBSERVER_STATE),
                cleanup=VmCleanup.RUNNER_GUEST_TEARDOWN,
                applications=("seedterm", "settings"),
            ),
            VmCase(
                "pam-unlock",
                pam_unlock.pam_helper_boundary_phase,
                resources=ScenarioResources.PAM_UNLOCK,
                depends_on=("session-ready",),
                side_effects=(VmSideEffect.GUEST_FILES, VmSideEffect.INPUT, VmSideEffect.SESSION),
                artifacts=(VmArtifact.PROCESS_STATE, VmArtifact.FRAMES, VmArtifact.JOURNAL),
                cleanup=VmCleanup.RUNNER_GUEST_TEARDOWN,
                applications=(),
                graphics_outputs=(1,),
            ),
            VmCase(
                "services",
                focused_desktop.desktop_services_phase,
                resources=ScenarioResources.FOCUSED_DESKTOP,
                depends_on=("session-ready",),
                side_effects=(
                    VmSideEffect.SESSION,
                    VmSideEffect.INPUT,
                    VmSideEffect.APPLICATIONS,
                    VmSideEffect.GUEST_FILES,
                ),
                artifacts=(
                    VmArtifact.FRAMES,
                    VmArtifact.JOURNAL,
                    VmArtifact.PROCESS_STATE,
                ),
                cleanup=VmCleanup.RUNNER_GUEST_TEARDOWN,
                applications=(
                    # The standard file question is put in a File Explorer
                    # window, so the public portal checks here need the real
                    # app rather than the stand-in.
                    "file-explorer",
                    "gpu-canary",
                    "seedterm",
                ),
            ),
            VmCase(
                "camera-portal",
                camera_portal.camera_portal_phase,
                resources=ScenarioResources.CAMERA_PORTAL,
                depends_on=("session-ready",),
                side_effects=(VmSideEffect.APPLICATIONS, VmSideEffect.PORTALS, VmSideEffect.INPUT,
                              VmSideEffect.GUEST_FILES, VmSideEffect.MEDIA),
                artifacts=(VmArtifact.JOURNAL, VmArtifact.PROCESS_STATE, VmArtifact.MEDIA),
                cleanup=VmCleanup.CASE_THEN_RUNNER_TEARDOWN,
                applications=("seedterm", "settings"),
            ),
            VmCase(
                "network-configuration",
                network_configuration.network_configuration_phase,
                resources=ScenarioResources.NETWORK_CONFIGURATION,
                depends_on=("session-ready",),
                side_effects=(VmSideEffect.APPLICATIONS, VmSideEffect.INPUT, VmSideEffect.GUEST_FILES),
                artifacts=(VmArtifact.FRAMES, VmArtifact.JOURNAL, VmArtifact.PROCESS_STATE),
                cleanup=VmCleanup.CASE_THEN_RUNNER_TEARDOWN,
                applications=("settings",),
            ),
            VmCase(
                "printing",
                printing.printing_phase,
                checks=(VmCheck("receiver-page-sequence", printing_probe.require_receiver_page_sequence),
                        VmCheck("receiver-exact-colour", printing_probe.require_receiver_exact_colour)),
                resources=ScenarioResources.PRINTING,
                depends_on=("session-ready",),
                side_effects=(VmSideEffect.APPLICATIONS, VmSideEffect.PORTALS, VmSideEffect.INPUT, VmSideEffect.GUEST_FILES),
                artifacts=(VmArtifact.FRAMES, VmArtifact.JOURNAL, VmArtifact.PROCESS_STATE),
                cleanup=VmCleanup.CASE_THEN_RUNNER_TEARDOWN,
                applications=("seedterm", "settings"),
            ),
            VmCase(
                "account-settings",
                account_settings.account_settings_phase,
                resources=ScenarioResources.ACCOUNT_SETTINGS,
                depends_on=("session-ready",),
                side_effects=(VmSideEffect.APPLICATIONS, VmSideEffect.INPUT, VmSideEffect.GUEST_FILES),
                artifacts=(VmArtifact.JOURNAL, VmArtifact.PROCESS_STATE, VmArtifact.OBSERVER_STATE),
                cleanup=VmCleanup.CASE_THEN_RUNNER_TEARDOWN,
                applications=("file-explorer", "settings"),
            ),
            VmCase(
                "terminal-ready", desktop_terminal.desktop_terminal_ready_phase,
                resources=ScenarioResources.FOCUSED_DESKTOP,
                depends_on=("session-ready",),
                provides=(
                    VmFixture.DESKTOP_UID,
                    VmFixture.DESKTOP_TERMINAL_BUS,
                    VmFixture.DESKTOP_TERMINAL_CONTINUITY,
                ),
                side_effects=(VmSideEffect.INPUT, VmSideEffect.APPLICATIONS, VmSideEffect.GUEST_FILES),
                artifacts=(VmArtifact.JOURNAL, VmArtifact.PROCESS_STATE),
                cleanup=VmCleanup.RUNNER_GUEST_TEARDOWN,
                applications=("seedterm",),
            ),
            VmCase(
                "reload",
                desktop_reload.desktop_reload_phase,
                resources=ScenarioResources.FOCUSED_DESKTOP,
                depends_on=("terminal-ready",),
                requires=(
                    VmFixture.DESKTOP_UID,
                    VmFixture.DESKTOP_TERMINAL_BUS,
                    VmFixture.DESKTOP_TERMINAL_CONTINUITY,
                ),
                side_effects=(
                    VmSideEffect.APPLICATIONS,
                    VmSideEffect.PORTALS,
                    VmSideEffect.MEDIA,
                    VmSideEffect.RELOAD,
                ),
                artifacts=(
                    VmArtifact.FRAMES,
                    VmArtifact.JOURNAL,
                    VmArtifact.OBSERVER_STATE,
                    VmArtifact.PROCESS_STATE,
                    VmArtifact.MEDIA,
                ),
                cleanup=VmCleanup.RUNNER_GUEST_TEARDOWN,
                applications=("file-explorer", "seedterm"),
            ),
            VmCase(
                "cleanup",
                desktop_reload.desktop_cleanup_phase,
                resources=ScenarioResources.FOCUSED_DESKTOP,
                depends_on=("reload",),
                requires=(VmFixture.DESKTOP_TERMINAL_CONTINUITY,),
                side_effects=(
                    VmSideEffect.SESSION,
                    VmSideEffect.APPLICATIONS,
                    VmSideEffect.PORTALS,
                    VmSideEffect.POWER_STATE,
                ),
                artifacts=(
                    VmArtifact.JOURNAL,
                    VmArtifact.PROCESS_STATE,
                    VmArtifact.PERFORMANCE,
                ),
                cleanup=VmCleanup.CASE_THEN_RUNNER_TEARDOWN,
                applications=("seedterm",),
            ),
            VmCase(
                "account-install", account_install.account_install_phase,
                resources=ScenarioResources.DESKTOP_ACCOUNT,
                depends_on=("guest-preflight",),
                side_effects=(VmSideEffect.SESSION, VmSideEffect.APPLICATIONS,
                    VmSideEffect.POWER_STATE, VmSideEffect.GUEST_FILES),
                artifacts=(VmArtifact.JOURNAL, VmArtifact.PROCESS_STATE),
                cleanup=VmCleanup.CASE_THEN_RUNNER_TEARDOWN,
                applications=("seedterm",),
            ),
            VmCase(
                "account-broker", account_broker.account_broker_phase,
                resources=ScenarioResources.DESKTOP_ACCOUNT,
                depends_on=("guest-preflight",),
                side_effects=(VmSideEffect.SESSION, VmSideEffect.APPLICATIONS,
                    VmSideEffect.POWER_STATE, VmSideEffect.GUEST_FILES, VmSideEffect.INPUT),
                artifacts=(VmArtifact.JOURNAL, VmArtifact.PROCESS_STATE, VmArtifact.FRAMES),
                cleanup=VmCleanup.CASE_THEN_RUNNER_TEARDOWN,
                applications=("seedterm",),
            ),
            VmCase(
                "display-manager-account", display_manager_account.display_manager_account_phase,
                resources=ScenarioResources.DESKTOP_ACCOUNT,
                depends_on=("guest-preflight",),
                side_effects=(VmSideEffect.SESSION, VmSideEffect.APPLICATIONS,
                    VmSideEffect.POWER_STATE, VmSideEffect.GUEST_FILES, VmSideEffect.INPUT),
                artifacts=(VmArtifact.JOURNAL, VmArtifact.PROCESS_STATE, VmArtifact.FRAMES),
                cleanup=VmCleanup.CASE_THEN_RUNNER_TEARDOWN,
                applications=(),
            ),
        ),
    ),
    "full": VmScenarioGraph(
        "full",
        (
            VmCase(
                "guest-preflight",
                guest_preflight.graphical_preflight_phase,
                resources=ScenarioResources.GUEST_PREFLIGHT,
                artifacts=(VmArtifact.PROCESS_STATE,),
                cleanup=VmCleanup.RUNNER_GUEST_TEARDOWN,
                applications=(),
            ),
            VmCase(
                "keyboard-leds",
                keyboard_leds.keyboard_leds_phase,
                resources=ScenarioResources.KEYBOARD_LEDS,
                depends_on=("guest-preflight",),
                side_effects=(VmSideEffect.SESSION, VmSideEffect.INPUT, VmSideEffect.VT_STATE),
                artifacts=(VmArtifact.JOURNAL, VmArtifact.OBSERVER_STATE),
                cleanup=VmCleanup.CASE_THEN_RUNNER_TEARDOWN,
                applications=(),
            ),
            VmCase(
                "display-configuration",
                display_configuration.display_configuration_phase,
                resources=ScenarioResources.DISPLAY_CONFIGURATION,
                depends_on=("guest-preflight",),
                side_effects=(
                    VmSideEffect.SESSION,
                    VmSideEffect.INPUT,
                    VmSideEffect.APPLICATIONS,
                    VmSideEffect.GUEST_FILES,
                    VmSideEffect.RELOAD,
                ),
                artifacts=(VmArtifact.FRAMES, VmArtifact.JOURNAL, VmArtifact.PROCESS_STATE),
                cleanup=VmCleanup.CASE_THEN_RUNNER_TEARDOWN,
                applications=("seedterm",),
                graphics_outputs=(2,),
            ),
            # It stops the guest's own graphical session and starts it again,
            # so it runs before anything launches the desktop, and nothing
            # depends on it.
            VmCase(
                "console-refusal",
                full_shell_input.full_console_refusal_phase,
                resources=ScenarioResources.SHELL_INPUT,
                depends_on=("guest-preflight",),
                side_effects=(
                    VmSideEffect.SESSION,
                    VmSideEffect.GUEST_FILES,
                    VmSideEffect.VT_STATE,
                ),
                artifacts=(
                    VmArtifact.FRAMES,
                    VmArtifact.JOURNAL,
                    VmArtifact.PROCESS_STATE,
                ),
                cleanup=VmCleanup.RUNNER_GUEST_TEARDOWN,
                applications=(),
            ),
            # The launched, scanned-out session and nothing else: every case
            # that needs only a running desktop depends on this rather than on
            # the shell's own checks in `shell-input`.
            VmCase(
                "session-ready",
                full_shell_input.full_session_ready_phase,
                resources=ScenarioResources.SHELL_INPUT,
                depends_on=("guest-preflight",),
                provides=(
                    VmFixture.FULL_DARK,
                    VmFixture.FULL_FRAME,
                    VmFixture.FULL_LIFECYCLE_LOG,
                    VmFixture.FULL_NORMAL_APPLICATIONS,
                    VmFixture.FULL_NORMAL_CATALOG,
                    VmFixture.FULL_OUTPUTS,
                    VmFixture.FULL_POINTER_BOUNDS,
                ),
                side_effects=(
                    VmSideEffect.SESSION,
                    VmSideEffect.INPUT,
                    VmSideEffect.APPLICATIONS,
                    VmSideEffect.GUEST_FILES,
                    VmSideEffect.VT_STATE,
                ),
                artifacts=(
                    VmArtifact.FRAMES,
                    VmArtifact.JOURNAL,
                    VmArtifact.PROCESS_STATE,
                ),
                cleanup=VmCleanup.RUNNER_GUEST_TEARDOWN,
                applications=(),
                graphics_outputs=(2,),
            ),
            VmCase(
                "shell-input",
                full_shell_input.full_shell_and_input_phase,
                resources=ScenarioResources.SHELL_INPUT,
                depends_on=("session-ready",),
                requires=(
                    VmFixture.FULL_OUTPUTS,
                    VmFixture.FULL_POINTER_BOUNDS,
                ),
                # Its captures are copied into the session's clipboard.
                side_effects=(
                    VmSideEffect.SESSION,
                    VmSideEffect.INPUT,
                ),
                artifacts=(
                    VmArtifact.FRAMES,
                    VmArtifact.JOURNAL,
                    VmArtifact.PROCESS_STATE,
                ),
                cleanup=VmCleanup.RUNNER_GUEST_TEARDOWN,
                applications=(),
                graphics_outputs=(2,),
            ),
            VmCase(
                "terminal",
                full_terminal.full_terminal_phase,
                resources=ScenarioResources.PROTOCOLS,
                depends_on=("session-ready",),
                requires=(VmFixture.FULL_DARK,),
                provides=(
                    VmFixture.FULL_TERMINAL_MAPPED,
                    VmFixture.FULL_TYPED,
                    VmFixture.FULL_TERMINAL_CONTINUITY,
                ),
                side_effects=(
                    VmSideEffect.INPUT,
                    VmSideEffect.APPLICATIONS,
                    VmSideEffect.GUEST_FILES,
                ),
                artifacts=(
                    VmArtifact.FRAMES,
                    VmArtifact.JOURNAL,
                    VmArtifact.OBSERVER_STATE,
                ),
                cleanup=VmCleanup.RUNNER_GUEST_TEARDOWN,
                applications=("seedterm",),
            ),
            # Leaf case running in its own guest beside post-terminal cases; its touch and
            # pointer-hold probes need an empty desktop, so it launches its terminal afterward.
            VmCase(
                "protocols",
                full_protocols.full_protocol_phase,
                resources=ScenarioResources.PROTOCOLS,
                depends_on=("session-ready",),
                requires=(VmFixture.FULL_DARK,),
                side_effects=(
                    VmSideEffect.INPUT,
                    VmSideEffect.APPLICATIONS,
                    VmSideEffect.GUEST_FILES,
                    VmSideEffect.PORTALS,
                ),
                artifacts=(
                    VmArtifact.FRAMES,
                    VmArtifact.JOURNAL,
                    VmArtifact.OBSERVER_STATE,
                ),
                cleanup=VmCleanup.RUNNER_GUEST_TEARDOWN,
                applications=("seedterm", "task-manager"),
                graphics_outputs=(2,),
            ),
            VmCase(
                "protocols-capture", full_capture.full_capture_phase,
                resources=ScenarioResources.PROTOCOLS,
                depends_on=("session-ready",),
                requires=(VmFixture.FULL_DARK,),
                side_effects=(VmSideEffect.INPUT, VmSideEffect.APPLICATIONS,
                              VmSideEffect.GUEST_FILES, VmSideEffect.PORTALS),
                artifacts=(VmArtifact.FRAMES, VmArtifact.JOURNAL, VmArtifact.OBSERVER_STATE),
                cleanup=VmCleanup.RUNNER_GUEST_TEARDOWN,
                applications=("seedterm",),
            ),
            VmCase(
                "protocols-x11", full_x11.full_x11_phase,
                resources=ScenarioResources.PROTOCOLS,
                depends_on=("session-ready",),
                requires=(VmFixture.FULL_DARK,),
                side_effects=(VmSideEffect.INPUT, VmSideEffect.APPLICATIONS,
                              VmSideEffect.GUEST_FILES, VmSideEffect.PORTALS),
                artifacts=(VmArtifact.FRAMES, VmArtifact.JOURNAL, VmArtifact.OBSERVER_STATE),
                cleanup=VmCleanup.RUNNER_GUEST_TEARDOWN,
                applications=("seedterm",),
            ),
            VmCase(
                "media-hardware",
                full_media.full_media_and_hardware_phase,
                depends_on=("terminal",),
                resources=ScenarioResources.MEDIA_HARDWARE,
                requires=(VmFixture.FULL_TERMINAL_CONTINUITY,),
                side_effects=(
                    VmSideEffect.INPUT,
                    VmSideEffect.PORTALS,
                    VmSideEffect.MEDIA,
                ),
                artifacts=(
                    VmArtifact.FRAMES,
                    VmArtifact.JOURNAL,
                    VmArtifact.OBSERVER_STATE,
                    VmArtifact.MEDIA,
                ),
                cleanup=VmCleanup.RUNNER_GUEST_TEARDOWN,
                applications=(),
                graphics_outputs=(2,),
            ),
            VmCase(
                "reload-vt",
                full_reload.full_reload_and_vt_phase,
                resources=ScenarioResources.RELOAD_VT,
                depends_on=("media-hardware",),
                requires=(
                    VmFixture.FULL_FRAME,
                    VmFixture.FULL_LIFECYCLE_LOG,
                    VmFixture.FULL_NORMAL_APPLICATIONS,
                    VmFixture.FULL_NORMAL_CATALOG,
                    VmFixture.FULL_TYPED,
                    VmFixture.FULL_TERMINAL_CONTINUITY,
                ),
                side_effects=(
                    VmSideEffect.APPLICATIONS,
                    VmSideEffect.RELOAD,
                    VmSideEffect.VT_STATE,
                ),
                artifacts=(
                    VmArtifact.FRAMES,
                    VmArtifact.JOURNAL,
                    VmArtifact.PROCESS_STATE,
                ),
                cleanup=VmCleanup.RUNNER_GUEST_TEARDOWN,
                applications=(),
            ),
            VmCase(
                "mutator-shell",
                full_mutator_shell.full_mutator_shell_phase,
                resources=ScenarioResources.MUTATOR_SHELL,
                # The bar-clock frame is the shell's own check; the rest of
                # what it requires comes through the terminal.
                depends_on=("shell-input", "terminal"),
                requires=(
                    VmFixture.FULL_FRAME,
                    VmFixture.FULL_OUTPUTS,
                    VmFixture.FULL_POINTER_BOUNDS,
                    VmFixture.FULL_TERMINAL_MAPPED,
                ),
                provides=(
                    VmFixture.FULL_CRASH_INCIDENT_ID,
                    VmFixture.FULL_MUTATOR_EMPTY,
                    VmFixture.FULL_MUTATOR_GUARDIAN_PID,
                    VmFixture.FULL_MUTATOR_INITIAL,
                    VmFixture.FULL_MUTATOR_LOG,
                    VmFixture.FULL_MUTATOR_PID,
                ),
                side_effects=(
                    VmSideEffect.INPUT,
                    VmSideEffect.APPLICATIONS,
                    VmSideEffect.GUEST_FILES,
                    VmSideEffect.MUTATOR_CHATS,
                ),
                artifacts=(
                    VmArtifact.FRAMES,
                    VmArtifact.JOURNAL,
                    VmArtifact.PROCESS_STATE,
                    VmArtifact.TRANSCRIPTS,
                ),
                cleanup=VmCleanup.RUNNER_GUEST_TEARDOWN,
                applications=("file-explorer", "seedterm"),
            ),
            VmCase(
                "mutator-conversations",
                full_mutator_conversations.full_mutator_conversation_phase,
                resources=ScenarioResources.MUTATOR_CONVERSATIONS,
                depends_on=("mutator-shell",),
                requires=(
                    VmFixture.FULL_CRASH_INCIDENT_ID,
                    VmFixture.FULL_MUTATOR_GUARDIAN_PID,
                    VmFixture.FULL_MUTATOR_INITIAL,
                    VmFixture.FULL_MUTATOR_LOG,
                ),
                provides=(
                    VmFixture.FULL_CLAUDE_IDENTITY,
                    VmFixture.FULL_CODEX_IDENTITY,
                    VmFixture.FULL_STREAM_LOG_AFTER_CONVERSATIONS,
                    VmFixture.FULL_MUTATOR_CONVERSATION_EVIDENCE,
                ),
                side_effects=(
                    VmSideEffect.INPUT,
                    VmSideEffect.APPLICATIONS,
                    VmSideEffect.GUEST_FILES,
                    VmSideEffect.MUTATOR_CHATS,
                ),
                artifacts=(
                    VmArtifact.FRAMES,
                    VmArtifact.JOURNAL,
                    VmArtifact.PROCESS_STATE,
                    VmArtifact.TRANSCRIPTS,
                ),
                cleanup=VmCleanup.RUNNER_GUEST_TEARDOWN,
                applications=(),
            ),
            VmCase(
                "restart-resume",
                full_shutdown.full_restart_resume_phase,
                resources=ScenarioResources.SHUTDOWN,
                depends_on=("mutator-conversations",),
                requires=(
                    VmFixture.FULL_CLAUDE_IDENTITY,
                    VmFixture.FULL_CODEX_IDENTITY,
                    VmFixture.FULL_STREAM_LOG_AFTER_CONVERSATIONS,
                    VmFixture.FULL_TERMINAL_CONTINUITY,
                    VmFixture.FULL_MUTATOR_CONVERSATION_EVIDENCE,
                ),
                side_effects=(
                    VmSideEffect.SESSION,
                    VmSideEffect.APPLICATIONS,
                    VmSideEffect.MUTATOR_CHATS,
                    VmSideEffect.VT_STATE,
                ),
                artifacts=(
                    VmArtifact.FRAMES,
                    VmArtifact.JOURNAL,
                    VmArtifact.PROCESS_STATE,
                    VmArtifact.TRANSCRIPTS,
                ),
                cleanup=VmCleanup.CASE_THEN_RUNNER_TEARDOWN,
                applications=(
                    "calculator",
                    "file-explorer",
                    "seedterm",
                    "task-manager",
                ),
            ),
            # Fault lifecycle and polite shutdown need only a running desktop (not shell checks,
            # conversations, or each other), so each runs in its own guest beside the session chain.
            VmCase(
                "fault-lifecycle",
                full_shutdown.full_fault_lifecycle_phase,
                resources=ScenarioResources.SHUTDOWN,
                depends_on=("session-ready",),
                side_effects=(
                    VmSideEffect.SESSION,
                    VmSideEffect.GUEST_FILES,
                    VmSideEffect.VT_STATE,
                ),
                artifacts=(
                    VmArtifact.JOURNAL,
                    VmArtifact.PROCESS_STATE,
                ),
                cleanup=VmCleanup.CASE_THEN_RUNNER_TEARDOWN,
                applications=(),
            ),
            VmCase(
                "shutdown",
                full_shutdown.full_shutdown_phase,
                resources=ScenarioResources.SHUTDOWN,
                depends_on=("session-ready",),
                side_effects=(
                    VmSideEffect.SESSION,
                    VmSideEffect.APPLICATIONS,
                    VmSideEffect.MEDIA,
                    VmSideEffect.MUTATOR_CHATS,
                    VmSideEffect.VT_STATE,
                    VmSideEffect.POWER_STATE,
                ),
                artifacts=(
                    VmArtifact.FRAMES,
                    VmArtifact.JOURNAL,
                    VmArtifact.PROCESS_STATE,
                    VmArtifact.TRANSCRIPTS,
                    VmArtifact.MEDIA,
                    VmArtifact.PERFORMANCE,
                ),
                cleanup=VmCleanup.CASE_THEN_RUNNER_TEARDOWN,
                # The polite start shutdown really powers this guest off, and
                # QEMU runs with -no-reboot. Repetitions require its proven
                # exit and restore into a fresh paused QEMU process.
                repetition=VmRepetition.ENDS_THE_MACHINE,
                applications=(
                    "calculator",
                    "file-explorer",
                    "seedterm",
                    "task-manager",
                ),
                graphics_outputs=(2,),
            ),
        ),
    ),
}


# These views are derived from the graph. Execution, observation, selection,
# and consistency checks therefore cannot silently acquire separate phase lists.
SCENARIO_PHASE_REGISTRY = {
    mode: tuple(case.function for case in graph.plan().cases)
    for mode, graph in VM_SCENARIO_GRAPHS.items()
}

_SCENARIO_PHASE_FUNCTIONS = frozenset(
    function
    for functions in SCENARIO_PHASE_REGISTRY.values()
    for function in functions
)
_SCENARIO_HELPER_EXCLUSIONS = frozenset(
    {
        "require",
        "run",
        "ssh_command",
        "validate_vm_arguments",
    }
)


def _derive_scenario_helper_registry():
    helpers = {}
    for module in PROFILED_MODULES:
        for name, function in vars(module).items():
            if (
                not inspect.isfunction(function)
                or function.__module__ != module.__name__
                or function in _SCENARIO_PHASE_FUNCTIONS
                or name in _SCENARIO_HELPER_EXCLUSIONS
            ):
                continue
            previous = helpers.setdefault(name, function)
            if previous is not function:
                raise RuntimeError(
                    f"scenario helper identity {name!r} is declared by two modules"
                )
    return dict(sorted(helpers.items()))


SCENARIO_HELPER_REGISTRY = _derive_scenario_helper_registry()
VERIFIER_REGISTRY = {
    name: function
    for name, function in SCENARIO_HELPER_REGISTRY.items()
    if name.startswith("verify_")
}


PROFILED_VM_VERIFIER_MODE_OWNERSHIP = {
    # Every graphical layer proves its guest has no hidden host-terminal fallback.
    "verify_gnome_terminal_is_absent": ("mutator", "desktop", "full"),
    # Driver decisions whose two hardware outcomes are both part of acceptance.
    "verify_a_render_device_decision_was_recorded": ("vkms", "full"),
    # Decided only against a device the dmabuf offer named, which VKMS never
    # names, so only a layer with a render node has a decision to hold.
    "verify_clients_can_say_when_a_buffer_is_drawn": ("full",),
    # What the privileged startup leaves on the host is proven once, on the
    # cheapest layer that starts a session on a guest at the kernel's defaults.
    "verify_the_session_left_enough_inotify_instances": ("vkms",),
    "verify_the_worktree_path_opens_seeddesk_file_explorer": ("mutator",),
    "verify_the_fault_bundle_opens_its_mutator": ("mutator",),
    # The full occurrence establishes state consumed by reload continuity.
    "verify_the_first_codex_turn_streams_and_completes": ("mutator", "full"),
    # Generation-owned session services belong to the desktop package scenario.
    "verify_session_polkit_authentication": ("desktop",),
    # Stable session-hardware policy belongs to the full graphics scenario.
    "verify_the_desktop_opens_no_hid_device_it_was_not_told_to": ("full",),
    "verify_the_desktop_user_can_open_the_sound_devices": ("full",),
}
