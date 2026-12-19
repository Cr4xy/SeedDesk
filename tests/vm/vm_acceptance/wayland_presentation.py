from __future__ import annotations

import contextlib
import json
import re
import shlex
import private_directories
import time
from typing import TYPE_CHECKING

if TYPE_CHECKING:
    from .guest import Guest

from .margins import MarginKind, bounded_wait
from .operation import event_seconds, suspend_operation
from .core import require
from .journal import wait_for_guest_path, wait_for_journal
from .launch import launch_command
from .pointer import latest_wayland_socket
from .visual import ppm_color_count
from .visual_constants import ACTION_OUTCOME_TIMEOUT, TRUSTED_CONTROLLER_PATH


def verify_ordered_wayland_presentation(guest: Guest) -> None:
    """
    Unbinds the 2nd GPU driver (QEMU marks `virtio-gpu-pci` non-hotpluggable, blocking `device_del`)
    so SeedDesk publishes DMA-BUF on 1 GPU via the real KMS/renderer path after other checks finish.
    Proves explicit acquire sync (blue -> stale-red buffer behind unsignalled sync point painted
    green before signal -> stays blue then turns green) and `wp_presentation` KMS timing; pointer
    stall is in `compositor::headless::pointer`.
    """
    def connected_cards() -> list[str]:
        return guest.ssh(
            "for status in /sys/class/drm/card*-*/status; do "
            'test -f "$status" && grep -qx connected "$status" && '
            'basename "${status%/*}" | sed "s/-.*//"; '
            "done | sort -Vu"
        ).stdout.splitlines()

    cards = connected_cards()
    require(
        len(cards) == 2
        and all(re.fullmatch(r"card[0-9]+", card) is not None for card in cards),
        f"the focused presentation check found unexpected DRM cards: {cards}",
        "retain exactly two ordinary connected DRM cards until the final one-GPU check",
        "ls -l /sys/class/drm && cat /sys/class/drm/card*-*/status",
    )
    card = cards[-1]
    unbind = (
        "set -eu\n"
        f"card={shlex.quote(card)}\n"
        "device_path=$(readlink -f \"/sys/class/drm/$card/device\")\n"
        "device=${device_path##*/}\n"
        "driver=$(readlink -f \"$device_path/driver\")\n"
        "test -n \"$device\" && test -n \"$driver\"\n"
        "printf '%s' \"$device\" > \"$driver/unbind\"\n"  # atomic-write: exempt a sysfs driver unbind file
        "printf '%s\\n' \"$card\"\n"
    )
    unbound = guest.ssh(f"sudo sh -c {shlex.quote(unbind)}", check=False)
    require(
        unbound.returncode == 0,
        "the focused presentation check could not unbind its second test GPU: "
        f"{unbound.stdout} {unbound.stderr}",
        "unbind the last connected DRM card only after every two-GPU assertion has finished",
        "ls -l /sys/class/drm /sys/class/drm/card*/device/driver",
    )
    one_gpu = False
    with bounded_wait(MarginKind.DEVICE_STATE, event_seconds(ACTION_OUTCOME_TIMEOUT, "one connected GPU")) as wait:
        while not wait.expired:
            cards = connected_cards()
            if len(cards) == 1:
                one_gpu = True
                wait.matched = True
                break
            time.sleep(0.1)
    require(
        one_gpu,
        "the focused presentation check did not settle on exactly one connected GPU",
        "complete the second DRM device's driver unbind before restarting SeedDesk",
        "ls -l /sys/class/drm && cat /sys/class/drm/card*-*/status",
    )

    before = guest.ssh("sudo journalctl -t seeddesk --no-pager -o cat").stdout
    started = guest.ssh(
        launch_command(
            "/opt/seeddesk/seeddeskctl",
            "/opt/seeddesk/seeddesk",
            "/opt/seeddesk/seeddesk-desktop",
            guest.application_ids,
        )
    )
    require(
        "Account SeedDesk runs requested build" in started.stdout,
        "the focused presentation session did not become ready",
        "inspect single-GPU DRM initialization",
        "journalctl -t seeddesk -o cat",
    )
    journal, protocols_ready = wait_for_journal(
        guest,
        before,
        lambda log: log.count('"event":"dmabuf_global_published"')
        > before.count('"event":"dmabuf_global_published"')
        and log.count('"event":"explicit_sync_global_published"')
        > before.count('"event":"explicit_sync_global_published"')
        and log.count('"event":"presentation_global_published"')
        > before.count('"event":"presentation_global_published"'),
        15,
    )
    require(
        protocols_ready,
        "the single-GPU session did not publish DMA-BUF, explicit-sync, and presentation globals",
        "advertise each protocol only after its one import device and monotonic clock are ready",
        "journalctl -t seeddesk -o cat | grep -E 'dmabuf_global|explicit_sync_global|presentation_global'",
    )

    socket_path = latest_wayland_socket(guest)
    state = "/tmp/seeddesk-wayland-probe"
    guest.ssh(
        f"sudo rm -rf {state}; "
        "sudo sh -c " + shlex.quote(private_directories.private_directory_command(state, owner="seedtest:seedtest"))
    )
    probe = (
        f"env XDG_RUNTIME_DIR={shlex.quote(str(socket_path.parent))} "
        f"WAYLAND_DISPLAY={shlex.quote(socket_path.name)} "
        "/opt/seeddesk/seeddesk-wayland-probe "
        f"--state-directory {state}; "
        "status=$?; printf '%s\\n' \"$status\" > "
        f"{state}/status.new && mv -- {state}/status.new {state}/status"
    )
    guest.ssh(
        "sudo -u seedtest sh -c "
        f"{shlex.quote(probe)} > {state}/probe.log 2>&1 < /dev/null &"  # atomic-write: exempt live probe log, read only as a diagnostic
    )

    blocked = wait_for_guest_path(
        guest,
        f"{state}/acquire-blocked",
        present=True,
        seconds=15,
        stop_path=f"{state}/status",
        interval=0.05,
    )
    # A miss may have spent what was left of the operation; the probe's log is
    # then its evidence, read outside it.
    with contextlib.nullcontext() if blocked else suspend_operation():
        probe_log = guest.ssh(f"cat {state}/probe.log", check=False).stdout
    require(
        blocked,
        f"the ordered-presentation probe never reached its delayed acquire point: {probe_log}",
        "commit the second DMA-BUF with an unsignalled linux-drm-syncobj acquire point",
        f"cat {state}/probe.log; journalctl -t seeddesk -o cat",
    )

    while_blocked = guest.work / "wayland-acquire-blocked.ppm"
    guest.hmp(f"screendump {while_blocked}")
    blocked_blue = ppm_color_count(while_blocked, (0, 0, 255), tolerance=2)
    blocked_red = ppm_color_count(while_blocked, (255, 0, 0), tolerance=2)
    require(
        blocked_blue > 10_000 and blocked_red < 500,
        f"an unsignalled acquire point showed {blocked_red} stale-red pixels and only "
        f"{blocked_blue} pixels from the previously presented blue frame",
        "hold the surface commit until its explicit acquire point signals",
        f"open {while_blocked}; cat {state}/probe.log; journalctl -t seeddesk -o cat",
    )
    guest.ssh(f"touch {state}/signal-acquire")

    complete = wait_for_guest_path(
        guest,
        f"{state}/complete.json",
        present=True,
        seconds=15,
        stop_path=f"{state}/status",
        interval=0.05,
    )
    with contextlib.nullcontext() if complete else suspend_operation():
        probe_log = guest.ssh(f"cat {state}/probe.log", check=False).stdout
    require(
        complete,
        f"the ordered-presentation probe did not present its signalled frame: {probe_log}",
        "apply the blocked commit after its acquire point and complete feedback at page flip",
        f"cat {state}/probe.log; journalctl -t seeddesk -o cat",
    )
    report = json.loads(guest.ssh(f"cat {state}/complete.json").stdout)
    feedback = report.get("feedback", [])
    require(
        report.get("clock_id") == 1
        and len(feedback) == 2
        and all(int(item.get("refresh_ns", 0)) > 0 for item in feedback)
        and int(feedback[1].get("sequence", 0))
        > int(feedback[0].get("sequence", 0)),
        f"presentation feedback did not carry CLOCK_MONOTONIC, advancing sequences, and refresh: {report}",
        "complete wp_presentation from DRM page-flip metadata and the output mode",
        f"cat {state}/complete.json; journalctl -t seeddesk -o cat",
    )

    after_signal = guest.work / "wayland-acquire-signalled.ppm"
    guest.hmp(f"screendump {after_signal}")
    ready_green = ppm_color_count(after_signal, (0, 255, 0), tolerance=2)
    stale_red = ppm_color_count(after_signal, (255, 0, 0), tolerance=2)
    require(
        ready_green > 10_000 and stale_red < 500,
        f"the signalled frame showed {ready_green} ready-green pixels and {stale_red} stale-red pixels",
        "sample the DMA-BUF only after its acquire point, then preserve that ordering through scanout",
        f"open {after_signal}; open {while_blocked}; cat {state}/probe.log",
    )
    # The probe keeps its window mapped until the screenshot above is taken.
    guest.ssh(f"touch {state}/capture-complete")

    exited = wait_for_guest_path(
        guest,
        f"{state}/status",
        present=True,
        seconds=ACTION_OUTCOME_TIMEOUT,
        interval=0.05,
    )
    with contextlib.nullcontext() if exited else suspend_operation():
        status = guest.ssh(f"cat {state}/status", check=False).stdout.strip()
        probe_log = guest.ssh(f"cat {state}/probe.log", check=False).stdout
    require(
        status == "0",
        f"the ordered-presentation probe exited with {status!r}: {probe_log}",
        "keep the explicit-sync and presentation connection protocol-correct through teardown",
        f"cat {state}/probe.log; journalctl -t seeddesk -o cat",
    )
    guest.ssh(f"sudo {TRUSTED_CONTROLLER_PATH} stop")
