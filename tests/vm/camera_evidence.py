from __future__ import annotations

import hashlib
import copy
import struct


WIDTH, HEIGHT, STRIDE = 64, 32, 64 * 4
FRAME_BYTES = HEIGHT * STRIDE
ROLES = {"camera": ("Video/Source", "Camera"),
         "screen": ("Video/Source", "Screen"), "audio": ("Audio/Source", "Communication")}


def token(value, length):
    return type(value) is str and len(value) == length and all(c in "0123456789abcdef" for c in value)


def positive(value):
    return type(value) is int and value > 0


def pending_camera_request(value, original=None):
    """Keep consent input bound to its still-pending caller and public request."""
    if (value.get("phase") != "picker" or value.get("response_match_installed") is not True
            or not all(positive(value.get(key)) for key in ("pid", "start_ticks", "request_number"))
            or not all(type(value.get(key)) is str and value[key]
                       for key in ("sender", "request_path"))):
        raise ValueError("Camera consent no longer has its original pending public request")
    identity = tuple(value[key] for key in ("pid", "start_ticks", "sender", "request_number", "request_path"))
    if original is not None and identity != original:
        raise ValueError("Camera consent caller or public request was replaced")
    response = value.get("public_response")
    if isinstance(response, dict) and response.get("request") == value["request_number"]:
        raise ValueError("Camera request completed before consent input: " + repr(response))
    return identity


def capture_state(value):
    if (type(value) is not dict or not token(value.get("pad"), 32)
            or value.get("same_pad") is not True
            or type(value.get("task")) is not str or value["task"] not in {"started", "paused", "stopped"}
            or not positive(value.get("boottime_ns"))):
        raise ValueError("Camera has no identified capture task observation")
    for name in ("source", "pipeline"):
        state = value.get(name)
        if (type(state) is not dict or type(state.get("result")) is not str
                or state["result"] not in {"success", "no-preroll"}
                or state.get("current") != "playing" or state.get("pending") != "void-pending"):
            raise ValueError("Camera capture has a local or pending state change")
    return value


def stop_baseline(value, nonce=None):
    baseline = value.get("stop_baseline")
    facts = value.get("remote_facts", [])
    sample = value.get("frame")
    if (not token(value.get("allocation"), 32)
            or not all(positive(value.get(key)) for key in ("pid", "start_ticks"))
            or type(baseline) is not dict or not token(baseline.get("nonce"), 32)
            or nonce is not None and baseline["nonce"] != nonce
            or not all(positive(baseline.get(key)) for key in ("pid", "start_ticks", "request"))
            or baseline.get("pid") != value.get("pid")
            or baseline.get("start_ticks") != value.get("start_ticks")
            or baseline["request"] != 2 or type(value.get("request_number")) is not int
            or value["request_number"] != 2
            or not positive(baseline.get("frame_sequence"))
            or type(sample) is not dict or not positive(sample.get("sequence"))
            or baseline["frame_sequence"] != sample["sequence"]
            or type(facts) is not list or len(facts) != 2
            or any(type(row) is not dict or not positive(row.get("socket_cookie")) for row in facts)
            or facts[0]["socket_cookie"] == facts[1]["socket_cookie"]
            or type(baseline.get("socket_cookies")) is not list
            or any(not positive(cookie) for cookie in baseline["socket_cookies"])
            or baseline.get("socket_cookies") != [row.get("socket_cookie") for row in facts]
            or type(baseline.get("sockets_hup")) is not list or len(baseline["sockets_hup"]) != 2
            or any(item is not False for item in baseline["sockets_hup"])
            or baseline.get("local_close") is not False):
        raise ValueError("Camera Stop has no fresh live caller, frame and socket baseline")
    if sample != inspect_frame(frame(value["allocation"], baseline["frame_sequence"]), value["allocation"]):
        raise ValueError("Camera Stop baseline has no complete prior frame")
    if any(type(value.get(key)) is not str or not value[key] or len(value[key]) > 128
           for key in ("gstreamer_version", "consumer_plugin_version")):
        raise ValueError("Camera Stop omitted its actual consumer versions")
    if capture_state(baseline.get("capture"))["task"] != "started":
        raise ValueError("Camera capture task was not running before Stop")
    return baseline


