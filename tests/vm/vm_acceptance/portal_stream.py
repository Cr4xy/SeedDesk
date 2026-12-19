"""Strict lifetime evidence for one real public ScreenCast consumer.

Delivery counters prove delivery only. A newly armed random barcode, painted
after an outcome and observed in this same stream, proves a new capture.
"""
from __future__ import annotations

from dataclasses import dataclass
import shlex
import uuid

from capture_marker import CaptureMarker

from .application_operations import ProcessIdentity
from .causal_wait import await_condition
from .operation import StaleObservation, operation_scope
from .owned_process import OwnedProcessSource, launch_source
from .process_retirement import process_retired


def _integer(value, *, zero=False):
    return type(value) is int and value >= (0 if zero else 1)


@dataclass(frozen=True)
class StreamIdentity:
    producer: ProcessIdentity
    session: str
    node_id: int
    node_serial: int
    source_type: int
    logical_size: tuple[int, int]

    @classmethod
    def parse(cls, value):
        if type(value) is not dict:
            raise ValueError("the approved stream identity is not an object")
        session, size = value.get("session"), value.get("logical_size")
        if (type(session) is not str
                or not session.startswith("/org/freedesktop/portal/desktop/session/")
                or len(session.encode()) > 512
                or not _integer(value.get("pid"))
                or not _integer(value.get("start_ticks"), zero=True)
                or not _integer(value.get("node_id"))
                or not _integer(value.get("node_serial"))
                or type(value.get("source_type")) is not int or value["source_type"] not in {1, 2}
                or type(size) is not list or len(size) != 2
                or any(not _integer(dimension) for dimension in size)):
            raise ValueError("the approved stream omitted its exact producer and source identity")
        return cls(ProcessIdentity(value["pid"], value["start_ticks"]), session,
                   value["node_id"], value["node_serial"], value["source_type"], tuple(size))


class StreamObservations:
    """Pin the original producer and source and retain failure permanently."""

    def __init__(self):
        self.producer = None
        self.identity = None
        self.frames = 0
        self.inspected = 0
        self.closed = False
        self.failure = None

    def observe(self, value):
        if self.failure is not None:
            raise self.failure
        try:
            self._observe(value)
        except (ValueError, RuntimeError) as error:
            self.failure = error
            raise
        return value

    def _observe(self, value):
        if type(value) is not dict:
            raise ValueError("the ScreenCast publication is not an object")
        if not value:
            return
        if (not _integer(value.get("pid"))
                or not _integer(value.get("start_ticks"), zero=True)):
            raise ValueError("the ScreenCast producer omitted its process birth")
        producer = ProcessIdentity(value["pid"], value["start_ticks"])
        if self.producer is not None and self.producer != producer:
            raise StaleObservation("the ScreenCast consumer was replaced")
        self.producer = producer
        phase = value.get("phase")
        if phase not in {"starting", "selected", "picker", "streaming", "paused", "cancelled", "closed", "failed"}:
            raise ValueError("the ScreenCast producer reported an unknown phase")
        if phase == "failed":
            raise RuntimeError("the original ScreenCast consumer reported failure")
        frames, inspected = value.get("frames"), value.get("inspected_frames")
        if (not _integer(frames, zero=True) or not _integer(inspected, zero=True)
                or inspected > frames or frames < self.frames or inspected < self.inspected):
            raise ValueError("the ScreenCast delivery counters are malformed or regressed")
        if self.closed and phase != "closed":
            raise StaleObservation("the closed ScreenCast session resumed")
        if phase in {"streaming", "paused"} or self.identity is not None:
            identity = StreamIdentity.parse(value)
            if self.identity is not None and self.identity != identity:
                raise StaleObservation("the original approved ScreenCast source was replaced")
            self.identity = identity
        self.frames, self.inspected = frames, inspected
        self.closed = phase == "closed"
        armed, match = value.get("marker_armed"), value.get("marker_match")
        if armed is not None:
            CaptureMarker(armed)
        if match is not None:
            if (type(match) is not dict or match.get("token") != armed
                    or not _integer(match.get("frame")) or match["frame"] > frames
                    or any(not _integer(match.get(key), zero=True) for key in (
                        "indicator_pixels", "picker_pixels", "selected_pixels", "authentication_pixels"))):
                raise ValueError("the ScreenCast marker omitted its exact sample evidence")

    def require_identity(self, value):
        self.observe(value)
        if self.identity is None:
            raise RuntimeError("ScreenCast has no approved stream identity")
        return self.identity


