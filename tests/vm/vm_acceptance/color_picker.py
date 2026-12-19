from __future__ import annotations

from dataclasses import dataclass, replace
import json
from pathlib import Path
import shlex
import uuid

import atomic_file
from .application_focus import focus_owned_window
from .application_operations import ProcessIdentity
from .causal_wait import await_condition
from .frame_observation import OutputFrameObserver
from .interactive import semantic_ui_inventory
from .keyboard import press_key
from .operation import StaleObservation, operation_scope
from .owned_process import OwnedProcessSource, launch_source
from .pointer import aim_pointer_at, guest_pointer_space
from .semantic_operations import Navigator, Selector
from .visual import ppm_image, settle_frame


def gtk_color_rectangle(value):
    if (type(value) not in (list, tuple) or len(value) != 4
            or any(type(v) is not int for v in value) or min(value[2:]) <= 0):
        raise ValueError("GTK witness omitted a complete widget rectangle")
    return tuple(value)


def gtk_color_contains(rect, point):
    x, y, width, height = rect
    return x <= point[0] < x + width and y <= point[1] < y + height


def gtk_color_pointer_reached(completed, point, minimum_submission):
    """The tablet names pixel centers; both consumers must reach that pixel."""
    if (not completed or completed["submission"] < minimum_submission
            or completed["completion"]["kind"] != "scanout"):
        return False
    composition = completed["composition"]
    position = composition["pointer"]
    return (composition["generation_motion_pending"] is False
            and position == composition["dispatched_pointer"]
            and all(target <= position[axis] < target + 1
                    for axis, target in zip(("x", "y"), point)))


def gtk_color_mapped_window(desktop, owner, terminal):
    if desktop.get("session_id") != terminal.instance.session:
        raise StaleObservation("GTK window belongs to another desktop session")
    if desktop.get("windows_complete") is not True:
        return None
    matching = [w for w in desktop.get("windows", [])
                if w.get("client_process") == dict(pid=owner.pid, start_ticks=owner.start_ticks)]
    if len(matching) > 1:
        raise ValueError("GTK witness has ambiguous canonical windows")
    if not matching or not all(matching[0].get(k) is True for k in ("mapped", "shown")):
        return None
    window = matching[0]
    if (window.get("application_id") != terminal.instance.application
            or window.get("launch_serial") != terminal.instance.launch_serial):
        raise StaleObservation("GTK peer escaped its retained application launch")
    return window


def gtk_color_join_window(desktop, state, owner, terminal):
    """Require an exact fullscreen peer, without inferring client decorations."""
    window = gtk_color_mapped_window(desktop, owner, terminal)
    if window is None or not all(window.get(k) is True for k in ("fullscreen", "focused")):
        return None
    geometry = window["geometry"]
    rectangle = gtk_color_rectangle([geometry[k] for k in ("x", "y", "width", "height")])
    outputs = [o for o in desktop.get("outputs", []) if o.get("geometry") == geometry]
    if len(outputs) != 1 or outputs[0].get("scale_percent") != 100:
        return None
    if state.get("window") != list(rectangle[2:]):
        return None
    for key in ("button", "solid"):
        child = gtk_color_rectangle(state[key])
        if child[0] < 0 or child[1] < 0 or child[0] + child[2] > rectangle[2] or child[1] + child[3] > rectangle[3]:
            raise ValueError("GTK allocation lies outside its exact fullscreen client")
    return window, outputs[0], rectangle


