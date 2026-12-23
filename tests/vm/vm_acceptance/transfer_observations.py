"""Read-only native and provider receipts for the synthetic MTP case: readers confer no
mutation/cleanup authority, an address is not an attachment lifetime, and an enumeration error is
not emptiness.
"""
import json

from .resource_identity import decode_resource


def _epoch(value):
    return (type(value) is str and len(value) == 32 and value != "0" * 32
            and all(char in "0123456789abcdef" for char in value))


def handle(value, *, service=None):
    if (type(value) is not dict or set(value) != {"service", "id", "epoch"}
            or not _epoch(value["service"]) or not _epoch(value["id"])
            or type(value["epoch"]) is not int or not 0 < value["epoch"] < 2**64
            or service is not None and value["service"] != service):
        raise RuntimeError("the transfer receipt has no complete current handle")
    return value["service"], value["id"], value["epoch"]


def usb_address(value):
    if (type(value) is not dict or set(value) != {"bus", "device"}
            or any(type(value[key]) is not int or not 0 < value[key] <= 65535 for key in value)):
        raise RuntimeError("the transfer receipt has no exact USB address")
    return value["bus"], value["device"]


def complete(value, *, subject):
    if type(value) is not dict or type(value.get("state")) is not str:
        raise RuntimeError(subject + " has no complete native terminal evidence")
    if value["state"] in {"failed", "partial"}:
        # A partial native result cannot be repaired by walking the FUSE tree,
        # or by starting a second scan whose outcome is easier to accept.
        failure = value.get("failure")
        kind = failure.get("kind") if type(failure) is dict else "incomplete"
        allowed = {"missing_package", "permission", "busy", "locked_or_not_offering", "unsupported",
                   "disconnected", "stale", "cancelled", "limit", "io"}
        raise RuntimeError(subject + " did not complete: " + (kind if kind in allowed else "incomplete"))
    if value != {"state": "complete"}:
        raise RuntimeError(subject + " has malformed native terminal evidence")


def watch_receipt(value, *, service, minimum_revision=0):
    """Read an accepted watch revision, rather than retain its changing key."""
    key = decode_resource(value)
    if key is None:
        return None
    if key.namespace != "transfer.observer":
        raise RuntimeError("the transfer observer control names another resource")
    try:
        accepted = json.loads(key.identity)
    except (ValueError, TypeError) as error:
        raise RuntimeError("the transfer observer has no accepted watch receipt") from error
    if (type(accepted) is not dict or set(accepted) != {"registered", "service", "revision", "discovery"}
            or type(accepted["registered"]) is not bool
            or not _epoch(accepted["service"])
            or type(accepted["revision"]) is not int or not 0 <= accepted["revision"] < 2**64):
        raise RuntimeError("the transfer observer watch receipt is incomplete")
    if not accepted["registered"]:
        return None
    if accepted["service"] != service or key.incarnation != service:
        raise RuntimeError("the transfer observer belongs to a replacement service")
    if type(minimum_revision) is not int or not 0 <= minimum_revision < 2**64:
        raise ValueError('the watch baseline must name a valid current native revision')
    if accepted['revision'] < minimum_revision:
        return None
    complete(accepted["discovery"], subject="the accepted transfer watch")
    return accepted["revision"]


def device_resource(value, *, expected_handle, expected_usb):
    key = decode_resource(value)
    if key is None:
        return None
    if key.namespace != "transfer.device":
        raise RuntimeError("the transfer row names another resource")
    try:
        accepted = json.loads(key.identity)
    except (ValueError, TypeError) as error:
        raise RuntimeError("the transfer row has no complete native device receipt") from error
    if type(accepted) is not dict or set(accepted) != {"handle", "usb"}:
        raise RuntimeError("the transfer row has no complete native device receipt")
    expected = handle(expected_handle)
    if (handle(accepted["handle"]) != expected
            or key.incarnation != expected[0] + ":" + str(expected[2])
            or usb_address(accepted["usb"]) != usb_address(expected_usb)):
        raise RuntimeError("the transfer row names a stale or foreign attachment")
    return key


def fresh_replug(previous, current):
    """Requires a new attachment within the same persistent shared service; caller must separately
    prove kernel disappearance first. Numeric USB address reuse is allowed, and epochs identify
    lifetimes without ordering across different IDs.
    """
    before = handle(previous)
    after = handle(current)
    if after[0] != before[0] or after == before:
        raise RuntimeError("the MTP replug has no fresh shared-service attachment arrival")


def listing_page(value, *, object_ref, cursor, seen):
    if (type(value) is not dict or set(value) != {"object", "entries", "cursor", "completeness"}
            or value["object"] != object_ref):
        raise RuntimeError("the native listing names another device folder")
    # Partial without a failure is permitted only for an actual continuation
    # of this retained scan. The terminal page must positively certify EOF.
    if not (value["cursor"] is not None and value["completeness"] == {"state": "partial", "failure": None}):
        complete(value["completeness"], subject="the native device listing")
    entries = value["entries"]
    # A page is bounded; a folder goes on through as many as it needs.
    if type(entries) is not list or len(entries) > 128:
        raise RuntimeError("the native device listing exceeded its declared bound")
    names = set()
    for entry in entries:
        # An entry whose source states no date has no "modified" at all.
        if (type(entry) is not dict
                or set(entry) - {"modified"} != {"name", "display_name", "kind", "size"}
                or type(entry["name"]) is not str or not entry["name"]
                or len(entry["name"].encode()) > 4096 or entry["name"] in {".", ".."}
                or "/" in entry["name"] or "\0" in entry["name"]
                or type(entry["display_name"]) is not str or len(entry["display_name"].encode()) > 4096
                or entry["kind"] not in {"file", "directory", "other"}
                or entry["size"] is not None and (type(entry["size"]) is not int
                                                 or not 0 <= entry["size"] < 2**64)
                or "modified" in entry and (type(entry["modified"]) is not int
                                            or not 0 < entry["modified"] < 2**63)
                or entry["name"] in names or entry["name"] in seen):
            raise RuntimeError("the native listing contains ambiguous or incomplete entries")
        names.add(entry["name"])
    next_cursor = value["cursor"]
    if next_cursor is not None:
        if type(next_cursor) is not dict or set(next_cursor) != {"handle", "offset"}:
            raise RuntimeError("the native listing continuation is incomplete")
        identity = handle(next_cursor["handle"], service=object_ref["mount"]["service"])
        if (type(next_cursor["offset"]) is not int or not 0 < next_cursor["offset"] < 2**32
                or next_cursor["offset"] != len(seen) + len(entries)
                or not entries):
            raise RuntimeError("the native listing continuation made no coherent progress")
        if cursor is not None and (identity != handle(cursor["handle"])
                                   or next_cursor["offset"] <= cursor["offset"]):
            raise RuntimeError("the native listing changed or replayed its retained scan")
    return tuple(entries), next_cursor
