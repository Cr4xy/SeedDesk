from __future__ import annotations

from pathlib import Path
import shlex
import time
from typing import TYPE_CHECKING

if TYPE_CHECKING:
    from .guest import Guest

from .margins import MarginKind, bounded_wait
from .core import require
from .journal import await_journal_event, journal_event_count, journal_events, journal_snapshot
from .keyboard import press_key, switch_display_vt
from .launch import launch_command
from .operation import current_deadline, event_seconds
from .media import await_recording_started, await_recording_ended
from .pointer import move_mouse_relative
from .screenshots import (
    open_snipping_tool,
    press_snipping_key,
)
from .session_logout import open_start_session_confirmation
from .visual import ppm_color_count, settle_frame
from .visual_constants import (
    ACTION_OUTCOME_TIMEOUT,
    DESKTOP_STATE_PATH,
    MENU_BAR_COLOR,
    SHUTDOWN_PROBE_ENTRY,
    SHUTDOWN_PROBE_ENTRY_PATH,
    SHUTDOWN_PROBE_PROMPT_COLOR,
    SHUTDOWN_PROBE_STATE,
)


def open_start_shutdown_confirmation(guest: Guest, name: str) -> Path:
    return open_start_session_confirmation(guest, name, "Shut down")


def settle_shutdown_probe_prompt(
    guest: Guest,
    name: str = "polite-shutdown-unsaved-prompt",
) -> Path:
    """
    Wait until the probe commits its unsaved-work frame.
    The probe writes `close-requested` before drawing/committing the replacement buffer, so that
    marker cannot serve as a presentation fence.
    """
    return settle_frame(
        guest,
        name,
        lambda frame: ppm_color_count(
            frame, SHUTDOWN_PROBE_PROMPT_COLOR, tolerance=2
        )
        > 10_000,
        interval=0.1,
        deadline_seconds=ACTION_OUTCOME_TIMEOUT,
    )


