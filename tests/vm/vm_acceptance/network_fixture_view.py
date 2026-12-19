"""Complete exact-window GUI evidence decoder over visible provider data; read counts and missing
sources never count as a focus transition or selected profile.
"""
from __future__ import annotations

from dataclasses import replace

from .ui_outcomes import ControlRef


def network_profile_key(owner, path, uuid):
    # These allocated profiles use NM's ordinary Settings/N paths. Match the
    # renderer's lossless public spelling; the service evidence and native
    # actions retain their independently checked full owner/path/UUID.
    raw = "|".join((owner, path, uuid))
    return raw.replace("~", "~~").replace("/org/freedesktop/NetworkManager/Settings/", "~s")


def network_child_in_scope(anchor, role, identity):
    # A future sibling has no observed leaf/source yet. Retain the actual
    # anchor's window, build, lifetime and parent ancestry, requiring the new
    # exact provider identity in that same observed scope.
    return ControlRef(replace(anchor.selector, role=role, label="", control_id=identity, sources=None))


def network_view_source(inventory, *, window, session, build=None):
    if type(inventory) is not dict or inventory.get("session_id") != session:
        raise ValueError("the network provider belongs to another desktop session")
    sources = [source for source in inventory.get("sources", [])
               if source.get("application_id") == "settings" and source.get("window") == window]
    if len(sources) > 1:
        raise ValueError("the network provider repeats its canonical window")
    if not sources:
        return None
    source = sources[0]
    published_build = source.get("build_id")
    # A broker's unavailable placeholder cannot establish a provider build or
    # any UI outcome. Native process birth is independently fenced by _view.
    if (source.get("status") != "complete" or source.get("nodes_complete") is not True
            or type(published_build) is not str or not published_build):
        return None
    if build is not None and published_build != build:
        raise ValueError("the network provider build changed")
    nodes = source.get("nodes")
    if type(nodes) is not list:
        return None
    identities = [node["control_id"] for node in nodes if node.get("control_id") is not None]
    if len(identities) != len(set(identities)):
        raise ValueError("the network provider repeats a control identity")
    return source


def network_view_focus(source):
    focused = [node for node in source["nodes"] if node.get("interaction", {}).get("focused") is True]
    if len(focused) > 1:
        raise ValueError("the network provider reports ambiguous keyboard focus")
    if not focused:
        return None
    identity = focused[0].get("control_id")
    if type(identity) is not str or not identity:
        raise ValueError("the focused network control has no actual identity")
    return identity


def network_view_selected(source, profile_key):
    rows = [node for node in source["nodes"] if node.get("control_id") == "profile-row:" + profile_key]
    if not rows:
        return None
    if len(rows) != 1 or rows[0].get("role") != "list-item":
        raise ValueError("the selected network profile has no exact row")
    selected = rows[0].get("interaction", {}).get("selected")
    return selected if type(selected) is bool else None


def network_view_feedback(source, profile_key):
    # The sheet renders only the selected profile's editor. A footer alone
    # cannot identify that selection, so require an editor item in this same
    # complete snapshot; saved-profile rows use a different prefix.
    prefix = "profile:" + profile_key + ":"
    if not any(str(node.get("control_id", "")).startswith(prefix) for node in source["nodes"]):
        return None
    slots = [node for node in source["nodes"] if node.get("control_id") == "configuration:status"]
    if not slots:
        return ""
    if len(slots) != 1 or slots[0].get("role") != "label":
        raise ValueError("the network status has no exact visible text slot")
    # Inspection labels are normalized to 96 characters. The renderer also
    # publishes the full actually painted wrapped text; only its explicit
    # complete value can establish either an old status or this failure.
    value = slots[0].get("value")
    if (type(value) is not dict or value.get("kind") != "text" or value.get("complete") is not True
            or type(value.get("text")) is not str):
        return None
    return value["text"]


def network_view_refusal(source, profile_key, permission):
    message = network_view_feedback(source, profile_key)
    return None if message is None else permission in message
