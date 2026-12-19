from __future__ import annotations

from .guest_recipes import selected_guest_recipe

from pathlib import Path
import json
import math
import re
import shlex
import time
from typing import TYPE_CHECKING

if TYPE_CHECKING:
    from .guest import Guest

from .margins import MarginKind, bounded_wait
from .full_media_recording import valid_recording_id
from . import audio_measurement
from .operation import current_deadline, event_seconds, suspend_operation
from .unlock_prompt import begin_unlock
from .guest_recipes import selected_guest_recipe

from .core import (
    detached_guest_process,
    require,
)
from .journal import (
    await_journal_event,
    await_screen_captures,
    journal_event_count,
    journal_events,
    journal_snapshot,
    screen_captures,
    wait_for_journal,
)
from .keyboard import (
    press_key,
    press_print,
    type_text,
)
from .pointer import (
    desktop_point,
    guest_pointer_space,
    hold_left_after_guest_acknowledges,
    move_mouse_relative,
    place_pointer_with_relative_mouse,
    release_left_after_guest_acknowledges,
)
from .screenshots import (
    RECORDING_NOTICE_SECONDS,
    open_snipping_tool,
    press_snipping_key,
    press_snipping_key_before_pointer,
    snip,
)
from .visual import (
    active_desktop_number,
    complete_selection_outline_box,
    ppm_box_color_count,
    ppm_color_count,
    ppm_image,
    ppm_summary,
    selection_outline_box,
    settle_frame,
    solid_color_marks,
)
from .visual_constants import (
    ACTION_OUTCOME_TIMEOUT,
    LOCK_CURTAIN_COLOR,
    MENU_BAR_HEIGHT,
    RECORDING_COLOR,
    RECORDING_FRAME_GAP,
    RECORDING_FRAME_THICKNESS,
    SECOND_DISPLAY_DEVICE,
    WINDOW_TITLE_BAR_HEIGHT,
)
import atomic_file

def copy_one_screen(guest: Guest) -> str:
    """Copy the screen the pointer stands on, and answer how many bytes the
    broker composed for it once the whole desktop is holding that selection.

    A capture is recorded as it is taken and the selection when it is held, so
    it is the second of those that says the copy has reached everything that
    has to be told about it — the X server of the launch being worked in
    included.
    """
    journal = guest.ssh("sudo journalctl -t seeddesk --no-pager -o cat").stdout
    held = journal.count('"event":"clipboard_selection_set"')
    copied = len(screen_captures(journal))
    snip(guest, "screen")
    captured = await_screen_captures(guest, copied + 1)[-1]["bytes"]
    _, offered = wait_for_journal(
        guest,
        journal,
        lambda log: log.count('"event":"clipboard_selection_set"') > held,
        15.0,
    )
    require(
        offered,
        "the screen the broker captured never became the seat's selection",
        "hold the composed capture on the seat, and carry it to the X server of the launch being worked in",
        "journalctl -t seeddesk -o cat | grep clipboard_",
    )
    return captured


def x_clipboard(guest: Guest, display: str, arguments: str) -> tuple[str, str]:
    """Read an X11 display's clipboard, returning stderr too because refused selections, unreachable
    displays, or missing xclip write only to stderr (which never reaches the session journal);
    bounded by timeout so an unresponsive owner cannot hang the layer.
    """
    # The read lasts as long as the operation waiting on it: a fixed 20 s of the
    # guest's own was spent by a loaded guest and decided a read made once.
    seconds = math.ceil(event_seconds(20.0, "an X11 client reading its display's clipboard"))
    read = guest.ssh(
        f"DISPLAY={display} timeout {seconds} xclip -selection clipboard {arguments}",
        check=False,
    )
    return read.stdout.strip(), (
        f"{display} answered exit {read.returncode}, stderr {read.stderr.strip()!r}"
    )


RECORDING_DRAFTS = "/home/seedtest/.local/state/seeddesk/recordings"


def guest_wall_clock(guest: Guest) -> str:
    """The guest's own wall clock, as `find -newermt @SECONDS` reads it."""
    reading = guest.ssh("date +%s.%N").stdout.strip()
    if not re.fullmatch(r"\d+\.\d+", reading):
        raise ValueError(f"the guest clock read {reading!r}")
    return reading


def await_recording_encoding(guest: Guest, since: str) -> None:
    """Wait until the encoder's private scratch output is non-empty and newer than since:
    capture_stream_started only means the broker composes frames, not that the encoder took one
    (under 25-guest 58% I/O wait, a 19s run took 0 frames before Stop abandoned the stream).
    """
    if not re.fullmatch(r"\d+\.\d+", since):
        raise ValueError(f"a recording encoding wait needs a guest clock reading, not {since!r}")
    deadline = current_deadline()
    seconds = deadline.remaining if deadline is not None else ACTION_OUTCOME_TIMEOUT
    interval = 0.25
    condition = (
        f"test -n \"$(find {RECORDING_DRAFTS}/unfinished -mindepth 2 -maxdepth 2 -type f "
        f"-name 'video.mp4' -size +0c -newermt @{since} -print -quit "
        "2>/dev/null)\""
    )
    looks = int(seconds / interval)
    command = condition
    if looks:
        command = (
            f"for _ in $(seq {looks}); do {condition} && exit 0; "
            f"sleep {interval:g}; done; {condition}"
        )
    with bounded_wait(MarginKind.GUEST_PATH, seconds) as margin:
        encoding = guest.ssh(command, check=False).returncode == 0
        margin.matched = encoding
    require(
        encoding,
        "the recording's encoder wrote nothing while the recording ran, so it "
        "would have ended with no video",
        "hand the recorder the stream's frames once it starts reading them",
        f"ls -la {RECORDING_DRAFTS}; journalctl -t seeddesk -o cat | grep capture_stream",
    )


def recording_event_count(guest: Guest, event: str) -> int:
    return len(journal_events(journal_snapshot(guest), event))


def await_recording_started(guest: Guest, before: int, *, recorder=None) -> dict[str, str]:
    records = await_journal_event(guest, "capture_stream_started", before + 1)
    new = records[before:]
    require(
        len(new) == 1
        and new[0].get("application_id") == "screen-recorder"
        and re.fullmatch(r"[0-9a-f]{8}(?:-[0-9a-f]{4}){3}-[0-9a-f]{12}",
                         new[0].get("application_session", "")) is not None
        and valid_recording_id(new[0].get("capture")),
        f"the recording start was not one identified recorder: {new!r}",
        "retain the exact capture admitted by this recording action",
        "journalctl -t seeddesk -o cat | grep capture_stream",
    )
    if recorder is not None:
        recorder.await_encoded(new[0], current_deadline())
    return new[0]


def await_recording_ended(
    guest: Guest, started: dict[str, str], before: int, *, recorder=None
) -> dict[str, str]:
    """Wait for this capture's writer completion using both the baseline and admitted
    application_session to exclude prior events and a replacement broker reusing the capture number;
    Saver and Pulse retirement are checked separately.
    """
    session = started.get("application_session")
    if not session:
        raise ValueError("recording completion requires its admitted broker session")
    def matching(journal):
        return [record for record in journal_events(journal, "capture_stream_ended")[before:]
                if record.get("capture") == started["capture"]
                and record.get("application_id") == started["application_id"]
                and record.get("application_session") == session]

    journal, _ = wait_for_journal(guest, "", lambda value: bool(matching(value)), 45)
    ended = matching(journal)
    require(
        len(ended) == 1 and ended[0].get("outcome") == "completed"
        and int(ended[0].get("frames", 0)) > 0,
        f"capture {started['capture']} did not finish a written stream: {ended!r}",
        "finish the identified capture writer and its recorder before saving",
        "journalctl -t seeddesk -o cat | grep capture_stream",
    )
    if recorder is not None:
        recorder.capture_completed(ended[0], current_deadline())
    return ended[0]


VIDEOS_DIRECTORY = "/home/seedtest/Videos"


