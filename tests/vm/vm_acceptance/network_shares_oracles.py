"""
Strict harness evidence checks making no product-policy decisions; adapters must retain producer
identities rather than inferring from paths, logs, or timeouts.
Unknown or incomplete samples never prove empty trees or successful operations.
"""
from __future__ import annotations


from .fixture_backend import equal_json as same_value
from .operation import StaleObservation
from .network_shares_servers import dataset, expected_tree


def correlated(value, scope):
    if type(value) is not dict or not same_value(value.get("scope"), scope):
        raise StaleObservation("network evidence belongs to another allocation, owner or operation")
    phase = value.get("phase")
    if phase not in {"pending", "completed", "failed", "cancelled"}:
        raise ValueError("network receipt omitted its positive operation phase")
    return phase


def finished(value, scope):
    phase = correlated(value, scope)
    if phase == "pending":
        return False
    if phase != "completed" or value.get("complete") is not True:
        raise AssertionError("network operation ended without complete successful evidence")
    return True


def directory_entries(tree, directory):
    prefix = directory + "/" if directory else ""
    return sorted((path[len(prefix):], node["kind"]) for path, node in tree.items()
                  if path != directory and path.startswith(prefix) and "/" not in path[len(prefix):])


def complete_enumeration(value, scope, allocation, kind):
    if not finished(value, scope):
        return False
    tree = expected_tree(allocation, kind)
    expected = {path: [[name, node_kind] for name, node_kind in directory_entries(tree, path)]
                for path, node in tree.items() if node["kind"] == "directory"}
    if not same_value(value.get("directories"), expected):
        raise AssertionError("native enumeration omitted, duplicated or invented a directory entry")
    return True


def exact_download(value, scope, allocation, kind, selected):
    if not finished(value, scope):
        return False
    data = dataset(allocation, kind)[selected.value]
    expected = {"": {"kind": "directory"}, selected.filename: {"kind": "file", "hex": data.hex()}}
    if (value.get("native_pull_complete") is not True
            or not same_value(value.get("tree"), expected)):
        raise AssertionError("download has no complete native pull and exact destination bytes")
    return True


def projected_bridge(value, scope, allocation, kind):
    if not finished(value, scope):
        return False
    tree = expected_tree(allocation, kind)
    if (value.get("bridge_complete") is not True or value.get("bridge_writable") is not True
            or not same_value(value.get("tree"), tree)):
        raise AssertionError("application namespace lacks complete bytes on the writable bridge")
    return True


def terminal_result(value, scope, result):
    phase = correlated(value, scope)
    if phase == "pending":
        return False
    wanted_phase = {"connected": "completed", "cancelled": "cancelled",
                    "certificate-failed": "failed", "certificate-refused": "failed",
                    "disconnected": "completed"}[result]
    if phase != wanted_phase or value.get("result") != result or value.get("terminal") is not True:
        raise AssertionError("network connection did not publish its requested terminal result")
    if result == "certificate-failed":
        if value.get("mount_present") is not True:
            raise AssertionError("certificate failure has no retained exact failed lease")
    elif result != "connected":
        if value.get("mount_absent") is not True or value.get("challenge_absent") is not True:
            raise AssertionError("terminal refusal/disconnect has no positive mount/challenge absence")
    # The independent TLS fixture baseline identifies the unknown run CA.
    # GIO reports BAD_CERTIFICATE without necessarily retaining issuer flags;
    # preserve its real domain/code rather than inventing an issuer reason.
    if result in {"certificate-failed", "certificate-refused"} and not same_value(
            value.get("native_error"), {"domain": "g-tls-error-quark", "code": 2}):
        raise AssertionError("connection failed without native G_TLS_ERROR_BAD_CERTIFICATE evidence")
    return True


def unchanged_sources(value, allocation):
    expected = {kind: expected_tree(allocation, kind) for kind in ("smb", "dav")}
    if (type(value) is not dict or value.get("allocation") != allocation
            or not same_value(value.get("trees"), expected)):
        raise AssertionError("a network fixture source dataset changed")
    return True
