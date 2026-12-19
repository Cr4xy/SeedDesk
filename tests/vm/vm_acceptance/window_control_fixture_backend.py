"""
Runner-owned fixture backend behind window-control's Guest-free facade.
Physical input is never issued here; it belongs to window_control_experiments.
"""
from __future__ import annotations

import base64
import json
from pathlib import Path
import re
import shlex
from contextlib import contextmanager, suppress
from urllib.parse import urlsplit

from portal_client import decode_png_rgb
from fake_mcp import window_control_busy

from .causal_wait import await_condition
from .configuration import CODEX_CHAT_MODEL, ROOT
from .core import require
from .fixture_backend import GuestFixtureBackend, run_cleanup_steps
from .interactive import semantic_ui_inventory, wait_inventory_node
from .journal import (
    journal_snapshot,
    wait_for_guest_path,
    wait_for_journal,
)
from .mutator_session import launch_mutator_session
from .margins import MarginKind, bounded_wait
from .media import x_clipboard
from .clipboard_payload import x11_clipboard_png
from .operation import Deadline, operation_scope
from .scheduling import DelayLane, sleep_for
from .takeover_latency import measure_browser
from .ui_outcomes import WindowRef
from .visual import bar_clock_is_drawn, settle_frame
from .visual_constants import ACTION_OUTCOME_TIMEOUT
from .xwayland import running_xwayland_displays
from .window_control_fixtures import (
    CAPTURE_PATH,
    CHOOSER_STATE,
    EXIT_MARKER,
    INPUT_CLIENT_LOG,
    INPUT_CLIENT_SCRIPT,
    PRIVATE_PASTE,
    READY_MARKER,
    REQUEST_PATH,
    RESPONSE_PATH,
    WINDOW_CONTROL_PROJECT,
    X11_DIR,
    WindowControlSession,
)
import atomic_file


def typed(expected: str, failure: str, *, since: str = ""):
    """Predicate for key-by-key typed text: prefixes of `expected` past `since` stay pending; any
    divergent text fails immediately rather than waiting out the deadline.
    """
    def arrived(state: dict) -> bool:
        text = state["text"]
        if text == expected:
            return True
        if expected.startswith(text) and text.startswith(since):
            return False
        raise RuntimeError(f"{failure}: the client holds {text!r} where {expected!r} was sent")
    return arrived


def browser_event(before: dict, predicate, description: str):
    """Require a fresh callback from the same server-issued document."""
    load = before.get("load")
    serial = before.get("serial")
    if not isinstance(load, str) or type(serial) is not int or not before.get("ready"):
        raise RuntimeError(f"{description}: no initialized browser document")

    def arrived(state: dict) -> bool:
        if state.get("load") != load or state.get("location") != before.get("location"):
            raise RuntimeError(f"{description}: the browser document changed")
        return (type(state.get("serial")) is int and state["serial"] > serial
                and predicate(state))
    return arrived