def saved_recordings(guest: Guest) -> set[str]:
    return set(
        guest.ssh(f"ls {VIDEOS_DIRECTORY} 2>/dev/null || true").stdout.split()
    )


def recording_save_count(guest: Guest) -> int:
    return journal_event_count(
        journal_snapshot(guest),
        "background_job_ended",
        application_id="recording-saver",
    )


def await_recording_save(guest: Guest, jobs_before: int) -> None:
    jobs = await_journal_event(
        guest, "background_job_ended", jobs_before + 1,
        application_id="recording-saver",
    )
    require(
        len(jobs) > jobs_before and jobs[jobs_before].get("outcome") == "completed",
        f"the recording saver ended as "
        f"{jobs[jobs_before].get('outcome') if len(jobs) > jobs_before else 'nothing'}",
        "finish the bounded save before claiming a recording reached ~/Videos",
        f"journalctl -t seeddesk -o cat; ls -la {VIDEOS_DIRECTORY}",
    )


def await_saved_recording(guest: Guest, before: set[str], jobs_before: int, *, recorder=None) -> str:
    """Wait for the auto-save a finished recording starts on its own and diff saved_recordings
    against before, since the desktop names the file from its clock.
    """
    await_recording_save(guest, jobs_before)
    written = sorted(saved_recordings(guest) - before)
    require(
        len(written) == 1 and written[0].endswith(".mp4"),
        f"the finished recording left {written} in {VIDEOS_DIRECTORY}, not one MP4 file",
        "inspect the name the generation gives a recording and the saver it launches",
        f"ls -l {VIDEOS_DIRECTORY}",
    )
    path = f"{VIDEOS_DIRECTORY}/{written[0]}"
    if recorder is not None:
        recorder.saved(path, current_deadline())
    return path


def recording_probe(guest: Guest, path: str) -> dict[str, object]:
    probed = guest.ssh(
        "ffprobe -v error -show_entries "
        "stream=index,codec_type,codec_name,width,height,r_frame_rate,duration:"
        "format=duration,size -of json "
        f"{shlex.quote(path)}",
        check=False,
    )
    require(
        probed.returncode == 0 and len(probed.stdout) <= 64 * 1024,
        f"ffprobe could not read {path}: {probed.stdout} {probed.stderr}",
        "finish the MP4 and keep its stream metadata bounded and standard",
        f"ffprobe {shlex.quote(path)}",
    )
    try:
        return json.loads(probed.stdout)
    except json.JSONDecodeError as error:
        raise RuntimeError(f"ffprobe returned malformed JSON for {path}: {error}") from error


def recording_streams(
    probe: dict[str, object], kind: str
) -> list[dict[str, object]]:
    streams = probe.get("streams", [])
    require(
        isinstance(streams, list),
        f"ffprobe returned non-list streams {streams!r}",
        "emit ordinary ffprobe-readable MP4 stream metadata",
        "ffprobe -show_streams RECORDING",
    )
    return [
        stream
        for stream in streams
        if isinstance(stream, dict) and stream.get("codec_type") == kind
    ]


AUDIO_TONE_LEVELS_SCRIPT = Path(audio_measurement.__file__).read_text(encoding="utf-8") + """
import array
import json
import subprocess
import sys

rate = RATE
retained = bytearray()
total_bytes = 0
with subprocess.Popen(
    [
        "/usr/bin/ffmpeg", "-v", "error", "-i", sys.argv[1],
        "-map", "0:a:0", "-ac", "1", "-ar", str(rate),
        "-f", "s16le", "pipe:1",
    ],
    stdout=subprocess.PIPE,
    stderr=subprocess.DEVNULL,
) as decoded:
    while chunk := decoded.stdout.read(65536):
        total_bytes += len(chunk)
        retained.extend(chunk[:max(0, 998400 - len(retained))])
    status = decoded.wait()
if status != 0 or total_bytes % 2:
    raise SystemExit(2)
samples = array.array("h")
samples.frombytes(retained)
if sys.byteorder != "little":
    samples.byteswap()
# This prefix holds ten seconds plus both encoder edges. Trimming it selects
# the same analysis samples as trimming the complete, already checked decode.
try:
    evidence = measure_tones(samples)
except ValueError:
    raise SystemExit(3)
print(json.dumps(evidence, sort_keys=True))
"""


def audio_tone_levels(guest: Guest, path: str) -> dict[str, float]:
    measured = guest.ssh(
        f"python3 -c {shlex.quote(AUDIO_TONE_LEVELS_SCRIPT)} {shlex.quote(path)}", check=False
    )
    require(
        measured.returncode == 0 and len(measured.stdout) < 16 * 1024,
        f"the synthetic audio in {path} could not be measured: "
        f"{measured.stdout} {measured.stderr}",
        "encode the opted-in Pulse source as a decodable AAC playback track",
        f"ffprobe -show_streams {shlex.quote(path)}",
    )
    evidence = json.loads(measured.stdout)
    atomic_file.write_text(guest.work / (Path(path).stem + "-tone-levels.json"),
        json.dumps(evidence, indent=2) + "\n", encoding="utf-8")
    print("recording tone measurements: " + json.dumps({
        "levels": evidence["levels"], "coherent": evidence["coherent"],
        "windows": {frequency: {
            "count": len(levels), "minimum": min(levels),
            "maximum": max(levels), "mean": sum(levels) / len(levels),
        } for frequency, levels in evidence["windows"].items()},
    }, sort_keys=True), flush=True)
    return {
        frequency: float(level)
        for frequency, level in evidence["levels"].items()
    }


def require_audio_sync(probe: dict[str, object], path: str) -> None:
    videos = recording_streams(probe, "video")
    audios = recording_streams(probe, "audio")
    require(
        len(videos) == 1
        and videos[0].get("codec_name") == "h264"
        and len(audios) == 1
        and audios[0].get("codec_name") == "aac",
        f"{path} does not contain one H.264 stream and one AAC stream: "
        f"video={videos!r} audio={audios!r}",
        "encode opted-in audio beside the recording as one standard playback track",
        f"ffprobe -show_streams {shlex.quote(path)}",
    )
    video_duration = float(videos[0].get("duration", 0))
    audio_duration = float(audios[0].get("duration", 0))
    require(
        video_duration > 0
        and audio_duration > 0
        and abs(video_duration - audio_duration) <= 0.35,
        f"{path} has {video_duration:.3f}s video and {audio_duration:.3f}s audio",
        "align Pulse wall-clock timestamps to the video stream and finish both together",
        f"ffprobe -show_streams {shlex.quote(path)}",
    )