def closed_capture(value):
    baseline = stop_baseline(value)
    closure = value.get("closure")
    if (type(closure) is not dict or closure.get("local_close") is not False
            or type(closure.get("sockets_hup")) is not list or len(closure["sockets_hup"]) != 2
            or any(item is not True for item in closure["sockets_hup"])
            or closure.get("stream_ended") is not True):
        raise ValueError("Camera revocation has no held socket and stream closure")
    ended = capture_state(closure.get("capture"))
    if (ended["pad"] != baseline["capture"]["pad"] or ended["task"] not in {"paused", "stopped"}
            or ended["boottime_ns"] < baseline["capture"]["boottime_ns"]):
        raise ValueError("Camera has no terminal observation of its running capture task")
    receipts = value.get("socket_closure")
    if type(receipts) is not list or len(receipts) != 2:
        raise ValueError("Camera omitted independent socket HUP receipts")
    for index, receipt in enumerate(receipts):
        if (type(receipt) is not dict or type(receipt.get("call")) is not int or receipt["call"] != index + 1
                or not positive(receipt.get("socket_cookie"))
                or receipt.get("socket_cookie") != baseline["socket_cookies"][index]
                or receipt.get("nonce") != baseline["nonce"] or receipt.get("hup") is not True
                or receipt.get("local_close") is not False or not positive(receipt.get("boottime_ns"))
                or not baseline["capture"]["boottime_ns"] <= receipt["boottime_ns"] <= ended["boottime_ns"]):
            raise ValueError("Camera socket closure was stale, foreign or locally induced")