def browser_focus_target(width, height, pixels, *, field, scale):
    """Locate only the fixed fixture document by its complete cream perimeter and click patch, never
    browser chrome; split or clipped paint does not authorize input.
    """
    background = bytes((248, 240, 220))
    spans = []
    for y in range(height):
        row = pixels[y * width * 3:(y + 1) * width * 3]
        left, right = row.find(background), row.rfind(background)
        while left >= 0 and left % 3:
            left = row.find(background, left + 1)
        while right >= 0 and right % 3:
            right = row.rfind(background, 0, right)
        if left >= 0:
            spans.append((left // 3, right // 3, y))
    if not spans:
        return None
    left, right = min(row[0] for row in spans), max(row[1] for row in spans)
    top, bottom = spans[0][2], spans[-1][2]
    corner = 0 if field else round(120 * scale)
    if (right - left < round((600 if field else 200) * scale)
            or bottom - top < round((60 if field else 120) * scale)):
        return None

    def pixel(x, y):
        offset = (y * width + x) * 3
        return pixels[offset:offset + 3]

    if (any(pixel(left, y) != background for y in range(top + corner, bottom + 1))
            or any(pixel(right, y) != background for y in range(top, bottom + 1))
            or any(pixel(x, top) != background for x in range(left + corner, right + 1))
            or any(pixel(x, bottom) != background for x in range(left, right + 1))):
        return None
    # The right side of this fixture's field stays clear of its bounded text.
    # A chrome shadow may cover the first background rows: the white patch
    # must still positively place this point inside the actual field.
    x = left + round((500 if field else 200) * scale)
    y = top + round((40 if field else 60) * scale)
    radius = max(1, round(3 * scale))
    color = bytes((255, 255, 255)) if field else background
    if (x + radius > right or y + radius > bottom
            or any(pixel(px, py) != color
                   for py in range(y - radius, y + radius + 1)
                   for px in range(x - radius, x + radius + 1))):
        return None
    return x, y


class GuestWindowControlFixtures(GuestFixtureBackend):

    def __init__(self, guest, bridge, observations, executor, receivers):
        self._init_backend(guest, bridge, observations, executor, receivers, with_token=False)
        self._request_id = 0
        self._failed = False
        self._project_root = None
        self._fault = False
        self._processes = ()
        self._checkpoints = []
        self._terminals = {}
        self._pastes = []
        self._last_client_observation = None
        self._relative_motion_evidence = None
        self._provider_state = None


    def _pace(self, deadline: Deadline, seconds: float = 0.1) -> None:
        sleep_for(min(seconds, deadline.remaining), lane=DelayLane.OBSERVATION, deadline=deadline)

    def _write_request(self, payload: dict) -> None:
        text = json.dumps(payload)
        request = self._wire_path(REQUEST_PATH)
        self._guest.ssh(
            f"printf %s {shlex.quote(text)} > {request}.tmp && mv {request}.tmp {request}"
        )

    def _wire_path(self, path: str) -> str:
        if self._provider_state is None:
            raise RuntimeError("the window-control provider profile is not prepared")
        return f"{self._provider_state}/{Path(path).name}"

    def prepare_wire(self, project: str, identity: str) -> None:
        if re.fullmatch(r"[0-9a-f]{32}", identity) is None:
            raise ValueError("the window-control wire needs its exact chat identity")
        # This fresh project is a clone with its own common Git directory.
        # The host coordinates through this chat's retained native profile;
        # the provider sees it mounted at CODEX_HOME inside its namespace.
        self._provider_state = (f"{project}/.git/seeddesk/mutator-provider-state/"
                                f"{identity}/{CODEX_CHAT_MODEL}")
        paths = (self._wire_path(path) for path in (REQUEST_PATH, RESPONSE_PATH, READY_MARKER))
        self._guest.ssh("rm -f " + " ".join(shlex.quote(path) for path in paths))


    def prepare(self, *, latency: bool, deadline: Deadline, fault: bool = False) -> WindowControlSession:
        """Start an independent project so this case needs no conversation history."""
        from .provisioning import fake_provider_settings_command

        if type(fault) is not bool or fault and latency:
            raise ValueError("only the acceptance cancellation witness selects the fault bundle")
        project = WINDOW_CONTROL_PROJECT + ("-cp" if fault else "")
        with operation_scope(deadline, guest=self._guest) as bound:
            self._guest.ssh(f"git clone --no-hardlinks /home/seedtest/SeedDesk {project}")
            # Providers are per-project and start disabled, so a project this
            # case clones for itself offers none and (+) New Chat opens Settings
            # rather than the picker. Opting in is the person's explicit setup.
            self._guest.ssh(fake_provider_settings_command(project))
            # An earlier case may still hold VT9, causing a bare launch to refuse with "tty9 is on
            # screen rather than tty6"; the layer's launch stops any running session, waits for the
            # guest to return, and proves readiness and VT9 afterwards.
            if fault:
                retired = None
                if self._project_root is not None:
                    # A session this case already ran must be wholly gone
                    # before the fault bundle launches, so none of its
                    # processes can be mistaken for the fault build's own.
                    from .mutator_process import capture_mutator_session, wait_for_process_births_gone
                    prior = capture_mutator_session(self._guest, project_root=self._project_root, deadline=bound)
                    terminal_processes = {process for terminal in self._terminals.values()
                        for process in (terminal.instance.process, terminal.instance.client_process)
                        if process is not None}
                    owned = tuple(set(self._processes) | set(prior.processes) | terminal_processes)
                    self._bridge.retire_dependents(bound)
                    def retired():
                        if not wait_for_process_births_gone(self._guest, owned, deadline=bound):
                            raise RuntimeError("ordinary provider tree survived before fault-bundle launch")
                launch_mutator_session(self._guest, project_root=project, fault=True, retire_previous=retired)
            else:
                launch_mutator_session(self._guest, project_root=project)
            self._bridge.session_restarted()
            self._terminals.clear()
            self._project_root = project
            self._fault = fault
            self._processes = ()
            self._provider_state = None
            settle_frame(self._guest, "window-control-bar", bar_clock_is_drawn,
                interval=0.25, deadline_seconds=min(ACTION_OUTCOME_TIMEOUT, bound.remaining))
        return WindowControlSession(project_root=project)

    def await_ready(self, *, deadline: Deadline) -> str:
        with operation_scope(deadline, guest=self._guest) as bound:
            require(wait_for_guest_path(self._guest, self._wire_path(READY_MARKER), present=True,
                                        seconds=bound.remaining),
                "the existing sandbox did not start its window-control fixture",
                "inspect the provider and MCP portal", "journalctl -t seeddesk -o cat")
            from .mutator_process import capture_mutator_session
            forest = capture_mutator_session(self._guest, project_root=self._project_root, deadline=bound)
            self._processes = forest.processes
            return journal_snapshot(self._guest)

    def _reply(self, request_id):
        raw = self._guest.ssh(f"cat {self._wire_path(RESPONSE_PATH)}", check=False)
        try:
            reply = json.loads(raw.stdout)
            return reply["result"]["call"] if reply["id"] == request_id else None
        except (ValueError, KeyError):
            return None

    def cancel_observation(self, info, physical_press, *, deadline):
        if not self._fault:
            raise RuntimeError("held cancellation requires the separately selected fault bundle")
        from .window_control_checkpoint import ObservationCheckpoint
        with operation_scope(deadline, guest=self._guest) as bound:
            state = self.wait_status(lambda state: state.get("phase") == "active", deadline=bound)
            checkpoint = ObservationCheckpoint(self._guest, state, info, self._processes)
            self._checkpoints.append(checkpoint)
            checkpoint.arm(deadline=bound)
            result = self.exchange({"operation": "sequence", "window": info["window"],
                "geometry": info["geometry"], "steps": [], "observe_timeout_ms": 5000,
                "fault_checkpoint": checkpoint.request},
                during=lambda: checkpoint.interrupt(lambda: self._reply(self._request_id),
                    physical_press, deadline=bound), deadline=bound)
            require(checkpoint.admitted and checkpoint.released,
                "the window sequence never reached its held observation baseline",
                "require exact admission before physical cancellation", "inspect checkpoint receipts")
            checkpoint.retire(deadline=bound)
            return result

    def prepare_cancellation(self, info, path, url, *, deadline):
        with operation_scope(deadline, guest=self._guest) as bound:
            self._navigate(info, path, url + "quiet", bound)

    def exchange(self, arguments: dict, *, retry_busy: bool = True, during=None,
                 deadline: Deadline) -> dict:
        """
        Drive one MCP call via the request/response files (fixture control, not input transport).
        Retries only pre-start busy refusals from a host status refresh on the same deadline, never
        operations with unknown results.
        """
        with operation_scope(deadline, guest=self._guest) as bound:
            def dispatch():
                self._request_id += 1
                self._write_request({"id": self._request_id, "arguments": arguments})
                if during is not None:
                    during()
            dispatch()
            with bounded_wait(MarginKind.GUEST_FILE, bound.remaining) as wait:
                while not wait.expired:
                    bound.check("the window-control MCP operation")
                    raw = self._guest.ssh(f"cat {self._wire_path(RESPONSE_PATH)}", check=False)
                    try:
                        reply = json.loads(raw.stdout)
                        if reply["id"] == self._request_id:
                            result = reply["result"]["call"]
                            # Retain the exchange as the wire carried it, before the
                            # host-side capture path is added to the result below:
                            # that path is a Path, and the wire never held it.
                            with (self._guest.work / "window-control-exchanges.jsonl").open(
                                    "a", encoding="utf-8") as log:
                                log.write(json.dumps({"request": arguments, "reply": reply}, sort_keys=True) + "\n")
                            if result["image_bytes"]:
                                encoded = self._guest.ssh(f"base64 -w 0 {self._wire_path(CAPTURE_PATH)}").stdout
                                atomic_file.write_bytes(self._guest.work / f"window-control-capture-{self._request_id}.png",
                                    base64.b64decode(encoded, validate=True))
                                result["capture_path"] = self._guest.work / f"window-control-capture-{self._request_id}.png"
                            if retry_busy and window_control_busy(result):
                                self._pace(bound)
                                dispatch()
                                continue
                            wait.matched = True
                            return result
                    except (ValueError, KeyError):
                        pass
                    self._pace(bound)
        raise AssertionError(f"window-control MCP operation timed out: {arguments}")

    def popup_capture(self, window_id: int, *, present: bool, deadline: Deadline) -> dict:
        """Read actual captured popup pixels; only their positive arrival is waited for."""
        with operation_scope(deadline, guest=self._guest) as bound:
            while True:
                bound.check("the X11 popup's captured pixels")
                result = self.exchange({"operation": "snapshot", "window": window_id}, deadline=bound)
                require(result.get("image_bytes", 0) > 0 and "capture_path" in result,
                    "the X11 window snapshot carried no picture",
                    "capture the already shared X11 parent", "inspect the retained window-control capture")
                _, _, pixels = decode_png_rgb(result["capture_path"].read_bytes())
                purple = sum(pixels[index:index + 3] == bytes((160, 64, 176))
                             for index in range(0, len(pixels), 3))
                if not present:
                    require(purple == 0, "an unconfirmed X11 popup appeared in the agent's picture",
                        "compose only allowed popup surfaces", "inspect the retained window-control capture")
                    return result
                if purple > 0:
                    return result
                self._pace(bound)

    def wait_status(self, predicate, *, deadline: Deadline) -> dict:
        with operation_scope(deadline, guest=self._guest) as bound:
            def sample():
                return self.exchange({"operation": "status"}, deadline=bound)["structured"].get("state", {})

            return await_condition(
                sample, lambda state: bool(state) and predicate(state),
                boundary="the window-control status settling", seconds=bound.remaining, interval=0.1)

    def finish_wire(self, *, expect_stopped: bool, deadline: Deadline) -> None:
        with operation_scope(deadline, guest=self._guest) as bound:
            self._guest.ssh(f"touch {EXIT_MARKER}", check=False)
            self._request_id += 1
            self._write_request({"id": self._request_id, "finish": True})
            stopped = wait_for_guest_path(self._guest, self._wire_path(READY_MARKER), present=False,
                                          seconds=bound.remaining)
            if expect_stopped:
                require(stopped, "the window-control fixture left its provider running",
                    "finish the bounded test session", "inspect the provider process")


    def observe(self, *, deadline: Deadline) -> dict:
        with operation_scope(deadline, guest=self._guest):
            return json.loads(self._guest.ssh("/opt/seeddesk/seeddeskctl observe-desktop").stdout)

    def window(self, application: str, *, deadline: Deadline) -> dict:
        windows = self.observe(deadline=deadline)["windows"]
        return next(item for item in reversed(windows)
            if item.get("application_id") == application and item["mapped"])

    def placed(self, window_id: int, *, deadline: Deadline) -> dict:
        return next(item for item in self.observe(deadline=deadline)["windows"]
            if item["id"] == window_id)

    def new_windows_since(self, existing, *, deadline: Deadline) -> tuple:
        return tuple(item for item in self.observe(deadline=deadline)["windows"]
            if item["id"] not in set(existing) and item["mapped"])

    def await_new_mapped(self, existing, *, deadline: Deadline) -> dict:
        with operation_scope(deadline, guest=self._guest) as bound:
            existing = set(existing)
            def one_new():
                candidates = self.new_windows_since(tuple(existing), deadline=bound)
                return candidates[0] if len(candidates) == 1 else None
            found = await_condition(one_new, lambda value: value is not None,
                boundary="one new mapped window", seconds=bound.remaining, interval=0.1)
            return found

    def mapped_gone(self, window_id: int, *, deadline: Deadline) -> None:
        with operation_scope(deadline, guest=self._guest) as bound:
            def mapped():
                return any(item["id"] == window_id and item["mapped"]
                           for item in self.observe(deadline=bound)["windows"])
            await_condition(mapped, lambda still: not still,
                boundary="the controlled terminal window closing",
                seconds=bound.remaining, interval=0.2)
            require(not mapped(), "the window-control fixture left its terminal open",
                "let the shell exit normally after releasing input",
                "inspect the terminal and application lifecycle")

    def await_path(self, path: str, *, present: bool = True, deadline: Deadline) -> None:
        with operation_scope(deadline, guest=self._guest) as bound:
            require(wait_for_guest_path(self._guest, path, present=present,
                                        seconds=bound.remaining),
                f"the window-control marker {path} did not reach its expected state",
                "wait for the fixture's real event", "inspect the fixture markers")

    def poke(self, path: str, contents=None, *, deadline: Deadline) -> None:
        with operation_scope(deadline, guest=self._guest):
            if contents is None:
                self._guest.ssh(f"touch {path}", check=False)
            else:
                self._guest.ssh(
                    f"printf %s {shlex.quote(contents)} > {path}.tmp && mv {path}.tmp {path}")

    def read_marker(self, path: str, *, deadline: Deadline) -> str:
        with operation_scope(deadline, guest=self._guest):
            return self._guest.ssh(f"cat {path}").stdout



    @contextmanager
    def terminal_launch(self, *, deadline):
        """Retain the existing real desktop-menu launch and its original Bash."""
        with operation_scope(deadline, guest=self._guest) as bound:
            watch = self._bridge.native_launch("seedterm", deadline=bound)
            with self._bridge.terminal_entry(deadline=bound) as startup:
                watch.dispatching()
                yield
                terminal = WindowRef(self._bridge.await_keyboard_on_arrival(
                    WindowRef(watch.await_instance(deadline=bound)), bound))
                startup.attach(terminal, deadline=bound)
            self._terminals[terminal.instance.window] = terminal

    def xwayland_displays(self, *, deadline: Deadline) -> tuple:
        with operation_scope(deadline, guest=self._guest):
            return tuple(running_xwayland_displays(self._guest))

    def await_clipboard(self, display: str, query: str, expected: str, *,
                        deadline: Deadline) -> None:
        with operation_scope(deadline, guest=self._guest) as bound:
            def read():
                value, _ = x_clipboard(self._guest, display, query)
                return value
            await_condition(read, lambda value: value == expected,
                boundary="the private X selection owner", seconds=bound.remaining, interval=0.1)

    def clipboard_bytes(self, display: str, *, deadline: Deadline) -> bytes:
        with operation_scope(deadline, guest=self._guest):
            return x11_clipboard_png(self._guest, display)


    def x11_private_paste(self, terminal_id, terminal_geometry, agent_display, *,
                          deadline: Deadline) -> None:
        """Copy via the X client's selection and paste into the terminal using only the agent
        family's retained data device, never the person's seat.
        """
        private_text = "printf private-paste > /home/seedtest/.window-private-paste"  # atomic-write: exempt read after ScopedPaste.finish saw the Bash body complete
        with operation_scope(deadline, guest=self._guest) as bound:
            from .window_control_paste import ScopedPaste
            terminal = self._terminals.get(terminal_id)
            if terminal is None:
                raise RuntimeError("private paste has no retained original terminal shell")
            paste = ScopedPaste(self._guest, self._bridge, terminal, private_text)
            self._pastes.append(paste)
            paste.stage(deadline=bound)
            private_copy = self.exchange({"operation": "type_text", "window": terminal_id,
                "geometry": terminal_geometry,
                "text": f"printf %s {shlex.quote(private_text)} | xclip -selection clipboard -i "
                    ">/dev/null 2>&1\n"}, deadline=bound)
            require(private_copy["structured"]["outcome"] == "ok", "the scoped X11 copy command failed",
                "copy through the application's own X selection", "inspect the terminal")
            self.await_clipboard(agent_display, "-o", private_text, deadline=bound)
            info = {"window": terminal_id, "geometry": terminal_geometry}
            paste.start(lambda line: self._text(info, line, bound), deadline=bound)
            pasted = self.exchange({"operation": "input", "window": terminal_id,
                "geometry": terminal_geometry,
                "events": [{"kind": "key", "code": code, "pressed": pressed} for code, pressed in
                    [(29, True), (42, True), (47, True), (47, False), (42, False), (29, False)]]}, deadline=bound)
            require(pasted["structured"]["outcome"] == "ok",
                "the native terminal could not request a private paste",
                "keep the independent seat's clipboard connected to retained data devices",
                "inspect tool exchanges")
            paste.consumed(deadline=bound)
            paste.release(deadline=bound)
            self._chord(info, [28], bound)
            paste.finish(deadline=bound)
            require(self.read_marker(PRIVATE_PASTE, deadline=bound) == "private-paste",
                "the private X11 selection did not paste into the native controlled window",
                "serve the authorized selection through the native data offer", "inspect the paste fixture")
            paste.retire(deadline=bound)

    def file_chooser_flow(self, terminal_id, terminal_geometry, before_family, *,
                          deadline: Deadline) -> None:
        """
        Trigger the controlled X11 client's file chooser and answer it with the chat's own keyboard.
        Verifies the File Explorer window goes to the requesting family without extra confirmation
        or exposing ungranted windows.
        """
        before_family = set(before_family)
        trigger = f"{CHOOSER_STATE}.trigger"
        with operation_scope(deadline, guest=self._guest) as bound:
            xid = int(self._guest.ssh(f"cat {X11_DIR}/main-id").stdout.strip())
            script = ('#!/bin/sh\n/opt/seeddesk/portal-client --address "$DBUS_SESSION_BUS_ADDRESS" '
                f'--state {CHOOSER_STATE} file-chooser --parent-window x11:{xid:x} '
                f'--current-folder /home/seedtest --expect-cancel --wait-trigger {trigger} '
                f'> {CHOOSER_STATE}.log 2>&1\n')  # atomic-write: exempt captured child output, read only as a diagnostic
            self._guest.ssh(f"rm -f {CHOOSER_STATE} {trigger}; "
                f"printf %s {shlex.quote(script)} > /home/seedtest/.window-chooser.sh")  # atomic-write: exempt run by a line typed only after this ssh returned
            # The waiting client is no native launch, so the acquisition still
            # names only the window its request opens.
            acquisition = self._bridge.native_launch("file-explorer", deadline=bound)
            acquisition.dispatching()
            started = self.exchange({"operation": "type_text", "window": terminal_id,
                "geometry": terminal_geometry, "text": "sh /home/seedtest/.window-chooser.sh &\n"},
                deadline=bound)

            def chooser_phase():
                return self._published(CHOOSER_STATE, bound).get("phase")

            # Keystroke attribution expires after a few seconds—which Python startup on a loaded
            # guest can exhaust—so the portal client connects and arms first before the trigger file
            # fires the request.
            require(started["structured"]["outcome"] == "ok" and await_condition(
                chooser_phase, lambda phase: phase in ("armed", "failed"),
                boundary="the portal client connecting before its request",
                seconds=bound.remaining, interval=0.1) == "armed",
                "the controlled application's portal client did not connect",
                "start the portal fixture from the controlled terminal", "inspect the portal fixture log")
            opened = self.exchange({"operation": "type_text", "window": terminal_id,
                "geometry": terminal_geometry, "text": f"touch {trigger}\n"},
                deadline=bound)
            require(opened["structured"]["outcome"] == "ok" and await_condition(
                chooser_phase, lambda phase: phase in ("picker", "failed"),
                boundary="the portal client asking for a file",
                seconds=bound.remaining, interval=0.1) == "picker",
                "the controlled application did not request a public file chooser",
                "authenticate the portal caller and parent", "inspect the portal fixture log")
            chooser = acquisition.await_instance(deadline=bound)
            chooser_window = chooser.window
            standing = self.wait_status(lambda status: any(item["window"] == chooser_window
                and item["input_ready"] for item in status["windows"]), deadline=bound)
            question = next(item for item in standing["windows"] if item["window"] == chooser_window)
            capture = self.exchange({"operation": "snapshot", "window": chooser_window}, deadline=bound)
            require(not question["hidden"] and capture["structured"]["outcome"] == "ok"
                and capture["image_bytes"] > 0
                and {item["window"] for item in standing["windows"]} == before_family | {chooser_window},
                "the window putting the file question did not join the family that asked for it",
                "hand an authenticated launch handoff to the controlled family and nothing else",
                "inspect window-control exchanges")
            cancelled = self.exchange({"operation": "input", "window": chooser_window,
                "geometry": question["geometry"],
                "events": [{"kind": "key", "code": 1, "pressed": True},
                           {"kind": "key", "code": 1, "pressed": False}]}, deadline=bound)
            require(cancelled["structured"]["outcome"] == "ok",
                "the independent keyboard could not dismiss the file question",
                "route keys to the window this family was handed", "inspect window-control exchanges")

            def portal_phase():
                return json.loads(self._guest.ssh(f"cat {CHOOSER_STATE}").stdout).get("phase")

            await_condition(portal_phase, lambda phase: phase == "cancelled",
                boundary="the portal acknowledging cancellation", seconds=bound.remaining, interval=0.1)
            self.mapped_gone(chooser_window, deadline=bound)
            self._bridge.await_native_exit(chooser, deadline=bound)
            from .mutator_process import wait_for_process_births_gone
            births = tuple(process for process in (chooser.process, chooser.client_process) if process is not None)
            if not wait_for_process_births_gone(self._guest, births, deadline=bound):
                raise RuntimeError("the original chooser processes were not reaped")

    def kill_agent_xclip(self, *, deadline: Deadline) -> None:
        with operation_scope(deadline, guest=self._guest):
            self._guest.ssh("pkill -u seedtest -x xclip", check=False)


    def _send(self, info, events, deadline) -> None:
        reply = self.exchange({"operation": "input", "window": info["window"],
            "geometry": info["geometry"], "events": events}, deadline=deadline)["structured"]
        require(reply["outcome"] == "ok" and reply["delivery"] == {
            "unit": "events", "requested": len(events), "completed": len(events), "complete": True},
            f"ordinary application input failed: {reply}", "inspect its actual input resources",
            "inspect window-control-exchanges.jsonl")

    def _chord(self, info, codes, deadline) -> None:
        self._send(info, [{"kind": "key", "code": code, "pressed": True} for code in codes]
            + [{"kind": "key", "code": code, "pressed": False} for code in reversed(codes)], deadline)

    def _text(self, info, value, deadline) -> None:
        reply = self.exchange({"operation": "type_text", "window": info["window"],
            "geometry": info["geometry"], "text": value}, deadline=deadline)["structured"]
        require(reply["outcome"] == "ok" and reply["delivery"] == {
            "unit": "characters", "requested": len(value), "completed": len(value), "complete": True},
            f"ordinary application text failed: {reply}",
            "deliver nonrepeating symbols through its bound keyboard",
            "inspect window-control-exchanges.jsonl")

    def _sequence(self, info, steps, deadline, *, observe_timeout_ms=2000, during=None) -> dict:
        # The window-control protocol's own observation window (0 to 5000 ms), which the product runs.
        return self.exchange({"operation": "sequence", "window": info["window"],
            "geometry": info["geometry"], "steps": steps, "observe_timeout_ms": observe_timeout_ms},
            during=during, deadline=deadline)

    def _completed(self, result, count) -> None:
        state = result["structured"]
        require(state["outcome"] == "ok" and state["completed_steps"] == count
            and len(state["receipts"]) == count and not state["delivery_unknown"]
            and result["image_bytes"] > 0,
            f"window sequence did not return its completed prefix and image: {result}",
            "inspect the sequence receipts and captured browser", "inspect window-control-exchanges.jsonl")

    def _published(self, path, deadline) -> dict:
        with suppress(ValueError):
            state = json.loads(self._guest.ssh(f"cat {shlex.quote(path)}", check=False).stdout)
            if isinstance(state, dict):
                self._last_client_observation = {"path": path, "state": state}
                return state
        return {}

    def _drive_locked_motion(self, info, path, locked, deadline) -> dict:
        description = "locked browser lost relative motion"
        same_document = browser_event(locked, lambda _: False, description)
        evidence = {"samples_sent": 0, "baseline_moved": None, "last_moved": None,
                    "load": locked["load"]}
        self._relative_motion_evidence = evidence
        fresh_motion = None
        with operation_scope(deadline, guest=self._guest) as bound, \
                bounded_wait(MarginKind.INPUT_RELATIVE, bound.remaining,
                             clock=bound.clock.monotonic, description=description) as wait:
            while True:
                wait.evidence = dict(evidence)
                bound.check(description)
                state = self._published(path, bound)
                if state:
                    same_document(state)  # Reject navigation before any further input.
                    evidence.update(last_moved=state.get("moved"), serial=state.get("serial"))
                    wait.evidence = dict(evidence)
                    if state.get("locked") is not True:
                        raise RuntimeError(f"{description}: the document lost pointer lock; {evidence}")
                    if fresh_motion is None:
                        baseline = state.get("moved")
                        if type(baseline) not in (int, float) or baseline < 0:
                            raise RuntimeError(f"{description}: no valid motion baseline; {evidence}")
                        evidence["baseline_moved"] = baseline
                        fresh_motion = browser_event(state,
                            lambda value: value.get("moved", 0) > baseline, description)
                    elif fresh_motion(state):
                        wait.matched = True
                        return state
                    # Lock acknowledgement can precede Chromium's relative-input
                    # readiness. A HeadlessSession probe proves SeedDesk delivers
                    # the first event; keep driving this browser within its budget.
                    self._send(info, [{"kind": "relative_motion", "dx": 10, "dy": 8}], bound)
                    evidence["samples_sent"] += 1
                    wait.evidence = dict(evidence)
                self._pace(bound)

    def _focus_browser(self, info, path, deadline) -> dict:
        """Focus a rendered target; re-aim only if that target actually moves."""
        before = self.await_client(path, lambda state: state.get("ready") is True,
            "the browser document is initialized before focus", deadline=deadline)
        field = before.get("location") in ("/", "/form")
        focused = browser_event(before,
            lambda state: state.get("focused") is True
                and (not field or state.get("field_focused") is True),
            "the browser consumes its focus click")
        aimed = set()
        with operation_scope(deadline, guest=self._guest) as bound, \
                bounded_wait(MarginKind.FOCUS_STATE, bound.remaining,
                             clock=bound.clock.monotonic) as wait:
            while True:
                bound.check("the browser consumes its focus click")
                state = self._published(path, bound)
                if state and focused(state) and aimed:
                    wait.matched = True
                    return state
                capture = self.exchange({"operation": "snapshot", "window": info["window"]}, deadline=bound)
                reply = capture["structured"]
                require(reply["outcome"] == "ok" and reply.get("captured") == info["window"]
                    and capture.get("image_bytes", 0) > 0 and "capture_path" in capture,
                    "the browser focus snapshot did not capture its exact window",
                    "retain the original controlled window", "inspect window-control-exchanges.jsonl")
                width, height, pixels = decode_png_rgb(capture["capture_path"].read_bytes())
                require((width, height) == (info["geometry"]["width"], info["geometry"]["height"]),
                    "the browser focus snapshot changed geometry", "retain the original input geometry",
                    "inspect window-control-exchanges.jsonl")
                target = browser_focus_target(width, height, pixels, field=field,
                                              scale=info["geometry"]["scale_percent"] / 100)
                if target is not None and target not in aimed:
                    # The document can navigate while a capture is pending.
                    current = self._published(path, bound)
                    if current:
                        if focused(current) and aimed:
                            wait.matched = True
                            return current
                        focused = browser_event(current,
                            lambda state: state.get("focused") is True
                                and (not field or state.get("field_focused") is True),
                            "the browser consumes its focus click")
                        aimed.add(target)
                        self._send(info, [{"kind": "motion", "x": target[0], "y": target[1]},
                            {"kind": "button", "button": 272, "pressed": True},
                            {"kind": "button", "button": 272, "pressed": False}], bound)
                self._pace(bound)

    def _hand_keyboard(self, info, path, chord_l, deadline) -> dict:
        """Take the keyboard from a positively focused, exact document once."""
        before = self._focus_browser(info, path, deadline)
        chord_l()
        return self.await_client(path, browser_event(before,
            lambda state: state.get("focused") is False,
            "the browser address bar takes focus"),
            "the browser address bar takes focus", deadline=deadline)

    def _navigate(self, info, path, destination, deadline) -> dict:
        def chord_l():
            # The page reports the focus this chord moves, so the step needs no
            # pixel observation of its own.
            self._completed(self._sequence(info, [{"kind": "key_chord", "codes": [29, 38]}],
                                           deadline, observe_timeout_ms=0), 1)

        before = self._hand_keyboard(info, path, chord_l, deadline)
        result = self._sequence(info, [{"kind": "text", "text": destination},
            {"kind": "key_chord", "codes": [28]}], deadline)
        self._completed(result, 2)
        return self.await_client(path, lambda state: state.get("ready") is True
            and state.get("location") == urlsplit(destination).path
            and isinstance(state.get("load"), str) and state["load"] != before["load"],
            "the browser initializes the newly requested document", deadline=deadline)

    def deploy_input_client(self, *, deadline: Deadline) -> None:
        with operation_scope(deadline, guest=self._guest):
            source = (ROOT / "tests/vm/window_input_client.py").read_text(encoding="utf-8")
            self._guest.ssh(f"printf %s {shlex.quote(source)} > {INPUT_CLIENT_SCRIPT}")  # atomic-write: exempt run only by launches after this ssh returned

    def await_client(self, path, predicate, description, *, deadline: Deadline) -> dict:
        with operation_scope(deadline, guest=self._guest) as bound:
            def read():
                return self._published(path, bound) or None
            return await_condition(read, lambda value: value is not None and predicate(value),
                boundary=description, seconds=bound.remaining, interval=0.1)

    def verify_calculator(self, info, *, deadline: Deadline) -> None:
        # The real application from the original report, including SCTK's
        # repeat-enabled keyboard handler. Read its published UI only as evidence.
        with operation_scope(deadline, guest=self._guest) as bound:
            formula = "(x^2+y^2-1)^3-x^2*y^3=0"
            self._text(info, formula, bound)
            self._chord(info, [28], bound)

            def plotted():
                inventory = semantic_ui_inventory(self._guest)
                return any(node.get("role") == "plot"
                           for source in inventory.get("sources", [])
                           if source.get("application_id") == "calculator"
                           for node in source.get("nodes", []))

            found = False
            with bounded_wait(MarginKind.SEMANTIC_UI, bound.remaining) as wait:
                while not wait.expired:
                    found = plotted()
                    if found:
                        wait.matched = True
                        break
                    self._pace(bound)
            # Calculator's bounded point-based ui-inventory can omit the typing field for a long
            # expression, so a plotted equation + snapshot proves keyboard acceptance instead.
            require(found, "Calculator accepted no plotted equation",
                "check its actual input and analysis", "/opt/seeddesk/seeddeskctl ui-inventory")
            self.exchange({"operation": "snapshot", "window": info["window"]}, deadline=bound)
            self._chord(info, [29, 30], bound)
            self._text(info, "123", bound)
            self._chord(info, [14], bound)  # Backspace goes through the restored layout.
            wait_inventory_node(self._guest, "calculator", "text-field", "12", focused=True)
            self._chord(info, [58], bound)  # A later grant must not inherit this Caps Lock.
            self.exchange({"operation": "release"}, deadline=bound)

    def drive_toolkit_client(self, toolkit, backend, info, path, url, *, deadline: Deadline) -> None:
        with operation_scope(deadline, guest=self._guest) as bound:
            if toolkit == "browser":
                # Reproduce address-bar navigation through the real browser's
                # keyboard. The destination is an offline page, never a DOM action.
                self._navigate(info, path, url + "form", bound)
                self.await_client(path, lambda value: value.get("ready") and value.get("location") == "/form",
                    "browser navigation did not finish", deadline=bound)
                # Onload can precede keyboard handover. Require a callback
                # from this document after one field click before sending text.
                self._focus_browser(info, path, bound)
            value = "Take Over: café λ 123"
            self._text(info, value, bound)
            self.await_client(path, typed(value, f"{toolkit} {backend} lost typed text"),
                f"{toolkit} {backend} lost typed text", deadline=bound)
            self._chord(info, [30], bound)  # An ordinary key after generated text.
            wrong_layout = f"{toolkit} {backend} retained another grant's locks or lost its ordinary layout"
            self.await_client(path, typed(value + "a", wrong_layout, since=value), wrong_layout,
                              deadline=bound)
            self._chord(info, [28], bound)
            self.await_client(path, lambda state: state["submits"] == 1,
                f"{toolkit} {backend} lost Enter", deadline=bound)
            before_selection = self._published(path, bound) if toolkit == "browser" else None
            self._chord(info, [29, 30], bound)
            if before_selection is not None:
                self.await_client(path, browser_event(before_selection,
                    lambda state: state.get("field_focused") is True
                        and state.get("selection_start") == 0
                        and state.get("selection_end") == len(value + "a"),
                    "the browser selects its exact field contents"),
                    "the browser selects its exact field contents", deadline=bound)
            self._text(info, "replacement", bound)
            state = self.await_client(path, lambda state: state["text"] == "replacement",
                f"{toolkit} {backend} lost a modifier chord or layout restoration", deadline=bound)
            offset = 0
            if toolkit == "browser":
                offset = info["geometry"]["height"] * 100 / info["geometry"]["scale_percent"] - state["viewport_height"]
            scale = info["geometry"]["scale_percent"] / 100
            self._send(info, [{"kind": "motion", "x": round(100 * scale), "y": round((100 + offset) * scale)},
                {"kind": "button", "button": 272, "pressed": True},
                {"kind": "button", "button": 272, "pressed": False}], bound)
            self.await_client(path, lambda state: state["clicks"] == 1,
                f"{toolkit} {backend} lost its pointer click", deadline=bound)

    def _browser_offset(self, info, path, deadline):
        published = self._published(path, deadline)
        offset = info["geometry"]["height"] * 100 / info["geometry"]["scale_percent"] - published.get("viewport_height", 0)
        return offset, info["geometry"]["scale_percent"] / 100

    def _mixed_steps(self, info, path, deadline):
        offset, scale = self._browser_offset(info, path, deadline)
        return [{"kind": "click", "x": round(100 * scale), "y": round((40 + offset) * scale), "button": 272},
            {"kind": "key_chord", "codes": [29, 30]},
            {"kind": "text", "text": "Sequence café λ"},
            {"kind": "key_chord", "codes": [28]},
            {"kind": "click", "x": round(100 * scale), "y": round((100 + offset) * scale), "button": 272}]

    def drive_browser_head(self, info, path, backend, url, *, deadline: Deadline) -> None:
        with operation_scope(deadline, guest=self._guest) as bound:
            offset, scale = self._browser_offset(info, path, bound)
            self._send(info, [{"kind": "scroll", "horizontal": 0, "vertical": 3}], bound)
            scrolled = self.await_client(path, lambda state: state.get("scroll_y", 0) > 0,
                f"{backend} browser lost wheel input before pointer lock", deadline=bound)
            self._chord(info, [42], bound)  # A stationary key must not replace the mouse device.
            self._send(info, [{"kind": "scroll", "horizontal": 0, "vertical": 1}], bound)
            self.await_client(path, lambda state: state.get("scroll_y", 0) > scrolled["scroll_y"],
                f"{backend} browser lost a subsequent single wheel detent", deadline=bound)
            self._send(info, [{"kind": "scroll", "horizontal": 0, "vertical": -4}], bound)
            self.await_client(path, lambda state: state.get("scroll_y", 0) == 0,
                f"{backend} browser did not scroll back to the pointer-lock button", deadline=bound)
            self._send(info, [{"kind": "motion", "x": round(320 * scale), "y": round((100 + offset) * scale)},
                {"kind": "button", "button": 272, "pressed": True},
                {"kind": "button", "button": 272, "pressed": False}], bound)
            locked = self.await_client(path, lambda state: state.get("locked"),
                "browser pointer lock did not activate", deadline=bound)
            self._drive_locked_motion(info, path, locked, bound)
            self._chord(info, [1], bound)  # Escape belongs to the browser's own keyboard.
            self.await_client(path, lambda state: not state.get("locked"),
                "browser did not release pointer lock", deadline=bound)
            self.exchange({"operation": "snapshot", "window": info["window"]}, deadline=bound)
            self._send(info, [{"kind": "scroll", "horizontal": 0, "vertical": 3}], bound)
            self.await_client(path, lambda state: state.get("scroll_y", 0) > 0,
                "browser lost wheel input or its direction", deadline=bound)
            # One mixed model-facing call fills, submits and clicks the real
            # form. A complete receipt alone is insufficient: check the
            # callbacks and retain the returned image as well.
            self._send(info, [{"kind": "scroll", "horizontal": 0, "vertical": -3}], bound)
            self.await_client(path, lambda state: state.get("scroll_y", 0) == 0,
                "browser did not return to the form for its mixed sequence", deadline=bound)
            mixed = self._mixed_steps(info, path, bound)
            mixed_result = self._sequence(info, mixed, bound)
            self._completed(mixed_result, len(mixed))
            self.await_client(path, lambda state: state["text"] == "Sequence café λ"
                and state["submits"] == 2 and state["clicks"] == 2,
                f"{backend} mixed sequence did not visibly update the form", deadline=bound)
            # A changed frame may precede the result's paint. Observe on a
            # deadline until the form's success colour is actually in the
            # returned pixels; never resubmit the actions.
            with bounded_wait(MarginKind.FRAME_UPDATE, bound.remaining) as wait:
                while True:
                    _, _, pixels = decode_png_rgb(mixed_result["capture_path"].read_bytes())
                    green = sum(pixels[index:index + 3] == bytes((32, 192, 96))
                        for index in range(0, len(pixels), 3))
                    if green > 100:
                        wait.matched = True
                        break
                    require(not wait.expired,
                        "the mixed sequence outcome never appeared in returned pixels",
                        "verify the rendered form as well as its input callbacks", "inspect browser captures")
                    mixed_result = self._sequence(info, [], bound, observe_timeout_ms=300)
                    self._completed(mixed_result, 0)
            # Geometry must never be silently refreshed for queued actions.
            stale = dict(info, geometry=dict(info["geometry"], width=info["geometry"]["width"] + 1))
            refused = self._sequence(stale, [{"kind": "text", "text": "must not arrive"}], bound)["structured"]
            require(refused["outcome"] == "refused" and refused["completed_steps"] == 0,
                "a browser sequence accepted stale geometry", "stop before dispatch", "inspect sequence receipts")
            self._navigate(info, path, url + "animated", bound)
            self.await_client(path, lambda state: state.get("ready") and state.get("location") == "/animated",
                "the animated observation page did not load", deadline=bound)

    def browser_animated(self, info, path, url, *, deadline: Deadline) -> None:
        with operation_scope(deadline, guest=self._guest) as bound:
            # Keep the animation visible so Chromium's background-window
            # throttling is not mistaken for the helper waiting for stillness.
            animated = self._sequence(info, [], bound)
            self._completed(animated, 0)
            require(animated["structured"]["observation"]["status"] == "changed",
                "an animated window required global stillness", "return sampled changed pixels",
                "inspect sequence observation")
            self._navigate(info, path, url + "quiet", bound)
            self.await_client(path, lambda state: state.get("ready") and state.get("location") == "/quiet",
                "the quiet observation page did not load", deadline=bound)
            # Browser chrome can finish updating after the page onload. Repeat
            # only observations, on a fixed deadline, never input.
            with bounded_wait(MarginKind.FRAME_QUIET, bound.remaining) as wait:
                while True:
                    quiet = self._sequence(info, [], bound, observe_timeout_ms=300)
                    self._completed(quiet, 0)
                    if quiet["structured"]["observation"]["status"] == "timed_out":
                        break
                    wait.matched = True
                    require(not wait.expired, "the quiet browser kept changing",
                        "inspect the bounded quiet fixture", "inspect browser captures")
            require(quiet["structured"]["observation"]["changed"] is False,
                "the timeout omitted unchanged evidence", "report unchanged pixels explicitly",
                "inspect sequence observation")

    def browser_after_cancel(self, info, path, cancelled, *, deadline: Deadline) -> None:
        with operation_scope(deadline, guest=self._guest) as bound:
            require(cancelled["structured"]["outcome"] in ("refused", "failed")
                and cancelled["structured"]["observation"]["status"] == "interrupted"
                and cancelled["image_bytes"] == 0,
                "physical handback did not cancel browser observation",
                "stop on the paused grant without returning old pixels", "inspect sequence cancellation")
            paused = self.wait_status(lambda state: state["phase"] == "paused", deadline=bound)
            require(not paused["held_keys"] and not paused["held_buttons"],
                "a cancelled sequence left input held", "release the independent devices",
                "inspect window status")
            stopped = self._sequence(info, self._mixed_steps(info, path, bound), bound)["structured"]
            require(stopped["completed_steps"] == 0 and stopped["outcome"] == "refused",
                "a later sequence bypassed physical pause", "require the person's Resume",
                "inspect sequence cancellation")
            self.exchange({"operation": "release"}, deadline=bound)

    def measure_browser_latency(self, backend, info, path, url, *, deadline: Deadline) -> None:
        with operation_scope(deadline, guest=self._guest) as bound:
            # Navigate once outside measurement using the same offline fixture.
            self._navigate(info, path, url + "form", bound)
            self.await_client(path, lambda value: value.get("ready") and value.get("location") == "/form",
                "offline form did not load", deadline=bound)
            measure_browser(self._guest, backend, info,
                lambda arguments: self.exchange(arguments, retry_busy=False, deadline=bound),
                lambda p, predicate, description: self.await_client(p, predicate, description, deadline=bound),
                path, self._wire_path(CAPTURE_PATH))

    def retain_client_logs(self, toolkit, backend, path, *, deadline: Deadline) -> None:
        with operation_scope(deadline, guest=self._guest):
            for name, command in (("json", f"cat {path}"), ("log", f"cat {INPUT_CLIENT_LOG}")):
                result = self._guest.ssh(command, check=False)
                atomic_file.write_text(self._guest.work / f"window-input-{toolkit}-{backend}.{name}",
                    result.stdout + result.stderr, encoding="utf-8")

    def stop_input_client(self, toolkit, backend, path, *, deadline: Deadline) -> None:
        with operation_scope(deadline, guest=self._guest) as bound:
            self.exchange({"operation": "release"}, deadline=bound)
            self._guest.ssh("pkill -u seedtest -f -- "
                + shlex.quote(f"^python3 {INPUT_CLIENT_SCRIPT} {toolkit} {path}$"), check=False)
            if toolkit == "browser":
                self._guest.ssh("pkill -u seedtest -f -- "
                    + shlex.quote(f"^/opt/seeddesk/browser/chrome-linux64/chrome --ozone-platform={backend} "),
                    check=False)


    def capture_failure(self, error: BaseException, *, deadline: Deadline) -> None:
        """Retain a frame and the last MCP status before mandatory retirement."""
        self._failed = True
        # Keep the complete last document and motion counts even when guest
        # diagnostics fail after the action spent its whole deadline.
        atomic_file.write_text(self._guest.work / "window-control-failure-state.json",
            json.dumps({"last_client_observation": self._last_client_observation,
                        "relative_motion": self._relative_motion_evidence}, sort_keys=True),
            encoding="utf-8")
        with operation_scope(deadline, guest=self._guest) as bound:
            try:
                settle_frame(self._guest, "window-control-failure", lambda _: True,
                             deadline_seconds=min(2.0, bound.remaining))
            except Exception as diagnostic:
                atomic_file.write_text(self._guest.work / "window-control-failure.txt",
                    f"failure frame unavailable: {diagnostic}\n", encoding="utf-8")
            try:
                status = self.exchange({"operation": "status"}, retry_busy=False, deadline=bound)
                atomic_file.write_text(self._guest.work / "window-control-failure-status.json",
                    json.dumps(status.get("structured", {}), sort_keys=True), encoding="utf-8")
            except Exception:
                pass
            # A toolkit client's own log is the last evidence a failed drive
            # leaves; the loop's fence stops the per-client retention from running.
            try:
                log = self._guest.ssh(f"cat {INPUT_CLIENT_LOG}", check=False)
                atomic_file.write_text(self._guest.work / "window-control-failure-client.log",
                    log.stdout + log.stderr, encoding="utf-8")
            except Exception:
                pass
            try:
                log = self._guest.ssh(f"cat {CHOOSER_STATE}.log {CHOOSER_STATE}", check=False)
                atomic_file.write_text(self._guest.work / "window-control-failure-chooser.log",
                    log.stdout + log.stderr, encoding="utf-8")
            except Exception:
                pass

    def retire_dependents(self, *, deadline: Deadline) -> None:
        errors = []

        def send_finish(_bound):
            self._request_id += 1
            self._write_request({"id": self._request_id, "finish": True})

        def await_finish(bound):
            if not wait_for_guest_path(self._guest, self._wire_path(READY_MARKER), present=False,
                                       seconds=bound.remaining):
                raise RuntimeError("the window-control fixture left its provider running")

        actions = [lambda bound, checkpoint=checkpoint: checkpoint.retire(deadline=bound)
                   for checkpoint in self._checkpoints]
        actions.extend(lambda bound, paste=paste: paste.retire(deadline=bound)
                       for paste in self._pastes)
        actions.extend(lambda _bound, command=command: self._guest.ssh(command, check=False)
                       for command in (
                           f"touch {EXIT_MARKER}",
                           "pkill -u seedtest -x xclip",
                           f"test ! -d {X11_DIR} || touch {X11_DIR}/stop",
                           "pkill -u seedtest -f -- " + shlex.quote(INPUT_CLIENT_SCRIPT),
                           "pkill -u seedtest -f -- /opt/seeddesk/browser/chrome-linux64/chrome",
                       ))
        if self._provider_state is not None:
            actions.extend((send_finish, await_finish))
        with operation_scope(deadline, guest=self._guest) as bound:
            # An owner can spend its whole share without starving the next
            # one. Unused time remains available within the same total.
            run_cleanup_steps(actions, bound, errors, guest=self._guest)
        if errors:
            raise ExceptionGroup("window-control fixture retirement failed", errors)

    def restore_resources(self, *, deadline: Deadline) -> None:
        # The runner owns this guest's teardown; the disposable session, its
        # provider and every native launch are ended by the independent
        # dependent stage and the runner's guest stop. Nothing to restore here.
        deadline.check("restoring window-control resources")