def verify_a_recording_becomes_a_playable_file(guest: Guest, *, recorder=None) -> str:
    """Drive recording via Print keys like a user and verify the saved file with ffprobe (codec,
    scanout shape, >1 frame to distinguish from a screenshot), since upstream components can fail
    silently while looking healthy.
    """
    if recorder is not None:
        recorder.prepare_capture(current_deadline())
    starts_before = recording_event_count(guest, "capture_stream_started")
    ends_before = recording_event_count(guest, "capture_stream_ended")
    before = saved_recordings(guest)
    # The screen mode records the screen the pointer is on, and `screendump`
    # reads back the first display. Parking the pointer in the far corner of
    # that display is what makes the two the same screen, and it leaves the
    # pointer exactly where the rest of this layer expects to find it.
    outputs, pointer_bounds = guest_pointer_space(guest)
    place_pointer_with_relative_mouse(guest, desktop_point(outputs, 0, (80, 50)), pointer_bounds)
    scanout = guest.work / "before-recording.ppm"
    guest.hmp(f"screendump {scanout}")
    scanout_width, scanout_height, _ = ppm_image(scanout)
    # Balanced is a real 75%-scale, 30 fps policy. A codec that stores colour
    # at half resolution then needs both edges even, so the recorder crops an
    # odd row or column the scale can leave over.
    stream_width = (scanout_width * 75 + 50) // 100
    stream_height = (scanout_height * 75 + 50) // 100
    recorded_width = stream_width - stream_width % 2
    recorded_height = stream_height - stream_height % 2
    # Print opens the tool, 6 selects recording, 3 selects this screen, and
    # Enter starts it. Balanced is the default, so no quality key is needed.
    open_snipping_tool(guest)
    press_snipping_key(guest, "6")
    press_snipping_key(guest, "3")
    press_snipping_key(guest, "ret")
    started = await_recording_started(guest, starts_before, recorder=recorder)
    require(
        int(started.get("width", 0)) == stream_width
        and int(started.get("height", 0)) == stream_height
        and int(started.get("frames_per_second", 0)) == 30
        and int(started.get("scale_percent", 0)) == 75,
        f"the recording of this screen composes "
        f"{started.get('width') if started else 'no'}x"
        f"{started.get('height') if started else 'frames'}, not the "
        f"{stream_width}x{stream_height} Balanced stream derived from the "
        f"{scanout_width}x{scanout_height} display",
        "inspect the scale the generation asks for against capture_device_size",
        "journalctl -t seeddesk -o cat",
    )
    # Move the cursor out and back so frames visibly change over time (the cursor is drawn into
    # every frame) while leaving the pointer where later checks expect it.
    for _ in range(3):
        move_mouse_relative(guest, 120, 80)
        time.sleep(0.3)
        move_mouse_relative(guest, -120, -80)
        time.sleep(0.3)
    # The key that started it stops it, which is the whole of what the tool
    # promised when it closed itself.
    jobs_before = recording_save_count(guest)
    press_print(guest)
    await_recording_ended(guest, started, ends_before, recorder=recorder)
    recording = await_saved_recording(guest, before, jobs_before, recorder=recorder)
    probe = guest.ssh(
        "ffprobe -v error -select_streams v:0 -count_frames "
        "-show_entries stream=codec_name,width,height,nb_read_frames "
        f"-of default=noprint_wrappers=1:nokey=0 {recording}",
        check=False,
    )
    probed = dict(
        line.split("=", 1)
        for line in probe.stdout.splitlines()
        if "=" in line
    )
    require(
        probe.returncode == 0 and probed.get("codec_name") == "h264",
        f"the recording is not a playable H.264 video: {probe.stdout} {probe.stderr}",
        "inspect the encoder's registry entry and the frames it was handed",
        f"ffprobe {recording}",
    )
    require(
        int(probed.get("width", 0)) == recorded_width
        and int(probed.get("height", 0)) == recorded_height,
        f"the recording is {probed.get('width')}x{probed.get('height')}, not the "
        f"{recorded_width}x{recorded_height} of the screen it recorded",
        "inspect the frame size the launch states against the one the broker composes",
        f"ffprobe {recording}",
    )
    require(
        int(probed.get("nb_read_frames", 0)) > 1,
        f"the recording holds {probed.get('nb_read_frames')} frames, so nothing was"
        " recorded over time",
        "inspect the stream's timer, its pacing, and the frames the writer handed over",
        f"ffprobe {recording}",
    )
    # The bar carries a line about what became of the recording for a few
    # seconds. Waiting it out leaves the desktop the one every later check in
    # this layer expects to find.
    time.sleep(RECORDING_NOTICE_SECONDS + 2)
    return recording


def guest_output_monitor_sample(guest: Guest, label: str) -> dict[str, object]:
    uid = guest.ssh("id -u").stdout.strip()
    runtime = f"/run/user/{uid}"
    pulse = (
        f"XDG_RUNTIME_DIR={runtime} HOME=/home/{selected_guest_recipe().user} "
        f"PULSE_SERVER=unix:{runtime}/pulse/native"
    )
    path = f"/tmp/seeddesk-output-observation-{label}.pcm"
    expected_bytes = 96_000  # 500 ms, 48 kHz, stereo, signed 16-bit PCM.
    script = (
        "set -eu; sink=$(pactl get-default-sink); "
        "pactl list short sources | "
        "awk -v wanted=\"$sink.monitor\" '$2 == wanted { found=1 } END { exit !found }'; "
        f"parec --raw --device=\"$sink.monitor\" --format=s16le --rate=48000 "
        f"--channels=2 | head -c {expected_bytes} > {path}; "  # atomic-write: exempt read by the python3 measurement after this ssh returned
        "printf '%s\\n' \"$sink.monitor\""
    )
    started = time.monotonic()
    captured = guest.ssh(f"{pulse} sh -lc {shlex.quote(script)}", check=False)
    elapsed_ms = round((time.monotonic() - started) * 1000)
    require(
        captured.returncode == 0,
        f"the guest output monitor could not be sampled: {captured.stdout} {captured.stderr}",
        "open only the disposable guest's default output-sink monitor",
        f"{pulse} pactl info; {pulse} pactl list short sources",
    )
    measured = guest.ssh(
        "python3 -c "
        + shlex.quote(
            "import json,sys; data=open(sys.argv[1],'rb').read(); "
            "print(json.dumps({'pcm_bytes':len(data),"
            "'nonzero_bytes':sum(byte != 0 for byte in data)}))"
        )
        + " "
        + shlex.quote(path)
    )
    result = json.loads(measured.stdout)
    result.update(
        {
            "source": captured.stdout.strip(),
            "elapsed_ms": elapsed_ms,
            "format": {
                "encoding": "pcm_s16le",
                "sample_rate_hz": 48_000,
                "channels": 2,
                "bits_per_sample": 16,
            },
            "truncated": int(result["pcm_bytes"]) != expected_bytes,
        }
    )
    return result


def verify_guest_output_audio_observation(guest: Guest, audio, deadline) -> None:
    """Playback remains audible across desktops and never includes the microphone."""
    # Switch display 1 (keyboard holder) to desktop 2 and settle both scanouts before sampling audio
    # so the test proves desktop switching hides windows/input without muting audio while display 2
    # stays on desktop 1.
    press_key(guest, "meta_l-f2")
    desktop_two = settle_frame(
        guest,
        "audio-desktop-two",
        lambda frame: active_desktop_number(frame) == 2,
        interval=0.1,
        deadline_seconds=ACTION_OUTCOME_TIMEOUT,
    )
    desktop_two_second = settle_frame(
        guest,
        "audio-other-display-unchanged",
        lambda frame: active_desktop_number(frame) == 1,
        device=SECOND_DISPLAY_DEVICE,
        interval=0.1,
        deadline_seconds=ACTION_OUTCOME_TIMEOUT,
    )
    playing = audio.command("OBSERVE", deadline)
    signal = guest_output_monitor_sample(guest, "hidden-desktop-signal")
    audio.command("OBSERVE", deadline)
    press_key(guest, "meta_l-f1")
    desktop_one = settle_frame(
        guest,
        "audio-desktop-one-restored",
        lambda frame: active_desktop_number(frame) == 1,
        interval=0.1,
        deadline_seconds=ACTION_OUTCOME_TIMEOUT,
    )
    desktop_one_second = settle_frame(
        guest,
        "audio-desktop-one-second-restored",
        lambda frame: active_desktop_number(frame) == 1,
        device=SECOND_DISPLAY_DEVICE,
        interval=0.1,
        deadline_seconds=ACTION_OUTCOME_TIMEOUT,
    )
    require(
        active_desktop_number(desktop_two) == 2
        and active_desktop_number(desktop_two_second) == 1
        and active_desktop_number(desktop_one) == 1
        and active_desktop_number(desktop_one_second) == 1
        and int(signal["pcm_bytes"]) == 96_000
        and int(signal["nonzero_bytes"]) > 0
        and signal["source"] == playing["current"][0] + ".monitor",
        "switching desktops silenced guest playback, or did not switch only the "
        f"display holding the keyboard: {signal}",
        "leave application audio running while only its desktop's windows and input are hidden",
        f"open {desktop_two}, {desktop_two_second}, {desktop_one}, and {desktop_one_second}",
    )
    # Changing the default sink can move an already-live sink input under the
    # login server's stream-restore policy. End this exact synthetic playback
    # first, so the silence sample proves monitor-source selection rather than
    # whichever sink PulseAudio chose to move the tone onto.
    silenced = audio.command("SILENCE", deadline)
    silence = guest_output_monitor_sample(guest, "silence")
    audio.command("PLAYBACK", deadline)
    evidence = {
        "source": "guest_default_output_sink_monitor",
        "signal": signal,
        "silence": silence,
        "microphone_selected": False,
        "host_audio_backend": False,
    }
    atomic_file.write_text(guest.work / "guest-output-audio-observation.json",
        json.dumps(evidence, indent=2) + "\n", encoding="utf-8"
    )
    require(
        int(signal["pcm_bytes"]) == 96_000
        and int(signal["nonzero_bytes"]) > 0
        and int(silence["pcm_bytes"]) == 96_000
        and int(silence["nonzero_bytes"]) == 0
        and signal["source"] == playing["current"][0] + ".monitor"
        and silence["source"] == silenced["current"][0] + ".monitor",
        f"guest-output capture did not distinguish playback from silence: {evidence}",
        "capture only the exact default sink monitor at the declared bounded PCM format",
        f"open {guest.work / 'guest-output-audio-observation.json'}",
    )