def verify_polite_start_shutdown(guest: Guest, *, recording_factory, recording_finish) -> None:
    """
    Exercise polite shutdown end-to-end (confirmation/cancel policy is covered in headless tests):
    client gets one `xdg_toplevel` close, rejects GNOME EndSession until `S` saves, and the active
    recording finishes while blocked.
    Observe final poweroff by waiting for QEMU rather than racing the disappearing guest with
    another SSH request.
    """
    guest.ssh(
        f"sudo rm -rf {SHUTDOWN_PROBE_STATE}; "
        f"printf %s {shlex.quote(SHUTDOWN_PROBE_ENTRY)} | "
        f"sudo tee {SHUTDOWN_PROBE_ENTRY_PATH}"
        " > /dev/null; "
        # Earlier display-arrangement coverage deliberately leaves a scaled
        # store. This check uses the default 100% geometry so its real-pointer
        # footer target remains independent of that earlier scenario.
        f"rm -f {DESKTOP_STATE_PATH}"
    )
    guest.ssh(
        launch_command(
            "/opt/seeddesk/seeddeskctl",
            "/opt/seeddesk/seeddesk",
            "/opt/seeddesk/seeddesk-desktop",
            guest.application_ids,
        )
    )
    switch_display_vt(guest, "ctrl-alt-f9")
    up = settle_frame(
        guest,
        "polite-shutdown-session",
        lambda frame: ppm_color_count(frame, MENU_BAR_COLOR, tolerance=2) > 5000,
        interval=0.3,
        deadline_seconds=30.0,
    )
    require(
        ppm_color_count(up, MENU_BAR_COLOR, tolerance=2) > 5000,
        "the polite-shutdown session drew no Start bar",
        "start the desktop before exercising its Start shutdown action",
        f"open {up}; journalctl -t seeddesk -o cat",
    )

    recorder = recording_factory(deadline=current_deadline())

    from .interactive import observe_new_launch_from_menu
    _, ready = observe_new_launch_from_menu(guest, "shutdown probe", "desktop-entry", seconds=30,
        ready=lambda instance: guest.ssh(
            f"test -f {SHUTDOWN_PROBE_STATE}/inhibitor-ready", check=False).returncode == 0)
    require(
        ready,
        "the ordinary shutdown client never acquired its standard inhibitor and participant",
        "inspect the private portal and GNOME session-manager activation",
        f"cat {SHUTDOWN_PROBE_STATE}/bus-error; journalctl -t seeddesk -o cat",
    )

    videos = "/home/seedtest/Videos"
    videos_before = set(guest.ssh(f"ls {videos} 2>/dev/null || true").stdout.split())
    # Baselines and waits must share the follower's retained history, even
    # when journald has already rotated away records the follower still has.
    journal = journal_snapshot(guest)
    starts_before = len(journal_events(journal, "capture_stream_started"))
    ends_before = len(journal_events(journal, "capture_stream_ended"))
    jobs_before = journal_event_count(
        journal, "background_job_ended", application_id="recording-saver"
    )
    recorder.prepare_capture(current_deadline())
    open_snipping_tool(guest)
    # Six selects Video; five would leave the tool in Picture mode and make
    # the following Window selection copy one frame instead of starting the
    # capture stream whose lifetime must block shutdown below.
    press_snipping_key(guest, "6")
    press_snipping_key(guest, "2")
    press_snipping_key(guest, "ret")
    # Require the actual encoder's first packet, tied to this capture launch,
    # before the shutdown action can interrupt or finish the writer.
    started = await_recording_started(guest, starts_before, recorder=recorder)
    move_mouse_relative(guest, 120, 80)
    time.sleep(0.3)
    move_mouse_relative(guest, -120, -80)

    confirmation = open_start_shutdown_confirmation(guest, "polite-shutdown-confirm")
    require(
        guest.ssh(
            f"test ! -e {SHUTDOWN_PROBE_STATE}/close-requested", check=False
        ).returncode == 0,
        "the Start-menu action asked the client before explicit confirmation",
        "begin polite shutdown with confirmation before ending the real recording",
        f"open {confirmation}",
    )
    # Cancel is the safe default. Right selects Shut down and Return is the
    # explicit consent that begins close, capture, and end-session requests.
    press_key(guest, "right")
    press_key(guest, "ret")
    shutdown_client_blocked = (
        f"test -f {SHUTDOWN_PROBE_STATE}/close-requested -a "
        f"-f {SHUTDOWN_PROBE_STATE}/query-rejected"
    )
    with bounded_wait(MarginKind.GUEST_PATH,
                      event_seconds(ACTION_OUTCOME_TIMEOUT, "the unsaved-work prompt and the rejected query")) as wait:
        while not wait.expired:
            if guest.ssh(shutdown_client_blocked, check=False).returncode == 0:
                wait.matched = True
                break
            time.sleep(0.1)
    require(
        guest.ssh(shutdown_client_blocked, check=False).returncode == 0,
        "the confirmed shutdown did not produce both an unsaved-work prompt and a rejected query",
        "send one standard close and let the registered client answer QueryEndSession",
        f"cat {SHUTDOWN_PROBE_STATE}/bus-error; journalctl -t seeddesk -o cat",
    )
    prompt = settle_shutdown_probe_prompt(guest)
    require(
        ppm_color_count(prompt, SHUTDOWN_PROBE_PROMPT_COLOR, tolerance=2) > 10_000,
        "shutdown progress covered or removed the ordinary client's unsaved-work prompt",
        "keep the status surface below applications and preserve client focus",
        f"open {prompt}",
    )

    await_recording_ended(guest, started, ends_before, recorder=recorder)
    saved = await_journal_event(
        guest, "background_job_ended", jobs_before + 1,
        application_id="recording-saver",
    )
    require(
        len(saved) > jobs_before
        and saved[-1].get("application_id") == "recording-saver"
        and saved[-1].get("outcome") == "completed",
        f"polite shutdown's recording saver ended as "
        f"{saved[-1].get('outcome') if len(saved) > jobs_before else 'nothing'}",
        "finish the encoder's bounded background job while the inhibitor keeps the guest alive",
        "journalctl -t seeddesk -o cat; ls -la /home/seedtest/.local/state/seeddesk/recordings",
    )
    written = sorted(
        set(guest.ssh(f"ls {videos} 2>/dev/null || true").stdout.split())
        - videos_before
    )
    recording = f"{videos}/{written[0]}" if len(written) == 1 else ""
    playable = guest.ssh(
        f"ffprobe -v error -select_streams v:0 -show_entries stream=codec_name "
        f"-of default=noprint_wrappers=1:nokey=1 {shlex.quote(recording)}",
        check=False,
    )
    require(
        len(written) == 1
        and written[0].endswith(".mp4")
        and playable.returncode == 0
        and playable.stdout.strip() == "h264"
        and guest.ssh(
            "/opt/seeddesk/account-session active", check=False
        ).returncode
        == 0,
        f"recording finalization left {written!r} and ffprobe said {playable.stdout!r}",
        "finish the encoder before accepting shutdown, while the inhibitor keeps the guest alive",
        f"ls -l {videos}; journalctl -t seeddesk -o cat",
    )

    # Do not release the inhibitor or restore aliases while any retained
    # recorder/saver birth is still present, including an original zombie.
    recording_finish(recording, deadline=current_deadline())

    # Pressing `s` on the focused prompt releases the inhibitor, updates the query answer, accepts
    # EndSession, and closes the window.
    # Intentionally issues no further guest SSH request after `s` powers the machine off.
    press_key(guest, "s")
    guest.await_guest_poweroff()