@dataclass(frozen=True)
class PickerPanel:
    session: str
    build: str
    identity: str
    rectangle: tuple[int, int, int, int]
    selector: Selector

    @classmethod
    def observe(cls, inventory, control_id, token=None):
        sources = [s for s in inventory.get("sources", [])
                   if s.get("application_id") == "seeddesk-desktop"]
        if (len(sources) != 1 or sources[0].get("status") != "complete"
                or sources[0].get("nodes_complete") is not True):
            return None
        source = sources[0]
        nodes = source.get("nodes", [])
        found = [n for n in nodes if n.get("control_id") == control_id]
        if len(found) > 1:
            raise ValueError("picker repeats a stable control identity")
        if not found:
            return None
        node = found[0]
        selector = Selector("seeddesk-desktop", node["role"], node["label"], control_id=control_id,
                            observation=token, session=inventory.get("session_id"))
        controls = selector.matching(inventory)
        if len(controls) != 1:
            return None
        parent, panel, scope, seen = node.get("parent"), None, None, set()
        while parent is not None:
            if type(parent) is not int or not 0 <= parent < len(nodes) or parent in seen:
                raise ValueError("picker has an invalid provider ancestry")
            seen.add(parent)
            ancestor = nodes[parent]
            if ancestor.get("role") in {"panel", "dialog"} and panel is None:
                panel = ancestor
            if ancestor.get("role") == "output":
                scope = ancestor.get("value")
            parent = ancestor.get("parent")
        if (panel is None or type(scope) is not dict or scope.get("kind") != "scope"
                or scope.get("complete") is not True or type(scope.get("modal")) is not dict):
            return None
        identity = scope["modal"].get("identity")
        if type(identity) is not str or not identity or panel.get("control_id") != identity:
            return None
        spans = panel.get("region", {}).get("spans", [])
        if len(spans) != 1:
            raise ValueError("picker panel has no single complete frozen rectangle")
        r = spans[0]["rectangle"]
        scene = gtk_color_rectangle([r[k] for k in ("x", "y", "width", "height")])
        if any(v % 1024 for v in scene):
            raise ValueError("picker panel is not on the declared logical pixel grid")
        return cls(inventory["session_id"], source["build_id"], identity,
                   tuple(v // 1024 for v in scene), selector.bind(controls[0]))


class GtkColorPickerWitness:
    def __init__(self, guest, bridge, terminal):
        self.guest, self.bridge, self.terminal = guest, bridge, terminal
        self.allocation = uuid.uuid4().hex
        self.directory = "/home/seedtest/color-picker-" + self.allocation
        desktop_uid = int(guest.ssh("id -u seedtest").stdout.strip())
        if desktop_uid <= 0:
            raise ValueError("GTK witness requires the desktop user's runtime directory")
        # Portal fixtures share one fixed-scope observer for the whole guest.
        self.state_path = f"/run/user/{desktop_uid}/seeddesk-portal-vm-{self.allocation}.json"
        self.owner = OwnedProcessSource(guest, terminal.instance, self.allocation,
            self.directory + "/owner-" + self.allocation,
            self.directory + "/release-" + self.allocation)
        self.started = False
        self.launch_attempted = False
        self.last = None
        self.last_desktop = None
        self.session = terminal.instance.session
        self.token = terminal.instance.observation

    def _write(self, path, value):
        self.guest.ssh("printf %s " + shlex.quote(value) + " > " + shlex.quote(path + ".new")
                       + " && mv -- " + shlex.quote(path + ".new") + " " + shlex.quote(path))

    def _desktop(self):
        self.last_desktop = self.guest.observe_desktop()
        return self.last_desktop

    def _state(self, deadline):
        value = self.guest.json_state_snapshot(self.state_path)
        if not value:
            if self.owner.status(deadline) != "live":
                raise RuntimeError("owned GTK producer ended before publishing its outcome")
            return None
        # Process custody is established before the toolkit starts. A stale
        # file, PID reuse or a later session cannot certify any business state.
        live = self.owner.check_record(value, deadline)
        if (type(value.get("schema")) is not int or value["schema"] != 1
                or type(value.get("sequence")) is not int
                or value["sequence"] < 1 or value.get("allocation") != self.allocation):
            raise ValueError("GTK color observation omitted its exact allocation")
        if value.get("failure") is not None or value.get("phase") == "failed":
            raise RuntimeError("GTK color witness failed: " + str(value.get("failure")))
        if not live:
            raise RuntimeError("GTK observation outlived its actual producer")
        if self.last is not None:
            if (value["sequence"] < self.last["sequence"]
                    or value["sequence"] == self.last["sequence"] and value != self.last):
                raise StaleObservation("GTK color observation changed or moved backwards")
            if (value.get("bus") != self.last.get("bus")
                    or value.get("exchange", {}).get("portal_owner")
                    != self.last.get("exchange", {}).get("portal_owner")):
                raise StaleObservation("GTK color observation changed its bus owner")
        self.last = value
        return value

    def _await(self, predicate, label, deadline):
        return await_condition(lambda: self._state(deadline),
            lambda value: value is not None and predicate(value),
            boundary=label, seconds=deadline.remaining)

    def _panel(self, control_id, deadline):
        navigator = Navigator(lambda bound: semantic_ui_inventory(self.guest, within_seconds=bound.remaining),
                              observation=self.token)
        inventory = navigator.wait(lambda value: PickerPanel.observe(value, control_id, self.token) is not None,
            deadline, boundary="the exact color chooser panel " + control_id)
        panel = PickerPanel.observe(inventory, control_id, self.token)
        if panel.session != self.session:
            raise StaleObservation("color panel belongs to another broker session")
        return panel

    def _position(self, point, output, deadline):
        observer = OutputFrameObserver(self.guest, output["name"])
        baseline = observer.baseline(deadline)
        _outputs, bounds = guest_pointer_space(self.guest)
        aim_pointer_at(self.guest, point, bounds)
        # Kernel pointer delivery alone cannot order a click from another
        # device. Wait for the broker/generation's actual completed scene.
        def routed():
            desktop = self._desktop()
            if desktop.get("session_id") != self.session:
                raise StaleObservation("pointer scene belongs to another session")
            current = next(o for o in desktop["outputs"] if o["name"] == output["name"])
            rendering = current.get("rendering") or {}
            if rendering.get("incarnation") != baseline.incarnation:
                raise StaleObservation("GTK pointer target output changed its render lifetime")
            # A global scene revision may advance without damage on this
            # output. Its value is not the target: the newly completed native
            # pointer composition itself must show both consumers at the pixel.
            return gtk_color_pointer_reached(rendering.get("completed"), point, baseline.submission + 1)
        await_condition(routed, bool, boundary="the actual completed GTK pointer scene",
                        seconds=deadline.remaining)

    def _activate_gtk(self, window, ready, deadline):
        with operation_scope(deadline, guest=self.guest):
            def focused():
                state = self._state(deadline)
                if state is None:
                    return False
                current = gtk_color_join_window(self._desktop(), state, self.owner.process_owner, self.terminal)
                if current is None:
                    return False
                if current[0]["id"] != window["id"] or state["button"] != ready["button"]:
                    raise StaleObservation("GTK chooser changed before its activation")
                return all(state.get(k) is True for k in ("mapped", "enabled", "button_focused"))
            await_condition(focused, bool, boundary="the exact live GTK button's keyboard focus",
                            seconds=deadline.remaining)
            press_key(self.guest, "spc")

    def _focus_gtk(self, window, deadline):
        # The child shares the terminal's launch, but owns a different native
        # peer and window. Select that exact window through ordinary UI input;
        # a client's fullscreen request cannot take the terminal's keyboard.
        owner = self.owner.process_owner
        instance = replace(self.terminal.instance, window=window["id"],
                           rectangle=None, focused=False,
                           client_process=ProcessIdentity(owner.pid, owner.start_ticks))
        focus_owned_window(self.guest, instance, deadline=deadline)

    def _panel_key(self, panel, key, deadline):
        """Use native keys without moving the target or starting WidgetPicker."""
        with operation_scope(deadline, guest=self.guest):
            state = self._state(deadline)
            if state is None or state.get("phase") == "succeeded":
                raise RuntimeError("GTK has no distinguishable pending confirmation")
            navigator = Navigator(lambda bound: semantic_ui_inventory(
                self.guest, within_seconds=bound.remaining), observation=self.token)
            def ready(inventory):
                actual = PickerPanel.observe(inventory, panel.selector.control_id, self.token)
                if actual is None:
                    return False
                if (actual.session, actual.build, actual.identity, actual.rectangle) != (
                        panel.session, panel.build, panel.identity, panel.rectangle):
                    raise StaleObservation("the color panel changed before local keyboard input")
                return bool(panel.selector.matching(inventory, enabled=True, supports_press=True))
            navigator.wait(ready, deadline, boundary="the exact enabled color control")
            press_key(self.guest, key)

    def _confirm_return(self, selecting, deadline):
        # Selecting owns the keyboard and Return confirms its fresh target.
        # Generic press_control would first aim through an alternate corner,
        # thereby selecting that corner instead of the proven red pixel.
        self._panel_key(selecting, "ret", deadline)

    def run(self, *, deadline):
        if self.started:
            raise RuntimeError("GTK chooser witness was already dispatched")
        self.started = True
        with operation_scope(deadline, guest=self.guest):
            if getattr(self.guest, "input_state_follower", None) is None:
                raise RuntimeError("GTK witness requires the guest's physical input observer")
            began = deadline.clock.monotonic()
            metrics = getattr(self.guest, "transport_metrics", None)
            counters = ("ssh_command_channels", "guest_execution_milliseconds", "semantic_ui_reads",
                        "json_state_snapshots", "qmp_commands")
            before = {name: getattr(metrics, name, None) for name in counters}
            self.guest.ssh("mkdir -- " + shlex.quote(self.directory))
            source = Path(__file__).resolve().parents[1] / "color_picker_gtk.py"
            self._write(self.directory + "/probe.py", source.read_text())
            argv = ("/usr/bin/python3", self.directory + "/probe.py", self.allocation,
                    self.state_path, str(deadline.remaining))
            self._write(self.directory + "/start.py", launch_source(argv, self.allocation,
                self.owner.owner_path, self.owner.release_path, seconds=deadline.remaining))
            marker = self.directory + "/started"
            self._write(self.directory + "/start.sh",
                "python3 " + shlex.quote(self.directory + "/start.py") + " > "
                + shlex.quote(self.directory + "/probe.log") + " 2>&1 &\n"
                + "printf started > " + shlex.quote(marker + ".new") + "\n"
                + "mv -- " + shlex.quote(marker + ".new") + " " + shlex.quote(marker) + "\n")
            self.launch_attempted = True
            self.bridge.submit_terminal(self.terminal, ". " + shlex.quote(self.directory + "/start.sh"),
                                        marker, deadline=deadline)
            self.owner.await_owner(deadline)
            self.owner.release(deadline)
            self._await(lambda v: v.get("mapped") is True and v.get("enabled") is True,
                        "the installed GTK eyedropper becoming available", deadline)
            # Observe the actual peer, select it once, then ask it to use the
            # whole output. Fullscreen presentation preserves existing focus.
            mapped = await_condition(lambda: gtk_color_mapped_window(self._desktop(),
                self.owner.process_owner, self.terminal), lambda value: value is not None,
                boundary="GTK's exact canonical mapped peer before fullscreen setup",
                seconds=deadline.remaining)
            self._focus_gtk(mapped, deadline)
            self._write(self.state_path + ".fullscreen", self.allocation)
            self._await(lambda v: v.get("fullscreen_requested") is True,
                        "GTK consuming its one mapped fullscreen setup request", deadline)
            def current_window():
                state = self._state(deadline)
                if state is None:
                    return None
                joined = gtk_color_join_window(self._desktop(), state,
                                     self.owner.process_owner, self.terminal)
                return (joined, state) if joined is not None else None
            joined, ready = await_condition(current_window, lambda value: value is not None,
                boundary="GTK's live fullscreen peer and actual allocation", seconds=deadline.remaining)
            window, output, rectangle = joined
            self._activate_gtk(window, ready, deadline)
            self._await(lambda v: len(v["exchange"]["calls"]) == 1,
                        "GTK's first real PickColor call", deadline)
            cancelled = self._panel("color-cancel", deadline)
            self._panel_key(cancelled, "esc", deadline)
            self._await(lambda v: v.get("phase") == "cancel-settled",
                        "GTK's positively settled empty cancellation", deadline)
            # The same live helper and same widget are used again. Its actual
            # new GTK call is an additional witness that the old task ended.
            refreshed = self._state(deadline)
            self._activate_gtk(window, ready, deadline)
            self._await(lambda v: len(v["exchange"]["calls"]) == 2,
                        "the same GTK chooser's second real PickColor call", deadline)
            question = self._panel("color-begin", deadline)
            if question.identity == cancelled.identity:
                raise StaleObservation("new GTK request reused the cancelled modal")
            solid = gtk_color_rectangle(refreshed["solid"])
            candidates = [(rectangle[0] + solid[0] + solid[2] * x // 4,
                           rectangle[1] + solid[1] + solid[3] * y // 4)
                          for x in (1, 2, 3) for y in (1, 2, 3)]
            points = [p for p in candidates if not gtk_color_contains(question.rectangle, p)]
            if not points:
                raise ValueError("known GTK color has no point outside the frozen picker panel")
            point = points[0]
            outputs, _bounds = guest_pointer_space(self.guest)
            devices = [index for index, space in outputs.items()
                       if space["guest_rectangle"] == rectangle]
            if len(devices) != 1:
                raise ValueError("GTK output has no exact scanout mapping")
            local = (point[0] - rectangle[0], point[1] - rectangle[1])
            def red(path):
                width, height, pixels = ppm_image(path)
                if (width, height) != rectangle[2:] or len(pixels) != width * height * 3:
                    return False
                offset = (local[1] * width + local[0]) * 3
                return pixels[offset:offset + 3] == bytes((255, 0, 0))
            settle_frame(self.guest, "gtk-known-red", red, device=f"display{devices[0]}", deadline_seconds=deadline.remaining)
            # Each fresh Question focuses Cancel. A routed native Tab selects
            # Begin; the subsequent routed Return starts this same request.
            self._panel_key(question, "tab", deadline)
            self._panel_key(question, "ret", deadline)
            selecting = self._panel("color-confirm", deadline)
            if (not question.identity.endswith(":question")
                    or selecting.identity != question.identity.removesuffix(":question") + ":selecting"):
                raise StaleObservation("selection belongs to another color request or phase")
            if selecting.rectangle != question.rectangle or gtk_color_contains(selecting.rectangle, point):
                raise StaleObservation("the selecting panel moved onto the proven color point")
            self._position(point, output, deadline)
            self._confirm_return(selecting, deadline)
            final = self._await(lambda v: v.get("phase") == "succeeded", "GTK's real color notification", deadline)
            costs = {name: (getattr(metrics, name) - value if type(value) is int else None)
                     for name, value in before.items()}
            costs.update(elapsed_seconds=deadline.clock.monotonic() - began,
                         owned_gtk_processes=1, extra_vm_boots=0,
                         pick_color_requests=2, observer_get_id_round_trips=1)
            atomic_file.write_text(self.guest.work / "gtk-color-picker.json",
                                   json.dumps(dict(final, witness_cost=costs), indent=2))

    def retire(self, *, deadline):
        # Exact owned birth, even when GTK initialization or readiness failed.
        if self.launch_attempted:
            try:
                with operation_scope(deadline, guest=self.guest):
                    log = self.guest.ssh("tail -c 8192 -- " + shlex.quote(self.directory + "/probe.log"),
                                         check=False)
                atomic_file.write_text(self.guest.work / "gtk-color-picker-last.json",
                    json.dumps(dict(state=self.last, desktop=self.last_desktop,
                                    probe_log=log.stdout), indent=2))
            finally:
                self.owner.terminate(deadline)