# Allow a frame period and the small gap between closing the stream and the
# recorder observing EOF. Launch delay is measured, never spent from this bound.
RECORDING_LENGTH_TOLERANCE_SECONDS = 1.0


def capture_stream_lifetimes(
    guest: Guest, capture: str, start_ordinal: int, *, application_session: str,
    consent_started_micros: int,
) -> tuple[float, float]:
    """Measure stream and consent intervals on the recorder's monotonic clock because consent
    precedes async recorder launch, making civil journal stamps and fixed launch allowances
    inaccurate.
    """
    stamps: dict[str, int] = {}
    starts_seen = 0
    for line in journal_snapshot(guest).splitlines():
        start = line.find("{")
        if start < 0:
            continue
        try:
            payload = json.loads(line[start:])
        except json.JSONDecodeError:
            continue
        fields = payload.get("fields") if isinstance(payload, dict) else None
        if not isinstance(fields, dict):
            continue
        event = fields.get("event")
        if event == "capture_stream_started":
            starts_seen += 1
        if (str(fields.get("capture")) != capture
                or fields.get("application_session") != application_session):
            continue
        if (event == "capture_stream_started" and starts_seen == start_ordinal
                or event == "capture_stream_closing" and "capture_stream_started" in stamps):
            micros = fields.get("monotonic_micros")
            require(type(micros) is int and 0 < micros < (1 << 64) - 1,
                    "the recording has no monotonic capture boundary",
                    "record the monotonic clock at capture start and closing", "journalctl -t seeddesk -o cat")
            stamps[event] = micros
            if event == "capture_stream_closing":
                break
    require(
        len(stamps) == 2,
        f"capture stream {capture} left {sorted(stamps)} in the journal, not its start and closing",
        "record capture_stream_started and capture_stream_closing for every stream that stopped",
        "journalctl -t seeddesk -o cat | grep capture_stream",
    )
    start, stop = stamps["capture_stream_started"], stamps["capture_stream_closing"]
    require(type(consent_started_micros) is int and 0 < consent_started_micros <= start <= stop,
            "the recording's consent and capture clocks are out of order",
            "observe the admitted recorder consent and broker boundaries on the same monotonic clock",
            "journalctl -t seeddesk -o cat | grep capture_stream")
    return (stop - start) / 1_000_000, (stop - consent_started_micros) / 1_000_000


def record_screen_with_audio_choice(
    guest: Guest,
    *,
    label: str,
    quality_key: str,
    expected_scale: int,
    expected_rate: int,
    microphone: bool,
    system: bool,
    seconds: float,
    recorder=None,
) -> tuple[str, dict[str, str], tuple[float, float]]:
    """Drive one consent combination from Print through auto-save; returned intervals cover at least
    seconds of sleep plus observation and scheduling lag.
    """
    if recorder is not None:
        recorder.prepare_capture(current_deadline())
    starts_before = recording_event_count(guest, "capture_stream_started")
    ends_before = recording_event_count(guest, "capture_stream_ended")
    jobs_before = recording_save_count(guest)
    before = saved_recordings(guest)
    open_snipping_tool(guest)
    press_snipping_key(guest, "6")
    press_snipping_key(guest, quality_key)
    press_snipping_key(guest, "3")
    if microphone:
        press_snipping_key(guest, "m")
    if system:
        press_snipping_key(guest, "s")
    press_snipping_key(guest, "ret")
    started = await_recording_started(guest, starts_before, recorder=recorder)
    require(recorder is not None, "the recording has no installed recorder custody",
            "retain the actual recorder before observing its consent clock", "journalctl -t seeddesk -o cat")
    consent = recorder.consent_started_micros(started, current_deadline())
    require(
        int(started.get("scale_percent", 0)) == expected_scale
        and int(started.get("frames_per_second", 0)) == expected_rate,
        f"the {label} recording started as "
        f"{started}, not "
        f"{expected_scale}% at {expected_rate} fps",
        "apply the selected recording quality to both the capture stream and encoder",
        "journalctl -t seeddesk -o cat | grep capture_stream_started",
    )
    time.sleep(seconds)
    press_print(guest)
    await_recording_ended(guest, started, ends_before, recorder=recorder)
    return (
        await_saved_recording(guest, before, jobs_before, recorder=recorder),
        started,
        capture_stream_lifetimes(guest, started["capture"], starts_before + 1,
                                 application_session=started["application_session"],
                                 consent_started_micros=consent),
    )


