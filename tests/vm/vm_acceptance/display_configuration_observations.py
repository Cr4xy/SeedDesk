"""Content-bounded observation predicates for display experiments: must do no input, retry, or
waiting; runner captures baselines before a single action.
"""
from __future__ import annotations

from dataclasses import dataclass
import math
import re

from .operation import StaleObservation
from .journal import journal_events


def _counter(value):
    return type(value) is int and 0 <= value < 2**64


def display_pci_addresses(text):
    """Bind the two fixture qdev names to observed PCI addresses, never order."""
    if type(text) is not str or len(text.encode()) > 65536:
        raise StaleObservation("the emulator PCI inventory is incomplete")
    result = {}
    address = None
    for line in text.splitlines():
        header = re.fullmatch(r"\s*Bus\s+(\d+), device\s+(\d+), function\s+(\d+):\s*", line)
        if header:
            bus, device, function = map(int, header.groups())
            address = f"0000:{bus:02x}:{device:02x}.{function:x}"
        identity = re.fullmatch(r'\s*id "(display[01])"\s*', line)
        if identity:
            name = identity[1]
            if address is None or name in result:
                raise StaleObservation("the emulator display PCI identity is ambiguous")
            result[name] = address
    if set(result) != {"display0", "display1"} or len(set(result.values())) != 2:
        raise StaleObservation("the emulator did not identify both distinct display devices")
    return result


def require_color_custody(before, after):
    """Permit unrelated clock/scene updates, but no replaced pixel producer."""
    def identity(value):
        if type(value.get("session_id")) is not str or not value["session_id"]:
            raise StaleObservation("the SDR observation has no broker session")
        outputs = value.get("outputs", [])
        names = [output.get("name") for output in outputs]
        if len(names) != 2 or len(set(names)) != 2:
            raise StaleObservation("the SDR observation lost its exact output set")
        rows = {}
        for output in outputs:
            rendering = output.get("rendering") or {}
            if not _counter(rendering.get("incarnation")) or rendering["incarnation"] == 0:
                raise StaleObservation("the SDR output has no render lifetime")
            rows[output["name"]] = (output["geometry"], output["scale_percent"], rendering["incarnation"])
        windows = window_color_identity(value)
        return value.get("session_id"), rows, windows
    if identity(before) != identity(after):
        raise StaleObservation("the SDR output or static client changed across its frame read")


def window_color_identity(value):
    if value.get("windows_complete") is not True:
        raise StaleObservation("the SDR client observation is incomplete")
    windows = [window for window in value["windows"] if window.get("application_id") == "desktop-entry"
               and window.get("mapped") is True and window.get("shown") is True]
    if len(windows) != 1 or windows[0].get("client_process") is None:
        raise StaleObservation("the SDR witness has no unique live probe client")
    window = windows[0]
    return (window["id"], window["launch_serial"], window["client_process"], window["geometry"])


def current_color_frame(frame, *, state_revision, baseline, pointer):
    if (frame is None or frame.kind != "scanout" or frame.state_revision < state_revision
            or (frame.device, frame.connector, frame.crtc) != baseline[:3]
            or frame.submission <= baseline[3] or frame.generation_motion_pending):
        return False
    if (len(frame.pointer) != 2 or any(type(value) not in (int, float) or not math.isfinite(value)
                                       for value in frame.pointer)):
        return False
    return all(abs(actual - wanted) < 1 for actual, wanted in zip(frame.pointer, pointer))


def _shell(inventory):
    sources = [source for source in inventory.get("sources", [])
               if source.get("application_id") == "seeddesk-desktop"]
    if (len(sources) != 1 or sources[0].get("status") != "complete"
            or sources[0].get("nodes_complete") is not True):
        return None
    source = sources[0]
    owner = (inventory.get("session_id"), inventory.get("desktop_build_id"), source.get("build_id"))
    if any(type(value) is not str or not value for value in owner):
        raise StaleObservation("the display confirmation has no complete producer identity")
    outputs = [node for node in source["nodes"] if node.get("role") == "output"]
    if any(type(node.get("control_id")) is not str or not node["control_id"] for node in outputs):
        return None
    scopes = {node["control_id"]: node for node in outputs}
    if len(scopes) != len(outputs):
        raise StaleObservation("the display confirmation repeats an output scope identity")
    if not scopes:
        return None
    for scope in scopes.values():
        value = scope.get("value")
        if not value or value.get("kind") != "scope" or value.get("complete") is not True:
            return None
    return owner, scopes, source["nodes"]