def frame(allocation, sequence, role="camera"):
    if not token(allocation, 32) or not positive(sequence) or role not in {"camera", "screen"}:
        raise ValueError("synthetic frame identity is malformed")
    header = b"SDCAMERA" + bytes.fromhex(allocation) + struct.pack("<Q", sequence)
    seed = hashlib.sha256(header + role.encode()).digest()
    return header + (seed * ((FRAME_BYTES + len(seed) - 1) // len(seed)))[:FRAME_BYTES - len(header)]


def inspect_frame(data, allocation):
    if len(data) != FRAME_BYTES or data[:8] != b"SDCAMERA" or data[8:24] != bytes.fromhex(allocation):
        raise ValueError("Camera delivered an incomplete or foreign frame")
    sequence = struct.unpack("<Q", data[24:32])[0]
    if data != frame(allocation, sequence):
        raise ValueError("Camera sample has a corrupt payload or belongs to the Screen source")
    return {"allocation": allocation, "sequence": sequence, "bytes": len(data),
            "width": WIDTH, "height": HEIGHT, "stride": STRIDE,
            "sha256": hashlib.sha256(data).hexdigest(), "complete": True}


def graph_nodes(rows, allocation):
    if type(rows) not in (tuple, list) or not token(allocation, 32):
        raise ValueError("Camera graph has no complete allocated registry snapshot")
    result = {}
    for role, (media_class, media_role) in ROLES.items():
        expected = "seeddesk-camera-fixture-" + allocation + "-" + role
        found = [row for row in rows if type(row) is dict and row.get("name") == expected]
        if len(found) != 1:
            raise ValueError("Camera manager graph omitted or duplicated " + role)
        row = found[0]
        if (row.get("class") != media_class or row.get("role") != media_role
                or not positive(row.get("id")) or not positive(row.get("serial"))):
            raise ValueError("Camera manager graph has an invalid " + role + " identity")
        result[role] = row
    if len({row["id"] for row in result.values()}) != 3 or len({row["serial"] for row in result.values()}) != 3:
        raise ValueError("Camera graph controls are not independent nodes")
    return result


def remote_nodes(rows, nodes):
    if type(rows) not in (tuple, list):
        raise ValueError("Camera remote registry did not complete")
    found = [row for row in rows if row.get("id") == nodes["camera"]["id"]]
    if len(found) != 1 or any(found[0].get(key) != nodes["camera"].get(key)
                              for key in ("id", "serial", "name", "class", "role")):
        raise ValueError("Camera remote did not enumerate the original fixture camera")
    controls = {nodes[role]["id"] for role in ("audio", "screen")}
    if any(row.get("id") in controls or row.get("class", "").startswith("Audio/")
           or row.get("class") == "Video/Source" and row.get("role") != "Camera" for row in rows):
        raise ValueError("Camera remote exposed an unrelated media node")


class CameraObservations:
    """Reject stale/foreign/partial evidence permanently, even after later success."""

    def __init__(self, allocation, revision, fixture_sha256):
        if not token(allocation, 32) or not token(revision, 40) or not token(fixture_sha256, 64):
            raise ValueError("Camera requires exact fixture and runtime source identities")
        self.allocation, self.revision, self.fixture_sha256 = allocation, revision, fixture_sha256
        self.producer = None
        self.sequence = 0
        self.last = None
        self.failure = None

    def observe(self, value):
        if self.failure:
            raise self.failure
        try:
            if type(value) is not dict:
                raise ValueError("Camera publication is not a complete object")
            if (value.get("allocation") != self.allocation or value.get("revision") != self.revision
                    or value.get("fixture_sha256") != self.fixture_sha256 or type(value.get("schema")) is not int
                    or value["schema"] != 1
                    or not positive(value.get("pid")) or not positive(value.get("start_ticks"))
                    or not positive(value.get("sequence"))):
                raise ValueError("Camera publication has foreign source or process ownership")
            producer = (value["pid"], value["start_ticks"])
            if self.producer is not None and self.producer != producer:
                raise ValueError("Camera fixture producer was replaced")
            if value["sequence"] < self.sequence or value["sequence"] == self.sequence and value != self.last:
                raise ValueError("Camera evidence changed without a new publication")
            if value.get("phase") == "failed":
                raise RuntimeError("Camera fixture failed: " + str(value.get("error")))
            if value.get("phase") not in {"starting", "ready", "picker", "denied", "enumerated", "streaming", "closed"}:
                raise ValueError("Camera fixture published an unknown phase")
            if self.last is not None and self.last["phase"] == "closed" and value["phase"] != "closed":
                raise ValueError("the closed Camera consumer resumed")
            if value.get("phase") == "denied":
                denial = value.get("denial")
                if (type(denial) is not dict or type(denial.get("response")) is not int or denial.get("response") != 1
                        or denial.get("error") != "denied" or denial.get("fd_received") is not False
                        or denial.get("open_error") != "org.freedesktop.portal.Error.NotAllowed"):
                    raise ValueError("Camera denial omitted its public no-FD result")
            if value.get("phase") in {"enumerated", "streaming", "closed"}:
                nodes = graph_nodes(list(value.get("graph", {}).values()), self.allocation)
                if not positive(value.get("sync")) or value.get("enumeration_transport") != "pw_context_connect_fd":
                    raise ValueError("Camera enumeration has no native returned-FD barrier")
                remote_nodes(value.get("remote_nodes"), nodes)
                if value.get("fds_received") != 2:
                    raise ValueError("Camera did not retain both issued remotes")
                facts = value.get("remote_facts")
                if (type(facts) is not list or len(facts) != 2
                        or any(type(row) is not dict or type(row.get("call")) is not int
                               or row["call"] != index + 1
                               or not positive(row.get("socket_cookie")) or row.get("family") != "AF_UNIX"
                               or row.get("type") != "SOCK_STREAM" or type(row.get("peer")) is not str
                               or not row["peer"].startswith("/run/user/") or not row["peer"].endswith("/pipewire-0")
                               for index, row in enumerate(facts))
                        or facts[0]["peer"] != facts[1]["peer"]
                        or facts[0]["socket_cookie"] == facts[1]["socket_cookie"]):
                    raise ValueError("Camera did not identify two independent native returned sockets")
            if value.get("phase") in {"streaming", "closed"}:
                sample = value.get("frame")
                if type(sample) is not dict or not positive(sample.get("sequence")):
                    raise ValueError("Camera has no positive sample sequence")
                expected = inspect_frame(frame(self.allocation, sample["sequence"]), self.allocation)
                if sample != expected or value.get("consumer_transport") != "GStreamer.pipewiresrc.connect_fd":
                    raise ValueError("Camera frame lacks complete exact source evidence")
            if value.get("phase") == "closed":
                closed_capture(value)
            self.producer, self.sequence, self.last = producer, value["sequence"], copy.deepcopy(value)
            return value
        except (ValueError, RuntimeError) as error:
            self.failure = error
            raise