def verify_recording_audio_and_quality(
    guest: Guest, video_only: str, *, recorder=None, private_sources=("seeddesk_mic", "seeddesk_system.monitor")
) -> None:
    video_probe = recording_probe(guest, video_only)
    require(
        len(recording_streams(video_probe, "audio")) == 0,
        f"the default video-only recording unexpectedly contains audio: {video_probe!r}",
        "open every new capture tool with both sensitive sources unchecked",
        f"ffprobe -show_streams {shlex.quote(video_only)}",
    )

    mic_path, mic_started, _ = record_screen_with_audio_choice(
        guest,
        recorder=recorder,
        label="microphone-only",
        quality_key="7",
        expected_scale=50,
        expected_rate=24,
        microphone=True,
        system=False,
        seconds=3.5,
    )
    system_path, system_started, _ = record_screen_with_audio_choice(
        guest,
        recorder=recorder,
        label="system-only",
        quality_key="9",
        expected_scale=100,
        expected_rate=60,
        microphone=False,
        system=True,
        seconds=3.5,
    )
    both_path, both_started, (both_lifetime, both_consent) = record_screen_with_audio_choice(
        guest,
        recorder=recorder,
        label="microphone and system",
        quality_key="8",
        expected_scale=75,
        expected_rate=30,
        microphone=True,
        system=True,
        seconds=5.0,
    )

    probes = {
        "microphone": recording_probe(guest, mic_path),
        "system": recording_probe(guest, system_path),
        "both": recording_probe(guest, both_path),
    }
    for label, path in [
        ("microphone", mic_path),
        ("system", system_path),
        ("both", both_path),
    ]:
        require_audio_sync(probes[label], path)

    mic_levels = audio_tone_levels(guest, mic_path)
    system_levels = audio_tone_levels(guest, system_path)
    both_levels = audio_tone_levels(guest, both_path)
    selected_floor = 100.0
    isolation = 4.0
    require(
        mic_levels["440"] > selected_floor
        and mic_levels["440"] > mic_levels["880"] * isolation,
        f"microphone-only levels crossed privacy sources: {mic_levels!r}",
        "connect the microphone consent only to the exact default non-monitor source",
        f"ffmpeg -i {shlex.quote(mic_path)} -f null -",
    )
    require(
        system_levels["880"] > selected_floor
        and system_levels["880"] > system_levels["440"] * isolation,
        f"system-only levels crossed privacy sources: {system_levels!r}",
        "connect system consent only to the default sink's declared monitor source",
        f"ffmpeg -i {shlex.quote(system_path)} -f null -",
    )
    require(
        both_levels["440"] > selected_floor and both_levels["880"] > selected_floor,
        f"the mixed recording omitted one opted-in source: {both_levels!r}",
        "mix both independently selected sources into the synchronized playback track",
        f"ffmpeg -i {shlex.quote(both_path)} -f null -",
    )

    smaller_video = recording_streams(probes["microphone"], "video")[0]
    high_video = recording_streams(probes["system"], "video")[0]
    smaller_size = (
        int(smaller_video.get("width", 0)),
        int(smaller_video.get("height", 0)),
    )
    high_size = (
        int(high_video.get("width", 0)),
        int(high_video.get("height", 0)),
    )
    expected_smaller = (
        int(mic_started["width"]) - int(mic_started["width"]) % 2,
        int(mic_started["height"]) - int(mic_started["height"]) % 2,
    )
    expected_high = (
        int(system_started["width"]) - int(system_started["width"]) % 2,
        int(system_started["height"]) - int(system_started["height"]) % 2,
    )
    require(
        smaller_size == expected_smaller
        and high_size == expected_high
        and high_size[0] > smaller_size[0]
        and high_size[1] > smaller_size[1]
        and smaller_video.get("r_frame_rate") == "24/1"
        and high_video.get("r_frame_rate") == "60/1",
        f"Smaller and High produced {smaller_size} @ "
        f"{smaller_video.get('r_frame_rate')} and {high_size} @ "
        f"{high_video.get('r_frame_rate')}",
        "make quality choices observably change capture resolution and frame rate",
        f"ffprobe -show_streams {shlex.quote(mic_path)} {shlex.quote(system_path)}",
    )

    # Compare against the full consent interval (both boundaries on the same monotonic clock); a
    # retained run had a 6.523s stream vs 7.533s file where async launch delay exhausted a fixed
    # pre-stream allowance.
    recorded_duration = float(probes["both"]["format"]["duration"])
    require(
        both_lifetime >= 5.0
        and abs(recorded_duration - both_consent) <= RECORDING_LENGTH_TOLERANCE_SECONDS,
        f"the recording with {both_consent:.3f}s consent and {both_lifetime:.3f}s capture became {recorded_duration:.3f}s",
        "hand the encoder every composed frame and finish the file it wrote",
        f"ffprobe -show_format -show_streams {shlex.quote(both_path)}",
    )
    # Sensitive identifiers and user-chosen paths are absent from the
    # content-free SeedDesk journal. The generated tones live only in these
    # intentional, disposable guest fixtures.
    journal = guest.ssh("sudo journalctl -t seeddesk --no-pager -o cat").stdout
    for private in [
        *private_sources,
        *(path.rsplit("/", 1)[-1] for path in [mic_path, system_path, both_path]),
    ]:
        require(
            private not in journal,
            f"content-free diagnostics exposed recording content {private!r}",
            "log only capture IDs, bounded media properties, booleans, counts, and failure classes",
            "journalctl -t seeddesk -o cat",
        )
    # Keep the value live so this test also proves the mixed quality choice
    # was the Balanced parameters expected after two other invocations.
    require(
        int(both_started.get("scale_percent", 0)) == 75
        and int(both_started.get("frames_per_second", 0)) == 30,
        f"the mixed capture lost its Balanced choice: {both_started!r}",
        "persist quality without persisting either audio opt-in",
        "journalctl -t seeddesk -o cat | grep capture_stream_started",
    )


def pulse_source_outputs(guest: Guest, pulse: str) -> frozenset[tuple[str, str, str]]:
    """Server identities, rather than a count another reader could replace."""
    listed = guest.ssh(f"{pulse} pactl list short source-outputs", check=False)
    rows = [line.split() for line in listed.stdout.splitlines() if line.strip()]
    require(
        listed.returncode == 0
        and all(len(row) >= 3 and row[0].isdecimal() and row[1].isdecimal()
                and (row[2] == "-" or row[2].isdecimal()) for row in rows)
        and len({row[0] for row in rows}) == len(rows),
        "the sound server did not return distinct source-output identities",
        "keep the Pulse fixture available through capture and retirement",
        f"{pulse} pactl list short source-outputs",
    )
    return frozenset(tuple(row[:3]) for row in rows)


def verify_recording_lock_privacy(guest: Guest, *, recorder=None) -> None:
    """Verify the microphone source-output is gone after Lock stops capture and the lock curtain
    settles; ordering before the first lock scanout remains covered by headless tests.
    """
    uid = guest.ssh("id -u").stdout.strip()
    pulse = (
        f"XDG_RUNTIME_DIR=/run/user/{uid} HOME=/home/{selected_guest_recipe().user} "
        f"PULSE_SERVER=unix:/run/user/{uid}/pulse/native"
    )

    def source_outputs():
        return pulse_source_outputs(guest, pulse)

    baseline = source_outputs()
    if recorder is not None:
        recorder.prepare_capture(current_deadline())
    starts_before = recording_event_count(guest, "capture_stream_started")
    ends_before = recording_event_count(guest, "capture_stream_ended")
    # The password's answers only: the device checks beside it answer too.
    auth_before = journal_event_count(
        journal_snapshot(guest), "session_authentication_answered", credential="password"
    )
    jobs_before = recording_save_count(guest)
    videos_before = saved_recordings(guest) if recorder is not None else None
    open_snipping_tool(guest)
    press_snipping_key(guest, "6")
    press_snipping_key(guest, "3")
    press_snipping_key(guest, "m")
    press_snipping_key(guest, "ret")
    started = await_recording_started(guest, starts_before, recorder=recorder)
    require(
        bool(started),
        "the microphone lock fixture never started recording",
        "start the exact opted-in microphone stream before testing Lock",
        "journalctl -t seeddesk -o cat",
    )
    with bounded_wait(MarginKind.DEVICE_STATE,
                      event_seconds(ACTION_OUTCOME_TIMEOUT, "the microphone's new source output")) as wait:
        live = source_outputs()
        while not live - baseline and not wait.expired:
            time.sleep(0.1)
            live = source_outputs()
        wait.matched = bool(live - baseline)
    require(
        baseline <= live and len(live - baseline) == 1,
        f"the opted-in microphone did not add one source output to {baseline}: {live}",
        "connect the recorder to the selected default microphone only after Start",
        f"{pulse} pactl list source-outputs",
    )
    time.sleep(1.5)

    before = guest.work / "recording-before-lock.ppm"
    guest.hmp(f"screendump {before}")
    total = ppm_summary(before)[0]
    press_key(guest, "meta_l-l")
    await_recording_ended(guest, started, ends_before, recorder=recorder)
    locked = settle_frame(
        guest,
        "recording-lock-privacy",
        lambda frame: ppm_color_count(frame, LOCK_CURTAIN_COLOR, tolerance=2)
        > total * 0.9,
    )
    after_lock = source_outputs()
    require(
        after_lock == baseline
        and ppm_color_count(locked, LOCK_CURTAIN_COLOR, tolerance=2) > total * 0.9,
        f"after the locked recording ended, {after_lock} source outputs remained "
        f"against baseline {baseline}",
        "disconnect every opted-in source when Lock ends the recording",
        f"open {locked}; {pulse} pactl list source-outputs; journalctl -t seeddesk -o cat",
    )

    begin_unlock(guest)
    type_text(guest, selected_guest_recipe().password)
    press_key(guest, "ret")
    answered = await_journal_event(
        guest, "session_authentication_answered", auth_before + 1, credential="password"
    )
    require(
        len(answered) > auth_before and answered[-1].get("outcome") == "accepted",
        "the lock privacy fixture could not get back past the curtain",
        "unlock with the account passphrase after capture finalization",
        "journalctl -t seeddesk -o cat | grep session_authentication",
    )
    settle_frame(
        guest,
        "recording-lock-unlocked",
        lambda frame: ppm_color_count(frame, LOCK_CURTAIN_COLOR, tolerance=2)
        < total * 0.5,
    )
    # A recording Lock finalized is a recording like any other: it saves
    # itself, and nothing is left standing on the unlocked desktop to answer.
    if recorder is None:
        await_recording_save(guest, jobs_before)
    else:
        await_saved_recording(guest, videos_before, jobs_before, recorder=recorder)
    drafts = guest.ssh(
        "find /home/seedtest/.local/state/seeddesk/recordings -maxdepth 1 -type f",
        check=False,
    ).stdout.split()
    require(
        not drafts,
        f"the completed save left {drafts} standing in the private draft directory",
        "remove the draft and its sidecar once the visible copy exists",
        "find /home/seedtest/.local/state/seeddesk/recordings -type f",
    )


