"""Runner-only fixture backend for `console-refusal`, `session-ready`, and `shell-input`; injects no
input and holds no cross-call state, so two-output geometry crosses cases as declared fixtures.
"""
from __future__ import annotations

import json
import shlex

from .configuration import HOST_DESKTOP_TTY, HOST_DESKTOP_VT, HOST_SESSION_RECORD
from .core import require
from .fixture_backend import GuestFixtureBackend, capture_failure_diagnostics
from .full_shell_input_fixtures import NormalDesktop
from .full_shell_input_source import verify_a_console_is_not_a_parallel_graphical_session
from .journal import journal_snapshot, screen_captures
from .launch import (
    generation_application_arguments,
    launch_command,
    sibling_generation_artifact,
)
from .operation import operation_scope
from .privileged_dedicated_cores import PROBE as DEDICATED_CORE_PROBE
from .visual import bar_clock_is_drawn, bar_frame_rate_pixels, settle_frame
from .visual_constants import ACTION_OUTCOME_TIMEOUT
from .bar_clock import bar_clock_glyph_signature
from .wayland import plant_system_x_server_decoys
from .output_pointer_grid import verify_each_snapshot_grid_has_one_public_pointer_rectangle
import atomic_file


class GuestShellInputFixtures(GuestFixtureBackend):

    def __init__(self, guest, bridge, observations):
        self._init_backend(guest, bridge, observations)


    def verify_console_is_not_a_parallel_graphical_session(self, *, deadline):
        self._token.check()
        with operation_scope(deadline, guest=self._guest):
            verify_a_console_is_not_a_parallel_graphical_session(self._guest)

    def launch_normal_desktop(self, *, deadline):
        self._token.check()
        guest = self._guest
        with operation_scope(deadline, guest=guest):
            first = guest.ssh(launch_command(
                "/opt/seeddesk/seeddeskctl", "/opt/seeddesk/seeddesk",
                "/opt/seeddesk/seeddesk-desktop", guest.application_ids))
            normal_applications = generation_application_arguments(
                "/opt/seeddesk/seeddesk-desktop", guest.application_ids)
            normal_catalog = sibling_generation_artifact(
                "/opt/seeddesk/seeddesk-desktop", "app-catalog")
            require("Account SeedDesk runs requested build" in first.stdout, "normal launch did not report readiness",
                    "inspect VM journal", "journalctl -t seeddesk")
            require(guest.ssh("cat /sys/class/tty/tty0/active").stdout.strip() == "tty9",
                    "guest did not activate VT9", "inspect service and VT logs",
                    "cat /sys/class/tty/tty0/active")
            selected_host = json.loads(guest.ssh(f"sudo cat {HOST_SESSION_RECORD}").stdout)
            require(
                selected_host.get("uid") == 1000
                and selected_host.get("seat") == "seat0"
                and selected_host.get("tty") == HOST_DESKTOP_TTY
                and selected_host.get("vt") == HOST_DESKTOP_VT
                and selected_host.get("session_type") == "wayland"
                and isinstance(selected_host.get("id"), str)
                and bool(selected_host["id"])
                and isinstance(selected_host.get("leader"), int)
                and selected_host["leader"] > 1
                and isinstance(selected_host.get("leader_start_ticks"), int)
                and selected_host["leader_start_ticks"] > 0
                and "desktop" not in selected_host,
                f"launch did not persist one exact desktop-brand-independent graphical session: {selected_host!r}",
                "record the selected logind identity, locality, seat, type, VT, and leader process identity",
                f"sudo cat {HOST_SESSION_RECORD}; loginctl list-sessions",
            )
            connected_cards = guest.ssh(
                "for status in /sys/class/drm/card*-*/status; do "
                'test -f "$status" && grep -qx connected "$status" && '
                'basename "${status%/*}" | sed "s/-.*//"; '
                "done | sort -u").stdout.splitlines()
            require(len(connected_cards) == 2, "the mandatory full test did not expose two connected GPUs",
                    "restore both pinned virtio-gpu devices in the VM definition",
                    "ls -l /sys/class/drm && cat /sys/class/drm/card*-*/status")
            lifecycle_log = guest.ssh("sudo journalctl -t seeddesk --no-pager -o cat").stdout
            require('"event":"ready"' in lifecycle_log and '"devices":2' in lifecycle_log,
                    "SeedDesk did not make both discovered GPUs ready",
                    "inspect per-device DRM initialization and page flips",
                    "journalctl -t seeddesk -o cat")
            return NormalDesktop(lifecycle_log, normal_applications, normal_catalog)

    def snapshot_grid_has_one_public_pointer_rectangle(self, *, deadline):
        self._token.check()
        with operation_scope(deadline, guest=self._guest):
            verify_each_snapshot_grid_has_one_public_pointer_rectangle(self._guest)

    def plant_system_x_server_decoys(self, *, deadline):
        """Plant the machine X servers no started X server may reach."""
        self._token.check()
        with operation_scope(deadline, guest=self._guest):
            plant_system_x_server_decoys(self._guest)

    def screen_capture_baseline(self, *, deadline):
        self._token.check()
        with operation_scope(deadline, guest=self._guest):
            return len(screen_captures(journal_snapshot(self._guest)))

    def verify_privileged_dedicated_cores(self, *, deadline):
        self._token.check()
        with operation_scope(deadline, guest=self._guest) as bound:
            observed = self._guest.ssh("python3 -I -B -c " + shlex.quote(DEDICATED_CORE_PROBE)
                                       + " " + shlex.quote(str(bound.remaining)))
            require(observed.stdout.strip() == "hardened-dedicated-cores-ready",
                    "the installed fixed dedicated-core service did not prove its kernel operations",
                    "inspect the privileged service's unit, cgroup permissions and protected records",
                    "systemctl status seeddesk-privileged.service; journalctl -u seeddesk-privileged.service")

    def clock_advances_by_itself(self, *, deadline):
        self._token.check()
        guest = self._guest
        with operation_scope(deadline, guest=guest) as bound:
            clock_first = settle_frame(
                guest, "bar-clock-first", bar_clock_is_drawn,
                interval=0.25, deadline_seconds=min(ACTION_OUTCOME_TIMEOUT, bound.remaining))
            require(bar_clock_is_drawn(clock_first),
                    "the bar shows no clock text in its clock box",
                    "inspect the generation bar-clock composition and its glyph atlas",
                    f"open {clock_first}")
            require(bar_frame_rate_pixels(clock_first) > 5,
                    "the bar shows no frame-rate reading beside its clock",
                    "inspect the broker frame-statistics tick and the generation readout it feeds",
                    f"open {clock_first}")
            clock_advanced = settle_frame(
                guest, "bar-clock-advanced",
                lambda frame: bar_clock_is_drawn(frame) and bar_clock_glyph_signature(frame) != bar_clock_glyph_signature(clock_first),
                interval=0.4, deadline_seconds=min(ACTION_OUTCOME_TIMEOUT, bound.remaining))
            require(bar_clock_is_drawn(clock_advanced) and bar_clock_glyph_signature(clock_advanced) != bar_clock_glyph_signature(clock_first),
                    "the bar clock does not advance by itself",
                    "inspect the broker wall-clock tick source and clock event dispatch",
                    f"open {clock_first}; open {clock_advanced}")
            # One advance only proves the source fired once. A second advance is
            # what proves it keeps stepping second after second.
            clock_stepped = settle_frame(
                guest, "bar-clock-stepped",
                lambda frame: bar_clock_is_drawn(frame) and bar_clock_glyph_signature(frame) != bar_clock_glyph_signature(clock_advanced),
                interval=0.4, deadline_seconds=min(ACTION_OUTCOME_TIMEOUT, bound.remaining))
            require(bar_clock_is_drawn(clock_stepped) and bar_clock_glyph_signature(clock_stepped) != bar_clock_glyph_signature(clock_advanced),
                    "the bar clock advanced once and then stood still",
                    "inspect the deadline the broker wall-clock tick source re-arms with",
                    f"open {clock_advanced}; open {clock_stepped}")
            return clock_first


    def capture_failure(self, error, *, deadline):
        self._token.check()
        def capture_journal(diagnostics):
            journal = self._guest.ssh("sudo journalctl -t seeddesk --no-pager -o cat",
                                      check=False)
            atomic_file.write_text(self._guest.work / "full-shell-input-journal.txt",
                journal.stdout + journal.stderr)
            diagnostics["journal"] = "full-shell-input-journal.txt"
        capture_failure_diagnostics(
            self._guest, error, deadline,
            diagnostics_file="full-shell-input-diagnostics.json",
            frame_prefix="full-shell-input-failure",
            capture_frame=settle_frame,
            extra_steps=(("full shell-input journal unavailable", capture_journal),),
        )

    def retire_dependents(self, *, deadline):
        """Nothing to retire: the runner tears the disposable guest down whole."""
        self._token.check()
        deadline.check("retiring full shell-input dependent resources")

    def restore_resources(self, *, deadline):
        """Nothing to restore: this case owns no persistent guest state."""
        self._token.check()
        deadline.check("restoring full shell-input resources")
