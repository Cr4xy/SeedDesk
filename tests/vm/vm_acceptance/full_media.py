from __future__ import annotations

from .full_media_fixtures import (
    AudioPlayback,
    CheckRecordingPrivacy,
    CheckRecordingQuality,
    CheckRunningRecordingFramed,
    MediaHardwareExperiment,
    ObserveOutputAudio,
    RecordVideoOnly,
    Recording,
)
from .operation_executor import ScenarioContext


def full_media_and_hardware_phase(context: ScenarioContext, terminal_continuity) -> None:
    fixtures, experiments, deadline = context.fixtures, context.experiments, context.deadline
    terminal = context.continuity.window(terminal_continuity, deadline=deadline(30))
    fixtures.bind_terminal(terminal, deadline=deadline(30))
    # Run after clipboard checks and before window arrangement so recordings see the prior desktop
    # state. Start distinguishable mic and system tones first so video-only recording proves
    # available audio stays off by default before opt-in recordings run.
    playback: AudioPlayback = fixtures.start_synthetic_playback(deadline=deadline(90))
    E = MediaHardwareExperiment
    experiments.run(E.OBSERVE_OUTPUT_AUDIO, ObserveOutputAudio(playback), deadline=deadline(150))
    video_only: Recording = experiments.run(E.RECORD_VIDEO_ONLY, RecordVideoOnly(), deadline=deadline(240))
    experiments.run(E.CHECK_RECORDING_QUALITY, CheckRecordingQuality(video_only), deadline=deadline(300))
    experiments.run(E.CHECK_RECORDING_PRIVACY, CheckRecordingPrivacy(), deadline=deadline(240))
    # Straight after it, because it drives the same tool to the same kind of
    # stream and reads what the desktop draws while one runs, which the check
    # above deliberately leaves the screen clear of.
    experiments.run(E.CHECK_RUNNING_RECORDING_FRAMED, CheckRunningRecordingFramed(), deadline=deadline(240))
    fixtures.check_input_followed(deadline=deadline(120))
    fixtures.check_render_device(deadline=deadline(90))
    # Straight after it, because it is the same decision reached in the same
    # place: the device clients are told to draw on is the device their own
    # synchronisation timelines are imported on.
    fixtures.check_buffer_draw(deadline=deadline(90))
    fixtures.open_sound_devices(deadline=deadline(120))
    fixtures.check_no_untold_hid_device(deadline=deadline(90))
    fixtures.check_namespaced_hid_grant(deadline=deadline(90))
    fixtures.check_performance_record(deadline=deadline(150))
    # After it, because it reads the same published snapshot, and the counter it
    # reads only exists once a snapshot has been written.
    fixtures.check_explicit_synchronisation(deadline=deadline(90))
