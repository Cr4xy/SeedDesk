"""Backend owner of the disposable VKMS session and CRTC CRC stream (guest paths stay internal).
Intentionally omits input-service checks (enforced by test_vm_harness on
vm_config.graphics_arguments and provisioning.runtime_setup_command) and explicit-sync checks (VKMS
names no render device; covered in full media-hardware).
"""
from __future__ import annotations

import re
import uuid

from .causal_wait import await_condition
from .core import require
from .fixture_backend import GuestFixtureBackend, capture_failure_notes, raise_cleanup_failures
from .focused_vkms_fixtures import RenderingSession
from .focused_vkms_crc import OwnedCrcReader
from .frame_observation import OutputFrameObserver
from .launch import (
    inotify_instance_limit,
    launch_command,
    verify_the_session_left_enough_inotify_instances,
)
from .operation import StaleObservation, operation_scope
from .visual_constants import TRUSTED_CONTROLLER_PATH
from .wayland import (
    verify_a_render_device_decision_was_recorded,
)
import atomic_file


class GuestRenderingFixtures(GuestFixtureBackend):

    def __init__(self, guest, bridge):
        self._init_backend(guest, bridge)
        self._session = None
        self._crc_reader = None
        self._output = None
        self._frame_baseline = None
        self._scanout = None
        self._session_started = False


    def prepare(self, *, deadline):
        self._token.check()
        if self._session is not None or self._retired:
            raise RuntimeError("the VKMS rendering fixture is already allocated or retired")
        guest = self._guest
        with operation_scope(deadline, guest=guest):
            # Select the CRC stream from the broker's actual scanout identity, never a debugfs
            # first-match search. A non-connected writeback connector may be last in sysfs: ignore
            # its status for shell exit while still failing the census if any read fails.
            connected_output = guest.ssh(
                "set -eu; for connector in /sys/class/drm/card*-*; do "
                'test -e "$connector" || continue; '
                'status=$(cat "$connector/status"); '
                'case "$status" in '
                'connected) basename "$connector";; '
                'disconnected|unknown) ;; '
                '*) exit 1;; '
                "esac; done",
                check=False,
            )
            # Writeback is a capture endpoint, not a display. Validate the
            # complete connected census before excluding only that exact type.
            # Keep the full sysfs name for the later broker/CRTC binding.
            connected = connected_output.stdout.splitlines()
            kinds = [re.fullmatch(
                r"card(?:0|[1-9][0-9]*)-(?P<kind>[A-Za-z][A-Za-z0-9]*(?:-[A-Za-z0-9]+)*)-[1-9][0-9]*",
                name) for name in connected]
            outputs = [name for name, kind in zip(connected, kinds)
                       if kind is not None and kind["kind"] != "Writeback"]
            require(
                connected_output.returncode == 0 and all(kinds) and len(outputs) == 1,
                "VKMS exposes no unique connected output "
                f"(query status {connected_output.returncode}, "
                f"matches {connected_output.stdout[:1024]!r})",
                "install the pinned guest kernel modules and load vkms",
                "ls -l /sys/class/drm && cat /sys/class/drm/*/status",
            )
            guest.ssh("sudo mount -t debugfs debugfs /sys/kernel/debug || true")
            # The guest setup installed the fixed host package. Read before
            # launch to hold the broker's read-only report to that value.
            inotify_before = inotify_instance_limit(guest)
            # From here a session exists to stop even if a later proof fails.
            self._session_started = True
            guest.ssh(launch_command(
                "/opt/seeddesk/seeddeskctl", "/opt/seeddesk/seeddesk",
                "/opt/seeddesk/seeddesk-desktop", guest.application_ids))
            self._bridge.session_restarted()
            verify_the_session_left_enough_inotify_instances(guest, inotify_before)
            # VKMS drives displays and renders nothing, so the broker must refuse to name a render
            # device rather than expose an unopenable one; full-layer tests cover render nodes and
            # the explicit-sync decision that follows a named device.
            verify_a_render_device_decision_was_recorded(guest)
            # Broker output names retain the DRM card prefix from sysfs.
            self._output = OutputFrameObserver(guest, outputs[0])

            def scanout():
                baseline = self._output.baseline(deadline)
                frame = self._output.last[1]
                return (baseline, frame) if frame is not None and frame.kind == "scanout" else None

            baseline, frame = await_condition(
                scanout, lambda value: value is not None,
                boundary="the VKMS output publishing its actual scanout device and CRTC",
                seconds=deadline.remaining, interval=0.2)
            self._frame_baseline = baseline
            self._scanout = {key: getattr(frame, key) for key in ("device", "connector", "crtc")}
            # Register cleanup custody before any helper can open CRC data.
            self._crc_reader = OwnedCrcReader(guest, self._scanout)
        self._session = RenderingSession(uuid.uuid4().hex)
        return self._session

    def require_session(self, session):
        self._require_session_of(
            session, RenderingSession, "this VKMS rendering session is not the live fixture allocation"
        )


    def crc_baseline(self, session, deadline):
        """Fence queued reader records before the pointer is dispatched once."""
        self.require_session(session)
        self._require_scanout(deadline)
        self._crc_reader.start(deadline)
        return self._crc_reader.baseline(deadline)

    def require_crc_advanced(self, session, baseline, deadline):
        """Require a later distinct checksum after baseline fence without claiming input causation:
        pending KMS composition or unrelated repaints can arrive later, so exact
        input-to-presented-frame-to-CRC mapping remains unproved.
        """
        self.require_session(session)
        self._require_scanout(deadline)
        result = self._crc_reader.changed(baseline, deadline)
        self._require_scanout(deadline)
        self._crc_reader.close(deadline)
        return result

    def _require_scanout(self, deadline):
        current = self._output.baseline(deadline)
        frame = self._output.last[1]
        if (current.session != self._frame_baseline.session
                or current.incarnation != self._frame_baseline.incarnation
                or frame is None or frame.kind != "scanout"
                or {key: getattr(frame, key) for key in self._scanout} != self._scanout):
            raise StaleObservation("the CRC stream's observed scanout lifetime changed")


    def capture_failure(self, error, *, deadline):
        self._token.check()
        def capture_journal():
            evidence = self._guest.ssh(
                "sudo journalctl -t seeddesk --no-pager -o cat | tail -c 32768",
                check=False,
            )
            atomic_file.write_text(self._guest.work / "rendering-fixture-journal.txt",
                evidence.stdout + evidence.stderr)
        with operation_scope(deadline, guest=self._guest):
            capture_failure_notes(error, (("VKMS rendering journal unavailable", capture_journal),))


    def retire_dependents(self, *, deadline):
        if self._crc_reader is not None:
            self._crc_reader.retire(deadline)

    def restore_resources(self, *, deadline):
        self._check_not_retired("the VKMS rendering fixture was already retired")
        # Cleanup remains available after an expired observation or lost reply.
        errors = []
        try:
            self.retire_dependents(deadline=deadline.cap(deadline.remaining / 2, dilate=False))
        except BaseException as error:
            errors.append(error)
        try:
            with operation_scope(deadline, guest=self._guest):
                if self._session_started:
                    self._guest.ssh("sudo " + TRUSTED_CONTROLLER_PATH + " stop")
                    self._session_started = False
        except BaseException as error:
            errors.append(error)
        raise_cleanup_failures(errors, note_prefix="VKMS cleanup also failed: ")
        self._retired = True