@dataclass(frozen=True)
class StreamMarker:
    identity: StreamIdentity
    marker: CaptureMarker
    before_frames: int

    @property
    def token(self):
        return self.marker.token

    def terminal_command(self):
        return self.marker.terminal_command()

    def observed(self, state):
        if StreamIdentity.parse(state) != self.identity:
            raise StaleObservation("the capture marker arrived from a replacement stream")
        match = state.get("marker_match")
        if match is None:
            return False
        if state.get("marker_armed") != self.token or match.get("token") != self.token:
            return False
        frame = match.get("frame")
        if type(frame) is not int or frame <= self.before_frames or frame > state["frames"]:
            raise ValueError("the capture marker has no subsequent inspected sample")
        return True


class OwnedPortalClient:
    """Registered before dispatch with signal authority on the original process. Close must await
    the shell's `wait` result because `Closed` precedes GStreamer teardown; session teardown reaps
    descendants.
    """

    def __init__(self, guest, terminal, desktop_uid):
        self.guest, self.terminal = guest, terminal
        self.nonce = uuid.uuid4().hex
        self.path = f"/run/user/{desktop_uid}/seeddesk-portal-vm-{self.nonce}.json"
        self.owner = OwnedProcessSource(guest, terminal.instance, self.nonce,
                                       self.path + ".owner", self.path + ".release")
        self.client = {"state": self.path, "log": self.path + ".log"}
        self.dispatched = False
        self.waited = False

    def start(self, bridge, address, arguments, *, deadline):
        if self.dispatched:
            raise RuntimeError("the owned ScreenCast client was already dispatched")
        command = ("/opt/seeddesk/portal-client", "--address", address,
                   "--state", self.path, *arguments)
        stub, marker = self.path + ".startup.py", self.path + ".started"
        with operation_scope(deadline, guest=self.guest):
            source = launch_source(command, self.nonce, self.owner.owner_path,
                                   self.owner.release_path, seconds=deadline.remaining)
            self.guest.ssh("sudo -u seedtest sh -c " + shlex.quote(
                "umask 077; printf %s " + shlex.quote(source) + " > " + shlex.quote(stub)))
            self.dispatched = True
            bridge.submit_terminal(self.terminal,
                "python3 " + shlex.quote(stub) + " > " + shlex.quote(self.path + ".log")
                + " 2>&1 &\n: > " + shlex.quote(marker), marker, deadline=deadline)
            self.owner.await_owner(deadline)
            self.owner.release(deadline)
        return self.client

    def normal_exit(self, bridge, *, deadline):
        if self.waited:
            raise RuntimeError("the original ScreenCast wait was already consumed")
        owner = self.owner.process_owner
        if owner is None:
            raise RuntimeError("the ScreenCast client has no admitted process birth")
        marker = self.path + ".waited"
        # Bash retains the actual status of this background child. Its atomic
        # command receipt requires status zero and the resumed original prompt.
        self.waited = True
        bridge.submit_terminal(self.terminal, f"wait {owner.pid} && : > " + shlex.quote(marker),
                               marker, deadline=deadline)
        await_condition(lambda: process_retired(self.guest, ProcessIdentity(owner.pid, owner.start_ticks)),
                        bool, boundary="the original ScreenCast child being reaped",
                        seconds=deadline.remaining)

    def retire(self, *, deadline):
        if not self.dispatched:
            return
        with operation_scope(deadline, guest=self.guest):
            self.owner.terminate(deadline)
            owner = self.owner.process_owner
            await_condition(lambda: process_retired(self.guest, ProcessIdentity(owner.pid, owner.start_ticks)),
                            bool, boundary="the owned ScreenCast child being reaped during cleanup",
                            seconds=deadline.remaining)


class OwnedScreencast(OwnedPortalClient):

    def __init__(self, guest, terminal, desktop_uid):
        super().__init__(guest, terminal, desktop_uid)
        self.observations = StreamObservations()
        self.client.update(stream_observations=self.observations, stream_source=self)

    def read(self, deadline):
        publication = self.owner.read_publication(self.path, deadline)
        value = None
        for record in publication.records:
            if record is not None:
                value = self.observations.observe(record)
        if publication.ended and (value is None or value.get("phase") != "closed"):
            raise RuntimeError("the original ScreenCast client ended without its final Closed result")
        return value or {}