@dataclass(frozen=True)
class Confirmation:
    owner: tuple[str, str, str]
    scopes: tuple[str, ...]
    modal: str
    work: str

    @classmethod
    def pending(cls, inventory):
        shell = _shell(inventory)
        if shell is None:
            return None
        owner, scopes, _ = shell
        modal, work = set(), set()
        for scope in scopes.values():
            value = scope["value"]
            prompt, current = value.get("modal"), value.get("work")
            if (not prompt or prompt.get("title") != "Display confirmation"
                    or not current or current.get("state") != "pending"):
                return None
            modal.add(prompt.get("identity"))
            work.add(current.get("identity"))
        if (len(modal) != 1 or len(work) != 1
                or any(type(value) is not str or not value for value in modal | work)):
            raise StaleObservation("the displays disagree about their pending confirmation")
        return cls(owner, tuple(sorted(scopes)), modal.pop(), work.pop())

    def _current(self, inventory):
        shell = _shell(inventory)
        if shell is None:
            return None
        owner, scopes, nodes = shell
        if owner != self.owner or tuple(sorted(scopes)) != self.scopes:
            raise StaleObservation("the pending display confirmation's owner was replaced")
        for scope in scopes.values():
            work = scope["value"].get("work")
            if work is None or work.get("identity") != self.work:
                raise StaleObservation("the pending display work was replaced")
        return scopes, nodes

    def button(self, inventory, label):
        current = self._current(inventory)
        if current is None:
            return None
        scopes, nodes = current
        if any(scope["value"].get("work", {}).get("state") != "pending" for scope in scopes.values()):
            raise StaleObservation("the display work finished before its confirmation press")
        dialogs = {index for index, node in enumerate(nodes)
                   if node.get("role") == "dialog" and node.get("label") == "Display confirmation"
                   and (node.get("control_id") or "").startswith(self.modal + ":output:")}
        for node in nodes:
            if (node.get("role") == "button" and node.get("label") == label
                    and type(node.get("parent")) is int and node["parent"] in dialogs
                    and node.get("interaction", {}).get("enabled") is True
                    and node.get("interaction", {}).get("supports_press") is True):
                return node
        return None

    def completed(self, inventory, *, kept):
        current = self._current(inventory)
        if current is None:
            return False
        scopes, _ = current
        expected = "succeeded" if kept else "failed"
        for scope in scopes.values():
            value = scope["value"]
            state = value["work"].get("state")
            if state in {"succeeded", "failed"} and state != expected:
                raise StaleObservation("the exact display work finished with the wrong result")
            if state != expected or (kept and value.get("modal") is not None):
                return False
        return True


@dataclass(frozen=True)
class SettingsPanel:
    owner: tuple[str, str, str]
    scope: str
    identity: str

    @classmethod
    def observe(cls, inventory):
        shell = _shell(inventory)
        if shell is None:
            return None
        owner, scopes, nodes = shell
        panels = [node for node in nodes if node.get("role") == "panel" and node.get("label") == "Displays & Power"]
        if (len(panels) != 1 or type(panels[0].get("control_id")) is not str
                or not panels[0]["control_id"]):
            return None
        identity = panels[0]["control_id"]
        matching = [key for key, scope in scopes.items()
                    if scope["value"].get("modal") == {"title": "Displays & Power", "identity": identity}]
        if len(matching) != 1:
            return None
        return cls(owner, matching[0], identity)

    def _current(self, inventory):
        shell = _shell(inventory)
        if shell is None:
            return None
        owner, scopes, nodes = shell
        if owner != self.owner or self.scope not in scopes:
            raise StaleObservation("the Settings panel's owner was replaced")
        modal = scopes[self.scope]["value"].get("modal")
        if modal is not None and modal != {"title": "Displays & Power", "identity": self.identity}:
            raise StaleObservation("another modal replaced the retained Settings panel")
        return modal, nodes

    def close_button(self, inventory):
        current = self._current(inventory)
        if current is None:
            return None
        modal, nodes = current
        if modal is None:
            raise StaleObservation("the Settings panel closed before its one press")
        panels = {index for index, node in enumerate(nodes) if node.get("control_id") == self.identity}
        for node in nodes:
            if node.get("role") != "button" or node.get("label") != "Close":
                continue
            parent, visited = node.get("parent"), set()
            while type(parent) is int and 0 <= parent < len(nodes) and parent not in visited:
                if parent in panels:
                    interaction = node.get("interaction", {})
                    if interaction.get("enabled") is True and interaction.get("supports_press") is True:
                        return node
                    break
                visited.add(parent)
                parent = nodes[parent].get("parent")
        return None

    def retired(self, inventory):
        current = self._current(inventory)
        if current is None:
            return False
        modal, nodes = current
        return modal is None and not any(node.get("control_id") == self.identity for node in nodes)


def touch_baseline(report):
    if not _counter(report.get("input_sequence")) or report.get("active_touch_contacts") != []:
        raise StaleObservation("the touch consumer has no idle sequence baseline")
    return report["input_sequence"]


def fresh_touch_down(report, baseline, expected):
    """Return the actual Wayland contact, only while that new contact is down."""
    down = report.get("last_touch_down")
    if not isinstance(down, dict) or not _counter(down.get("sequence")):
        return None
    if down["sequence"] <= baseline:
        return None
    position = down.get("position")
    if (type(down.get("id")) is not int or not isinstance(position, list) or len(position) != 2
            or any(type(value) not in (int, float) or not math.isfinite(value) for value in position)):
        raise StaleObservation("the fresh touch receipt is malformed")
    contacts = report.get("active_touch_contacts")
    if (type(contacts) is not list or any(type(contact) is not int for contact in contacts)
            or contacts != [down["id"]]):
        raise StaleObservation("the fresh touch is not the sole active contact")
    if any(abs(actual - wanted) >= 1 for actual, wanted in zip(position, expected)):
        raise StaleObservation("the fresh portrait touch landed outside its intended client point")
    return down


def matching_touch_release(report, down):
    up = report.get("last_touch_up")
    return (isinstance(up, dict) and _counter(up.get("sequence"))
            and type(up.get("id")) is int and up["sequence"] > down["sequence"]
            and up["id"] == down["id"]
            and report.get("active_touch_contacts") == [])


def first_modeset_precedes_injected_failure(before, after, original):
    failure = "injected second-output modeset failure"
    if not after.startswith(before) or after.count(failure) <= before.count(failure):
        return False
    changed_before_failure = after[len(before):].split(failure, 1)[0]
    changes = journal_events(changed_before_failure, "output_mode_changed")
    return any(change.get("output") == original["name"]
               and (int(change["width"]), int(change["height"])) != (original["width"], original["height"])
               for change in changes)
