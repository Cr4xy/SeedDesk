"""Complete, session-bound Camera provider discovery without label guesses."""
from __future__ import annotations

from types import SimpleNamespace

from .camera_fixtures import CameraConsent, CameraStop
from .causal_wait import await_condition
from .interactive import semantic_ui_inventory
from .operation import StaleObservation
from .resource_identity import decode_resource
from .semantic_operations import _provider_control
from .ui_outcomes import ControlRef, _ui


def _sources(inventory, session, application, window=None):
    inventory = _ui(SimpleNamespace(inventory=inventory))
    if inventory is None:
        return None
    if inventory["session_id"] != session:
        raise StaleObservation("Camera provider belongs to another desktop session")
    sources = [source for source in inventory["sources"]
               if source.get("application_id") == application
               and (window is None or source.get("window") == window)]
    if window is not None and len(sources) > 1:
        raise ValueError("Camera repeats the owned Settings provider")
    if not sources or any(source.get("status") != "complete" for source in sources):
        return None
    for source in sources:
        if type(source.get("build_id")) is not str or not source["build_id"]:
            return None
        identities = set()
        for index, node in enumerate(source["nodes"]):
            parent = node.get("parent")
            if parent is not None and (type(parent) is not int or not 0 <= parent < index):
                raise ValueError("Camera provider has an invalid parent chain")
            identity = node.get("control_id")
            if identity is not None:
                if (type(identity) is not str or not identity or len(identity.encode()) > 128
                        or any(ord(char) < 32 or 127 <= ord(char) <= 159 for char in identity)
                        or identity in identities):
                    raise ValueError("Camera provider repeats or malforms a control identity")
                identities.add(identity)
    return sources


def _under(nodes, index, parent):
    ancestor = nodes[index].get("parent")
    while ancestor is not None:
        if ancestor == parent:
            return True
        ancestor = nodes[ancestor].get("parent")
    return False


def _reference(source, index, inventory, token):
    return ControlRef.from_node(source["application_id"],
        _provider_control(source, source["nodes"][index], inventory, token))


def camera_inventory_summary(inventory):
    """Bounded diagnostic fields only; never evidence that a control exists."""
    if not isinstance(inventory, dict) or not isinstance(inventory.get("sources"), list):
        return {"available": False}
    sources = [source for source in inventory["sources"] if isinstance(source, dict)
               and source.get("application_id") == "seeddesk-desktop"]
    result = {"available": True, "shell_source_count": len(sources),
              "truncated": len(sources) > 8, "sources": []}
    remaining = 32
    for source in sources[:8]:
        item = {key: source[key][:limit] if type(source.get(key)) is str else None
                for key, limit in (("status", 64), ("build_id", 128))}
        result["sources"].append(item)
        nodes = source.get("nodes")
        if not isinstance(nodes, list):
            item["unavailable"] = "nodes"
            continue
        camera, count = [], 0
        for index, node in enumerate(nodes):
            if (not isinstance(node, dict) or type(node.get("control_id")) is not str
                    or not node["control_id"].startswith("camera.")):
                continue
            count += 1
            if len(camera) < remaining:
                camera.append({"index": index, "control_id": node["control_id"][:128],
                    "role": node["role"][:64] if type(node.get("role")) is str else None,
                    "parent": node.get("parent") if node.get("parent") is None
                    or type(node.get("parent")) is int else "unavailable"})
        item.update(node_count=len(nodes), camera_node_count=count,
                    truncated=count > len(camera), camera_nodes=camera)
        remaining -= len(camera)
    return result


def consent_from_inventory(inventory, session, token):
    token.check()
    sources = _sources(inventory, session, "seeddesk-desktop")
    if sources is None:
        return None
    dialogs = [(source, index) for source in sources for index, node in enumerate(source["nodes"])
               if node.get("role") == "dialog" and node.get("control_id") == "camera.consent"]
    if len(dialogs) > 1:
        raise ValueError("Camera consent has more than one complete dialog owner")
    if not dialogs:
        return None
    source, dialog = dialogs[0]
    controls = {}
    for action in ("camera.allow_for_run", "camera.deny"):
        found = [index for index, node in enumerate(source["nodes"])
                 if node.get("role") == "button" and node.get("control_id") == action
                 and _under(source["nodes"], index, dialog)]
        if len(found) != 1:
            return None
        controls[action] = _reference(source, found[0], inventory, token)
    return CameraConsent(controls["camera.allow_for_run"], controls["camera.deny"])


def stop_from_inventory(inventory, session, window, pid, start_ticks, token):
    token.check()
    if (type(window) is not int or type(pid) is not int or pid <= 0
            or type(start_ticks) is not int or start_ticks <= 0):
        raise ValueError("Camera Stop requires the original window and public caller birth")
    sources = _sources(inventory, session, "settings", window)
    if sources is None:
        return None
    source = sources[0]
    nodes = source["nodes"]
    pages = [index for index, node in enumerate(nodes)
             if node.get("control_id") == "camera-page" and node.get("role") == "page"]
    if len(pages) != 1:
        return None
    matches = []
    unknown = False
    for index, node in enumerate(nodes):
        identity = node.get("control_id", "")
        if not isinstance(identity, str) or not identity.startswith("camera.grant."):
            continue
        if node.get("role") != "list-item" or not _under(nodes, index, pages[0]):
            raise ValueError("Camera grant row has no actual Camera page owner")
        key = decode_resource(node.get("value"))
        if key is None:
            unknown = True
            continue
        if (key.namespace != "camera.grant" or not key.identity.isascii() or not key.identity.isdecimal()
                or not 0 < int(key.identity) <= (1 << 64) - 1 or str(int(key.identity)) != key.identity
                or identity != "camera.grant." + key.identity):
            raise ValueError("Camera row and opaque grant resource disagree")
        if key.incarnation == f"{pid}:{start_ticks}":
            matches.append((index, key))
    if len(matches) > 1:
        raise ValueError("Camera has ambiguous grants for the original public caller")
    if unknown or not matches:
        return None
    row, key = matches[0]
    stops = [index for index, node in enumerate(nodes)
             if node.get("role") == "button" and node.get("control_id") == "camera.stop." + key.identity
             and node.get("parent") == row]
    if len(stops) != 1:
        return None
    return CameraStop(_reference(source, row, inventory, token),
                      _reference(source, stops[0], inventory, token), key)


def plate_from_inventory(inventory, session, token):
    token.check()
    sources = _sources(inventory, session, "seeddesk-desktop")
    if sources is None:
        return None
    for source in sources:
        nodes = source["nodes"]
        for index, node in enumerate(nodes):
            if node.get("role") != "panel" or node.get("label") != "Camera in use":
                continue
            if any(
                child.get("role") == "button"
                and child.get("label") == "Camera details"
                and _under(nodes, child_index, index)
                for child_index, child in enumerate(nodes)
            ):
                return _reference(source, index, inventory, token)
    return None


def observe_camera(guest, predicate, *, deadline, boundary):
    # Recollect only read-only observations. Input is dispatched exactly once
    # by the operation executor after the complete provider has been pinned.
    return await_condition(lambda: predicate(semantic_ui_inventory(guest, within_seconds=deadline.remaining)),
        lambda value: value is not None, boundary=boundary, seconds=deadline.remaining)