def verify_active_window_recording_is_isolated_and_tracks_identity(
    guest: Guest, display: str
) -> None:
    starts_before = recording_event_count(guest, "capture_stream_started")
    ends_before = recording_event_count(guest, "capture_stream_ended")
    jobs_before = recording_save_count(guest)
    before = saved_recordings(guest)
    asked = guest_wall_clock(guest)
    open_snipping_tool(guest)
    press_snipping_key(guest, "6")
    press_snipping_key(guest, "2")
    press_snipping_key(guest, "ret")
    started = await_journal_event(
        guest, "capture_stream_started", starts_before + 1
    )
    require(
        len(started) > starts_before
        and int(started[-1].get("width", 0)) > 0
        and int(started[-1].get("height", 0)) > 0,
        "choosing Window from the keyboard did not start the focused X logo capture",
        "resolve Enter in Window mode to the focused canonical window identity",
        "journalctl -t seeddesk -o cat | grep capture_stream_started",
    )
    await_recording_encoding(guest, asked)
    first_frame = settle_frame(
        guest,
        "window-recording-before-overlap",
        lambda frame: solid_color_marks(frame, RECORDING_COLOR)[0] is not None,
    )
    first_outline, _ = solid_color_marks(first_frame, RECORDING_COLOR)
    require(
        first_outline is not None,
        "the active-window recording drew no exact target outline",
        "frame the live canonical window while its isolated stream runs",
        f"open {first_frame}",
    )

    # Move the window via a real title-bar drag rather than an X11 configure request (compositor
    # owns placement policy) so client size stays unchanged for the fixed-shape Window stream.
    title_point = (
        first_outline[0] + 40,
        first_outline[1] - WINDOW_TITLE_BAR_HEIGHT // 2,
    )
    outputs, pointer_bounds = guest_pointer_space(guest)

    def global_point(point: tuple[int, int]) -> tuple[int, int]:
        return desktop_point(outputs, 0, point)

    pointer_position = global_point(title_point)
    place_pointer_with_relative_mouse(guest, pointer_position, pointer_bounds)
    hold_left_after_guest_acknowledges(guest)
    try:
        # Cross any client-side drag threshold through small seat motions so
        # the final displacement happens after the move is active.
        for distance in range(4, 17, 4):
            next_position = global_point(
                (title_point[0] + distance, title_point[1] + distance * 3 // 4)
            )
            move_mouse_relative(
                guest,
                next_position[0] - pointer_position[0],
                next_position[1] - pointer_position[1],
            )
            pointer_position = next_position
        next_position = global_point((title_point[0] + 40, title_point[1] + 30))
        move_mouse_relative(
            guest,
            next_position[0] - pointer_position[0],
            next_position[1] - pointer_position[1],
        )
    finally:
        release_left_after_guest_acknowledges(guest)
    moved_frame = settle_frame(
        guest,
        "window-recording-moved",
        lambda frame: (
            solid_color_marks(frame, RECORDING_COLOR)[0] is not None
            and solid_color_marks(frame, RECORDING_COLOR)[0] != first_outline
        ),
        deadline_seconds=ACTION_OUTCOME_TIMEOUT,
    )
    moved_outline, _ = solid_color_marks(moved_frame, RECORDING_COLOR)
    require(
        moved_outline is not None
        and moved_outline != first_outline
        and moved_outline[2] - moved_outline[0] == first_outline[2] - first_outline[0]
        and moved_outline[3] - moved_outline[1] == first_outline[3] - first_outline[1]
        and recording_event_count(guest, "capture_stream_ended") == ends_before,
        f"moving the selected identity changed its outline from {first_outline} to "
        f"{moved_outline} or ended its stream",
        "follow canonical-window movement while retaining the stream's fixed shape",
        f"open {first_frame}; open {moved_frame}; journalctl -t seeddesk -o cat",
    )
    assert moved_outline is not None

    # Map the overlapping window after the drag (dragging raises the target) with an explicit +x+y
    # geometry inside the target, since a size-only geometry can map at output origin without
    # overlapping.
    overlap_geometry = (
        f"300x220+{moved_outline[0] + 12}+{moved_outline[1] + 12}"
    )
    mapped_before = guest.ssh(
        "sudo journalctl -t seeddesk --no-pager -o cat"
    ).stdout.count('"event":"application_mapped"')
    overlap_log = "/home/seedtest/seeddesk-overlap.log"
    overlap_command = detached_guest_process(
        [
            "xmessage",
            "-geometry",
            overlap_geometry,
            "-bg",
            "#00ff00",
            "-fg",
            "#0000ff",
            "-title",
            "SeedDeskOverlap",
            "unrelated",
        ],
        overlap_log,
    )
    overlap = guest.ssh(
        f"rm -f {shlex.quote(overlap_log)}; "
        f"DISPLAY={shlex.quote(display)} {overlap_command}",
        check=False,
    )
    require(
        overlap.returncode == 0,
        f"the deliberately overlapping X11 window did not start: "
        f"{overlap.stdout} {overlap.stderr}",
        "map a contrasting unrelated window above the selected source",
        f"cat {overlap_log}; DISPLAY={display} wmctrl -l",
    )
    journal = guest.ssh("sudo journalctl -t seeddesk --no-pager -o cat").stdout
    journal, appeared = wait_for_journal(
        guest,
        journal,
        lambda log: log.count('"event":"application_mapped"') > mapped_before,
        15.0,
    )
    if not appeared:
        # Detached X clients can exit after their shell returns 0; gather the client log and wmctrl
        # -l inside suspend_operation() before cleanup and without charging the wait's budget.
        with suspend_operation():
            evidence = guest.ssh(
                f"tail -c 65536 -- {shlex.quote(overlap_log)}; "
                f"DISPLAY={shlex.quote(display)} wmctrl -l", check=False,
            )
        atomic_file.write_text(guest.work / "window-recording-overlap-failure.txt",
            f"status: {evidence.returncode}\nstdout:\n{evidence.stdout}\nstderr:\n{evidence.stderr}",
            encoding="utf-8")
    require(
        appeared,
        "the contrasting unrelated window never became visible over the target",
        "map the fixture through the target application's private X server",
        f"DISPLAY={display} wmctrl -l; journalctl -t seeddesk -o cat",
    )
    overlapped_frame = settle_frame(
        guest,
        "window-recording-overlapped",
        lambda frame: ppm_box_color_count(
            frame, moved_outline, (0, 255, 0), tolerance=18
        )
        > 5000,
    )
    green_pixels = ppm_box_color_count(
        overlapped_frame, moved_outline, (0, 255, 0), tolerance=18
    )
    require(
        green_pixels > 5000,
        f"the unrelated overlap contributed only {green_pixels} green scanout pixels",
        "place the contrasting window over a material part of the selected source",
        f"open {overlapped_frame}",
    )

    # Switch display 1 to desktop 2 to withdraw both windows while display 2 keeps desktop 1; unlike
    # a monitor stream, a Window stream must keep recording its named window off-desktop.
    desktop_one_second = guest.work / "window-recording-desktop-one-second.ppm"
    guest.hmp(f"screendump {desktop_one_second} {SECOND_DISPLAY_DEVICE}")
    source_pids = set(
        guest.ssh("pgrep -u seedtest -x xlogo", check=False).stdout.split()
    )
    overlap_pids = set(
        guest.ssh("pgrep -u seedtest -x xmessage", check=False).stdout.split()
    )
    require(
        active_desktop_number(overlapped_frame) == 1
        and active_desktop_number(desktop_one_second) == 1
        and source_pids
        and overlap_pids,
        "the window-recording fixture did not begin on desktop 1 on both displays, "
        f"or its processes were absent: xlogo={source_pids}, xmessage={overlap_pids}",
        "start the two live X11 windows on the default desktop before switching away",
        f"open {overlapped_frame} and {desktop_one_second}; pgrep -a xlogo; pgrep -a xmessage",
    )

    press_key(guest, "meta_l-f2")
    desktop_two = settle_frame(
        guest,
        "window-recording-desktop-two",
        lambda frame: active_desktop_number(frame) == 2
        and solid_color_marks(frame, RECORDING_COLOR)[0] is None
        and ppm_box_color_count(frame, moved_outline, (0, 255, 0), tolerance=18)
        < 100,
        interval=0.1,
        deadline_seconds=ACTION_OUTCOME_TIMEOUT,
    )
    desktop_two_second = settle_frame(
        guest,
        "window-recording-other-display-unchanged",
        lambda frame: active_desktop_number(frame) == 1,
        device=SECOND_DISPLAY_DEVICE,
        interval=0.1,
        deadline_seconds=ACTION_OUTCOME_TIMEOUT,
    )
    # More than one capture interval makes the old visible-only window path
    # end the stream, while remaining short enough not to pad this already
    # long media scenario.
    time.sleep(0.5)
    hidden_source_pids = set(
        guest.ssh("pgrep -u seedtest -x xlogo", check=False).stdout.split()
    )
    hidden_overlap_pids = set(
        guest.ssh("pgrep -u seedtest -x xmessage", check=False).stdout.split()
    )
    require(
        active_desktop_number(desktop_two) == 2
        and active_desktop_number(desktop_two_second) == 1
        and solid_color_marks(desktop_two, RECORDING_COLOR)[0] is None
        and ppm_box_color_count(desktop_two, moved_outline, (0, 255, 0), tolerance=18)
        < 100
        and hidden_source_pids == source_pids
        and hidden_overlap_pids == overlap_pids
        and recording_event_count(guest, "capture_stream_ended") == ends_before,
        "desktop 2 did not replace desktop 1 on the display holding the keyboard "
        "alone, or hidden window activity stopped: "
        f"xlogo={source_pids}->{hidden_source_pids}, "
        f"xmessage={overlap_pids}->{hidden_overlap_pids}",
        "switch the display holding the keyboard, leave the other display's desktop, "
        "and keep hidden applications and an explicitly shared window alive",
        f"open {desktop_two} and {desktop_two_second}; journalctl -t seeddesk -o cat",
    )

    press_key(guest, "meta_l-f1")
    restored_desktop_one = settle_frame(
        guest,
        "window-recording-desktop-one-restored",
        lambda frame: active_desktop_number(frame) == 1
        and solid_color_marks(frame, RECORDING_COLOR)[0] == moved_outline
        and ppm_box_color_count(frame, moved_outline, (0, 255, 0), tolerance=18)
        > 5000,
        interval=0.1,
        deadline_seconds=ACTION_OUTCOME_TIMEOUT,
    )
    restored_desktop_one_second = settle_frame(
        guest,
        "window-recording-desktop-one-second-restored",
        lambda frame: active_desktop_number(frame) == 1,
        device=SECOND_DISPLAY_DEVICE,
        interval=0.1,
        deadline_seconds=ACTION_OUTCOME_TIMEOUT,
    )
    require(
        active_desktop_number(restored_desktop_one) == 1
        and active_desktop_number(restored_desktop_one_second) == 1
        and solid_color_marks(restored_desktop_one, RECORDING_COLOR)[0]
        == moved_outline
        and recording_event_count(guest, "capture_stream_ended") == ends_before,
        "returning to desktop 1 did not restore its windows and explicit recording "
        "on both displays",
        "restore the selected desktop's windows, focus, and capture outline together",
        f"open {restored_desktop_one} and {restored_desktop_one_second}; "
        "journalctl -t seeddesk -o cat",
    )

    time.sleep(2.0)
    press_print(guest)
    ended = await_journal_event(guest, "capture_stream_ended", ends_before + 1)
    require(
        len(ended) > ends_before and ended[-1].get("outcome") == "completed",
        f"the moved active-window stream ended as "
        f"{ended[-1].get('outcome') if len(ended) > ends_before else 'nothing'}",
        "finish a fixed-shape window stream cleanly after target movement",
        "journalctl -t seeddesk -o cat",
    )
    path = await_saved_recording(guest, before, jobs_before)
    probe = recording_probe(guest, path)
    videos = recording_streams(probe, "video")
    expected_width = int(started[-1]["width"])
    expected_height = int(started[-1]["height"])
    expected_width -= expected_width % 2
    expected_height -= expected_height % 2
    require(
        len(videos) == 1
        and videos[0].get("codec_name") == "h264"
        and int(videos[0].get("width", 0)) == expected_width
        and int(videos[0].get("height", 0)) == expected_height,
        f"the isolated window file has streams {videos!r}, not one "
        f"{expected_width}x{expected_height} H.264 source",
        "retain the selected window's initial content shape for the complete stream",
        f"ffprobe -show_streams {shlex.quote(path)}",
    )
    script = """
import json
import subprocess
import sys

decoded = subprocess.run(
    [
        "/usr/bin/ffmpeg", "-v", "error", "-sseof", "-0.5", "-i", sys.argv[1],
        "-frames:v", "1", "-pix_fmt", "rgb24", "-f", "rawvideo", "pipe:1",
    ],
    stdout=subprocess.PIPE,
    stderr=subprocess.PIPE,
    check=False,
)
if decoded.returncode != 0 or not decoded.stdout or len(decoded.stdout) > 64 * 1024 * 1024:
    raise SystemExit(2)
pixels = len(decoded.stdout) // 3
green = 0
light = 0
dark = 0
for offset in range(0, pixels * 3, 3):
    red, green_channel, blue = decoded.stdout[offset : offset + 3]
    green += green_channel > 100 and green_channel > red * 1.4 and green_channel > blue * 1.4
    light += red > 190 and green_channel > 190 and blue > 190
    dark += red < 60 and green_channel < 60 and blue < 60
print(json.dumps({"pixels": pixels, "green": green, "light": light, "dark": dark}))
"""
    colors = guest.ssh(
        f"python3 -c {shlex.quote(script)} {shlex.quote(path)}", check=False
    )
    require(
        colors.returncode == 0 and len(colors.stdout) < 1024,
        f"the isolated window frame could not be decoded: {colors.stdout} {colors.stderr}",
        "produce a decodable final frame for the selected canonical window",
        f"ffmpeg -i {shlex.quote(path)} -frames:v 1 -f null -",
    )
    counts = json.loads(colors.stdout)
    require(
        counts["light"] > counts["pixels"] // 10
        and counts["dark"] > counts["pixels"] // 20
        and counts["green"] < counts["pixels"] // 200,
        f"the isolated recording's final X-logo frame carried colors {counts!r} "
        f"while the overlap put {green_pixels} green pixels on screen",
        "compose only the named client's content and popups, excluding unrelated windows and shell",
        f"open {overlapped_frame}; ffmpeg -sseof -0.5 -i {shlex.quote(path)} -frames:v 1 /tmp/window.png",
    )

    unmapped_before = journal.count('"event":"application_unmapped"')
    guest.ssh("pkill -x xmessage", check=False)
    _, removed = wait_for_journal(
        guest,
        journal,
        lambda log: log.count('"event":"application_unmapped"') > unmapped_before,
        15.0,
    )
    require(
        removed,
        "the unrelated overlap remained after its isolation fixture ended",
        "unmap the closed X11 fixture and restore the selected application",
        f"DISPLAY={display} wmctrl -l; journalctl -t seeddesk -o cat",
    )


def recording_ring(selection: tuple[int, int, int, int]) -> tuple[tuple[int, int, int, int], int]:
    left, top, right, bottom = selection
    reach = RECORDING_FRAME_GAP + RECORDING_FRAME_THICKNESS
    outer = (left - reach, top - reach, right + reach, bottom + reach)
    hole_width = right - left + 1 + 2 * RECORDING_FRAME_GAP
    hole_height = bottom - top + 1 + 2 * RECORDING_FRAME_GAP
    ring = (outer[2] - outer[0] + 1) * (outer[3] - outer[1] + 1) - hole_width * hole_height
    return outer, ring


def recording_ring_matches(frame, selection: tuple[int, int, int, int]) -> bool:
    outer, area = recording_ring(selection)
    if solid_color_marks(frame, RECORDING_COLOR) != (outer, area):
        return False
    width, height, pixels = ppm_image(frame)
    left, top, right, bottom = outer
    if not (0 <= left <= right < width and 0 <= top <= bottom < height - MENU_BAR_HEIGHT):
        return False
    gap = RECORDING_FRAME_GAP
    hole = (selection[0] - gap, selection[1] - gap, selection[2] + gap, selection[3] + gap)
    color = bytes(RECORDING_COLOR)
    for y in range(top, bottom + 1):
        bands = ((left, right),) if y < hole[1] or y > hole[3] else (
            (left, hole[0] - 1), (hole[2] + 1, right))
        for first, last in bands:
            row = pixels[(y * width + first) * 3:(y * width + last + 1) * 3]
            if row != color * (last - first + 1):
                return False
    return True


def verify_a_running_recording_is_framed_outside_what_it_records(guest: Guest, *, recorder=None) -> None:
    """Because the broker composes recordings from the scanned-out scene, a frame drawn even a few
    pixels inside the target rectangle burns into the video; measure the real scanout outline and
    exact ring pixel area to prove the red frame stays strictly outside.
    """
    before = guest.work / "recording-frame-before.ppm"
    if recorder is not None:
        recorder.prepare_capture(current_deadline())
    starts_before = recording_event_count(guest, "capture_stream_started")
    ends_before = recording_event_count(guest, "capture_stream_ended")
    videos_before = set(
        guest.ssh("ls /home/seedtest/Videos 2>/dev/null || true").stdout.split()
    )
    guest.hmp(f"screendump {before}")
    width, height, _ = ppm_image(before)
    standing, _ = solid_color_marks(before, RECORDING_COLOR)
    require(
        standing is None,
        f"the desktop already wears the recording red at {standing} while nothing is "
        "being recorded, so nothing measured below would be the frame",
        "inspect what else the shell or a client draws in RECORDING_RGBA above the bar",
        f"open {before}",
    )
    # Drag via one relative mouse device well inside the display and below the toolbar so the
    # recording frame is not clipped at a screen edge.
    outputs, pointer_bounds = guest_pointer_space(guest)
    first_corner = desktop_point(outputs, 0, (width // 4, height // 3))
    second_corner = desktop_point(outputs, 0, (width // 2, height // 2))
    place_pointer_with_relative_mouse(
        guest, first_corner, pointer_bounds
    )
    # Print opens the tool, 6 points it at a recording, and the region mode it
    # opens in is the one that records an arbitrary rectangle.
    picture_tool = open_snipping_tool(guest)
    press_snipping_key_before_pointer(
        guest,
        "6",
        picture_tool,
        "recording-region-mode",
    )
    hold_left_after_guest_acknowledges(guest)
    try:
        move_mouse_relative(
            guest,
            second_corner[0] - first_corner[0],
            second_corner[1] - first_corner[1],
        )
        # Scanout may trail input. Wait for the exact outline this check is
        # about rather than treating the monitor reply as an acknowledgement.
        selection_frame = settle_frame(
            guest,
            "recording-frame-selection",
            lambda frame: complete_selection_outline_box(frame) is not None,
        )
        # Where the drag really got to is read off the outline the tool draws
        # rather than assumed from where it was aimed.
        selection = selection_outline_box(selection_frame)
    finally:
        release_left_after_guest_acknowledges(guest)
    # After releasing the drag, park the pointer away from the selection corner so the cursor
    # neither occludes the red ring's corner pixels nor stays withdrawn after capture starts.
    place_pointer_with_relative_mouse(guest, desktop_point(outputs, 0, (80, 50)), pointer_bounds)
    require(
        selection is not None,
        "the snipping tool drew no selection outline while a recording's rectangle was"
        " being dragged out",
        "inspect the generation's dragged selection and the outline its scene declares",
        f"open {selection_frame}",
    )
    started = await_recording_started(guest, starts_before, recorder=recorder)
    require(
        bool(started),
        "dragging a rectangle out in video mode started no recording",
        "inspect the generation's snipping tool and the broker's capture path",
        "journalctl -t seeddesk -o cat",
    )
    left, top, right, bottom = selection
    reach = RECORDING_FRAME_GAP + RECORDING_FRAME_THICKNESS
    require(
        left >= reach
        and top >= reach
        and right + reach < width
        and bottom + reach < height - MENU_BAR_HEIGHT,
        f"the {selection} rectangle the drag produced leaves no room for a whole frame "
        f"above the bar of a {width}x{height} display",
        "drag the recorded rectangle clear of the screen edges and of the bar strip",
        f"open {selection_frame}",
    )
    outer, ring = recording_ring(selection)
    framed = settle_frame(
        guest,
        "recording-frame",
        lambda frame: recording_ring_matches(frame, selection),
    )
    bounds, painted = solid_color_marks(framed, RECORDING_COLOR)
    require(
        bounds == outer,
        f"the running recording of {selection} is framed by {bounds}, not by the {outer} "
        "that stands the whole way around it",
        "inspect push_recording_frame and the rectangle the generation recorded",
        f"open {framed}; open {selection_frame}",
    )
    # Require painted == ring exact pixel count inside outer to catch both a frame drawn inside the
    # recorded rectangle and broken frame sides.
    require(
        painted == ring,
        f"{painted} pixels wear the recording red inside {outer}, not the {ring} of four "
        "solid bands around a rectangle none of them touches",
        "inspect the bands push_recording_frame declares and the gap it leaves",
        f"open {framed}",
    )
    jobs_before = recording_save_count(guest)
    press_print(guest)
    await_recording_ended(guest, started, ends_before, recorder=recorder)
    gone = settle_frame(
        guest,
        "recording-frame-gone",
        lambda frame: solid_color_marks(frame, RECORDING_COLOR)[0] is None,
    )
    remaining, _ = solid_color_marks(gone, RECORDING_COLOR)
    require(
        remaining is None,
        f"the frame is still standing at {remaining} after the recording it marks ended",
        "inspect what the generation does with its recording when the broker reports the"
        " stream ended",
        f"open {gone}",
    )
    await_recording_save(guest, jobs_before)
    videos_after = saved_recordings(guest)
    drafts_after = guest.ssh(
        "find /home/seedtest/.local/state/seeddesk/recordings "
        "-maxdepth 1 -type f -print 2>/dev/null || true"
    ).stdout.splitlines()
    written = sorted(videos_after - videos_before)
    require(
        len(written) == 1 and written[0].endswith(".mp4") and drafts_after == [],
        f"the finished recording left {written!r} in ~/Videos "
        f"and drafts {drafts_after!r}",
        "publish exactly one recording and remove its draft and sidecar with it",
        "ls -la /home/seedtest/Videos /home/seedtest/.local/state/seeddesk/recordings",
    )
    if recorder is not None:
        recorder.saved(f"{VIDEOS_DIRECTORY}/{written[0]}", current_deadline())
