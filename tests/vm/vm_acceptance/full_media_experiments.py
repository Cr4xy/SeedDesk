from __future__ import annotations

from dataclasses import dataclass

from .full_media_fixtures import (
    CheckRecordingPrivacy,
    CheckRecordingQuality,
    CheckRunningRecordingFramed,
    MediaHardwareExperiment,
    ObserveOutputAudio,
    RecordVideoOnly,
    Recording,
)
from .media import (
    verify_a_recording_becomes_a_playable_file,
    verify_a_running_recording_is_framed_outside_what_it_records,
    verify_guest_output_audio_observation,
    verify_recording_audio_and_quality,
    verify_recording_lock_privacy,
)
from .operation import operation_scope


@dataclass(frozen=True)
class ExperimentBinding:
    parameter_type: type
    handler: object
    settlement: object = None


def bind_media_hardware_experiments(guest, backend):
    def observe_output_audio(parameters, *, deadline):
        backend.require_active()
        with operation_scope(deadline, guest=guest):
            verify_guest_output_audio_observation(guest, backend.audio_source(parameters.playback), deadline)

    def record_video_only(parameters, *, deadline):
        backend.require_active()
        with operation_scope(deadline, guest=guest):
            backend.prepare_recordings(deadline)
            return Recording(verify_a_recording_becomes_a_playable_file(guest, recorder=backend.recordings()))

    def check_recording_quality(parameters, *, deadline):
        backend.require_active()
        with operation_scope(deadline, guest=guest):
            verify_recording_audio_and_quality(guest, parameters.recording.path,
                                               recorder=backend.recordings(),
                                               private_sources=backend.private_source_names())

    def check_recording_privacy(parameters, *, deadline):
        backend.require_active()
        with operation_scope(deadline, guest=guest):
            verify_recording_lock_privacy(guest, recorder=backend.recordings())

    def check_running_recording_framed(parameters, *, deadline):
        backend.require_active()
        with operation_scope(deadline, guest=guest):
            verify_a_running_recording_is_framed_outside_what_it_records(guest, recorder=backend.recordings())
            backend.finish_recordings(deadline)

    return {
        MediaHardwareExperiment.OBSERVE_OUTPUT_AUDIO: ExperimentBinding(ObserveOutputAudio, observe_output_audio),
        MediaHardwareExperiment.RECORD_VIDEO_ONLY: ExperimentBinding(RecordVideoOnly, record_video_only),
        MediaHardwareExperiment.CHECK_RECORDING_QUALITY: ExperimentBinding(
            CheckRecordingQuality, check_recording_quality),
        MediaHardwareExperiment.CHECK_RECORDING_PRIVACY: ExperimentBinding(
            CheckRecordingPrivacy, check_recording_privacy),
        MediaHardwareExperiment.CHECK_RUNNING_RECORDING_FRAMED: ExperimentBinding(
            CheckRunningRecordingFramed, check_running_recording_framed),
    }
