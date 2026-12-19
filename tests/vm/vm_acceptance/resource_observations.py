"""Read one exact resource row and its control from the same owned snapshot."""
from dataclasses import dataclass

from .resource_identity import ResourceKey, RESOURCE_ROLES, decode_resource
from .semantic_operations import _provider_control
from .ui_outcomes import ControlRef, WindowRef, UnsupportedOutcome, _ui, _validate_ref, _window


@dataclass(frozen=True)
class ResourceControl:
    row: ControlRef
    control: ControlRef
    key: ResourceKey


def _stable_id(node):
    value = node.get("control_id")
    return (type(value) is str and bool(value) and len(value.encode("utf-8")) <= 128
            and not any(ord(char) < 32 or 127 <= ord(char) <= 159 for char in value))


def discover_resource_control(owner, key, role, label, observation):
    """Positive discovery only. Absence or clipped evidence grants no authority."""
    if (type(owner) is not WindowRef or type(key) is not ResourceKey
            or type(role) is not str or not role or len(role) > 32
            or type(label) is not str or not label or len(label) > 96):
        raise UnsupportedOutcome("resource discovery requires an exact window, identity and control")
    _validate_ref(owner, observation)
    window, _ = _window(owner, observation)
    if window is None or not window["mapped"]:
        return None
    inventory = _ui(observation)
    if inventory is None:
        return None
    instance = owner.instance
    sources = [source for source in inventory["sources"]
               if source.get("application_id") == instance.application
               and source.get("window") == instance.window]
    if len(sources) > 1:
        raise UnsupportedOutcome("resource discovery repeats its canonical provider")
    if not sources or sources[0].get("status") == "unavailable":
        return None
    source = sources[0]
    if (source.get("status") not in {"complete", "truncated"}
            or type(source.get("build_id")) is not str or not source["build_id"]):
        raise UnsupportedOutcome("resource discovery lacks a current provider identity")
    nodes = source["nodes"]
    rows, resources = [], {}
    identities = set()
    for index, node in enumerate(nodes):
        identity = node.get("control_id")
        if identity is not None:
            if not _stable_id(node) or identity in identities:
                raise UnsupportedOutcome("resource provider repeats or malforms a stable control identity")
            identities.add(identity)
        parent = node.get("parent")
        if parent is not None and (type(parent) is not int or not 0 <= parent < index):
            raise UnsupportedOutcome("resource provider has an invalid parent chain")
        value = node.get("value")
        if type(value) is not dict or value.get("kind") != "resource":
            continue
        if node["role"] not in RESOURCE_ROLES or parent is None or not _stable_id(node):
            raise UnsupportedOutcome("resource identity must belong to a stable row")
        resources[index] = decode_resource(value)
        if resources[index] == key:
            ancestor = parent
            while ancestor is not None and ancestor not in resources:
                ancestor = nodes[ancestor].get("parent")
            # A row may propagate its exact resource to nested controls. Only
            # a new resource tree contributes another independent matching root.
            if ancestor is None or resources[ancestor] != key:
                rows.append(index)
    if len(rows) > 1:
        raise UnsupportedOutcome("resource identity names more than one current row")
    if not rows:
        return None
    row_index = rows[0]
    controls = []
    for index, node in enumerate(nodes):
        if node["role"] != role or node["label"] != label:
            continue
        if index in resources and resources[index] != key:
            continue
        parent = node.get("parent")
        while parent is not None:
            if parent == row_index:
                if not _stable_id(node):
                    raise UnsupportedOutcome("a resource control requires a stable identity")
                controls.append(node)
                break
            # Propagated copies of this same key retain ownership. A foreign
            # or explicitly unknown nested resource cannot donate its controls.
            if parent in resources and resources[parent] != key:
                break
            parent = nodes[parent].get("parent")
    if len(controls) > 1:
        raise UnsupportedOutcome("the resource row contains multiple matching controls")
    if not controls:
        return None
    def reference(node):
        return ControlRef.from_node(instance.application,
            _provider_control(source, node, inventory, observation.token))
    return ResourceControl(reference(nodes[row_index]), reference(controls[0]), key)
