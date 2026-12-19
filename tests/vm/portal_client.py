#!/usr/bin/env python3
"""
Ordinary public-API VM test client knowing no SeedDesk service protocol; calls the freedesktop
portal and consumes PipeWire via GStreamer.
Writes only bounded synthetic-test measurements to JSON state and never writes a captured frame to
disk.
"""

from __future__ import annotations

import argparse
from collections.abc import Callable
import hashlib
import json
import os
from pathlib import Path
import sys
import threading
import time
from urllib.parse import unquote_to_bytes, urlsplit
import zlib

from capture_marker import MarkerScanner

def load_guest_bindings() -> None:
    # The host registry and its tests share this client's pure PNG decoder.
    # D-Bus/GStreamer bindings belong to the guest that executes the client,
    # and must not become accidental prerequisites for inspecting VM cases.
    global dbus, DBusGMainLoop, gi, GLib, Gst
    import dbus
    import dbus.connection
    import dbus.lowlevel
    from dbus.mainloop.glib import DBusGMainLoop
    import gi
    gi.require_version("Gst", "1.0")
    from gi.repository import GLib, Gst


PORTAL_NAME = "org.freedesktop.portal.Desktop"
PORTAL_PATH = "/org/freedesktop/portal/desktop"
SCREENCAST = "org.freedesktop.portal.ScreenCast"
SCREENSHOT = "org.freedesktop.portal.Screenshot"
FILE_CHOOSER = "org.freedesktop.portal.FileChooser"
PRINT = "org.freedesktop.portal.Print"
REMOTE_DESKTOP = "org.freedesktop.portal.RemoteDesktop"
REQUEST = "org.freedesktop.portal.Request"
SESSION = "org.freedesktop.portal.Session"
BUS_NAME = "org.freedesktop.DBus"
BUS_PATH = "/org/freedesktop/DBus"
BUS_INTERFACE = "org.freedesktop.DBus"
NAME_HAS_NO_OWNER = "org.freedesktop.DBus.Error.NameHasNoOwner"
RESPONSE_SUCCESS = 0
RESPONSE_CANCELLED = 1
# Portal's own method refusals (`invalid`/`not_allowed` in `portal_dbus.rs`); `NoReply`, closed bus,
# or unknown method are not refusals.
# Each check matches only the expected refusal error name and re-raises any other error.
INVALID_ARGUMENT = "org.freedesktop.portal.Error.InvalidArgument"
NOT_ALLOWED = "org.freedesktop.portal.Error.NotAllowed"
CALL_TIMEOUT_SECONDS = 150.0
CONTROL_POLL_SECONDS = 0.02
INDICATOR_RGBA = (104, 38, 34, 255)
PICKER_VEIL_RGBA = (0, 0, 0, 214)
SELECTED_RGBA = (70, 156, 92, 255)
AUTHENTICATION_PANEL_RGBA = (26, 26, 26, 255)


class State:
    def __init__(self, path: Path):
        self.path = path
        self.values: dict[str, object] = {
            "phase": "starting",
            "pid": os.getpid(),
            "start_ticks": int(Path("/proc/self/stat").read_text().rsplit(")", 1)[1].split()[19]),
            "frames": 0,
            "inspected_frames": 0,
            "distinct_frames": 0,
            "pts_monotonic": True,
            "max_indicator_pixels": 0,
            "max_picker_pixels": 0,
            "max_selected_pixels": 0,
            "max_authentication_pixels": 0,
            "max_synthetic_window_pixels": 0,
        }
        allocation = os.environ.get("SEEDDESK_PROCESS_ALLOCATION")
        if allocation is not None:
            if len(allocation) != 32 or any(c not in "0123456789abcdef" for c in allocation):
                raise ValueError("the owned process allocation is invalid")
            parent = os.getppid()
            self.values.update(allocation=allocation, parent_pid=parent,
                parent_start_ticks=int(Path(f"/proc/{parent}/stat").read_text().rsplit(")", 1)[1].split()[19]))
        self._lock = threading.Lock()
        self._write()

    def update(self, **values: object) -> None:
        with self._lock:
            self.values.update(values)
            self._write()

    def _increment_frame(self) -> None:
        self.values["frames"] = int(self.values["frames"]) + 1

    def increment_frame(self) -> None:
        """Publish one delivered sample without doing the costly pixel scan."""
        with self._lock:
            self._increment_frame()
            self._write()

    def increment_inspected_frame(
        self,
        digest: str,
        pts: int,
        negotiated: dict[str, object],
        indicator_pixels: int,
        picker_pixels: int,
        selected_pixels: int,
        authentication_pixels: int,
        synthetic_window_pixels: int,
        marker: str | None = None,
    ) -> None:
        with self._lock:
            self._increment_frame()
            hashes = set(self.values.get("frame_hashes", []))
            hashes.add(digest)
            previous = self.values.get("last_pts")
            monotonic = bool(self.values["pts_monotonic"])
            if isinstance(previous, int) and pts <= previous:
                monotonic = False
            self.values.update(
                inspected_frames=int(self.values["inspected_frames"]) + 1,
                distinct_frames=len(hashes),
                frame_hashes=sorted(hashes)[:16],
                last_pts=pts,
                pts_monotonic=monotonic,
                negotiated=negotiated,
                max_indicator_pixels=max(
                    int(self.values["max_indicator_pixels"]), indicator_pixels
                ),
                max_picker_pixels=max(
                    int(self.values["max_picker_pixels"]), picker_pixels
                ),
                max_selected_pixels=max(
                    int(self.values["max_selected_pixels"]), selected_pixels
                ),
                max_authentication_pixels=max(
                    int(self.values["max_authentication_pixels"]),
                    authentication_pixels,
                ),
                max_synthetic_window_pixels=max(
                    int(self.values["max_synthetic_window_pixels"]),
                    synthetic_window_pixels,
                ),
            )
            if marker is not None:
                self.values["marker_match"] = {
                    "token": marker,
                    "frame": self.values["frames"],
                    "indicator_pixels": indicator_pixels,
                    "picker_pixels": picker_pixels,
                    "selected_pixels": selected_pixels,
                    "authentication_pixels": authentication_pixels,
                }
            self._write()

    def _write(self) -> None:
        temporary = self.path.with_name(f".{self.path.name}.{os.getpid()}.new")
        temporary.write_text(  # atomic-write: exempt staged sibling; os.replace publishes it whole
            json.dumps(self.values, sort_keys=True, separators=(",", ":")) + "\n",
            encoding="utf-8",
        )
        os.replace(temporary, self.path)


class PublicPortal:
    """The application's bus as an ordinary client uses it, with no call that
    dbus-python tracks: every call, the bus daemon's included, goes through
    `call`, so none runs under libdbus's 25 seconds."""

    def __init__(self, address: str, state: State):
        DBusGMainLoop(set_as_default=True)
        self.state = state
        self.disconnected = False
        self.responses: dict[str, tuple[int, object]] = {}
        self.closed: set[str] = set()
        # The signal receivers of each well-known sender, which follow its owner,
        # and how many changes of owner the bus has reported for each.
        self.owned: dict[str, list[object]] = {}
        self.owner_changes: dict[str, int] = {}
        self.context = GLib.MainContext.default()
        self.bus, self.unique_name = self.connect(address)
        self.bus.call_on_disconnection(self._disconnected)
        # Portal is D-Bus-activated only and a plain Connection does not auto-activate it, so
        # `StartServiceByName` must run before owner lookups.
        # The bus replies once the portal owns its name or fails to start.
        self.call(BUS_INTERFACE, "StartServiceByName", "su", PORTAL_NAME, 0, path=BUS_PATH, destination=BUS_NAME)
        self.receive(self._response, "Response", REQUEST, PORTAL_NAME, path_keyword="object_path")
        self.receive(self._closed, "Closed", SESSION, PORTAL_NAME, path_keyword="object_path")

    def connect(self, address: str) -> tuple[object, str]:
        """A connection to the application's bus and the unique name the bus
        gave it. dbus.bus.BusConnection registers with a tracked Hello; this
        one is a plain connection, registered by a Hello sent untracked."""
        connection = dbus.connection.Connection(address)
        name = self.call(BUS_INTERFACE, "Hello", "", path=BUS_PATH, destination=BUS_NAME, bus=connection)
        return connection, str(name)

    def receive(self, handler, signal_name: str, interface: str, sender: str, **keywords: object) -> object:
        """
        Deliver `sender`'s `signal_name` signals to `handler` using untracked `AddMatch` and
        `GetNameOwner`.
        Avoids tracked `GetNameOwner` timing out at 25s (which leaves unique-name matching broken
        and every signal unseen), while still tracking owner changes.
        """
        match = self.bus.add_signal_receiver(
            handler, signal_name=signal_name, dbus_interface=interface, bus_name=sender, **keywords
        )
        if not sender.startswith(":") and sender != BUS_NAME:
            if sender not in self.owned:
                self.owned[sender] = []
                self.receive(self._owner_changed, "NameOwnerChanged", BUS_INTERFACE, BUS_NAME,
                             path=BUS_PATH, arg0=sender)
            self.owned[sender].append(match)
            changes = self.owner_changes.get(sender, 0)
            owner = self.owner(sender)
            # A change the bus reported while the lookup was outstanding is
            # newer than the lookup's answer, which a dispatch may hand over
            # first: the change, already applied, wins.
            if self.owner_changes.get(sender, 0) == changes:
                match.set_sender_name_owner(owner)
        self.call(BUS_INTERFACE, "AddMatch", "s", str(match), path=BUS_PATH, destination=BUS_NAME)
        return match

    def owner(self, name: str) -> str:
        try:
            return str(self.call(BUS_INTERFACE, "GetNameOwner", "s", name, path=BUS_PATH, destination=BUS_NAME))
        except dbus.DBusException as error:
            if error.get_dbus_name() != NAME_HAS_NO_OWNER:
                raise
            return ""

    def _owner_changed(self, name: object, _previous: object, owner: object) -> None:
        self.owner_changes[str(name)] = self.owner_changes.get(str(name), 0) + 1
        for match in self.owned.get(str(name), ()):
            match.set_sender_name_owner(str(owner))

    def _response(self, response: object, results: object, object_path: str) -> None:
        self.responses[str(object_path)] = (int(response), results)

    def _closed(self, details: object, object_path: str) -> None:
        del details
        self.closed.add(str(object_path))

    def _disconnected(self, connection: object) -> None:
        del connection
        self.disconnected = True

    def dispatch(self) -> None:
        while self.context.pending():
            self.context.iteration(False)

    def until(self, predicate, description: str, timeout: float | None = None):
        """
        Dispatch until `predicate` answers; with `timeout=None` waits unboundedly for a loaded guest
        (bounded externally by the host test case).
        An explicit `timeout` is a caller-derived bound and used as given.
        """
        deadline = None if timeout is None else time.monotonic() + timeout
        while deadline is None or time.monotonic() < deadline:
            self.dispatch()
            answer = predicate()
            if answer is not None and answer is not False:
                return answer
            time.sleep(CONTROL_POLL_SECONDS)
        raise TimeoutError(f"timed out waiting for {description}")

    def response(self, path: object) -> tuple[int, object]:
        key = str(path)
        return self.until(lambda: self.responses.pop(key, None), f"Response on {key}")

    def call(
        self,
        interface: str,
        member: str,
        signature: str,
        *arguments: object,
        path: str = PORTAL_PATH,
        destination: str = PORTAL_NAME,
        bus: object | None = None,
    ) -> object:
        """
        Call a D-Bus method via untracked `MethodCallMessage` + serial filter (`until`) because
        tracked `dbus-python` calls hit libdbus's 25s `NoReply` limit on loaded guests.
        Waits until reply or bus close (bounded externally by `await_portal_client` and guest
        lifetime); returns None/value/tuple or raises `DBusException`.
        """
        connection = self.bus if bus is None else bus
        message = dbus.lowlevel.MethodCallMessage(
            destination=destination, path=path, interface=interface, method=member
        )
        if arguments:
            message.append(*arguments, signature=signature)
        replies: list[object] = []
        serial = None

        def take(_connection: object, incoming: object) -> int:
            if serial is not None and incoming.get_reply_serial() == serial:
                replies.append(incoming)
                return dbus.lowlevel.HANDLER_RESULT_HANDLED
            return dbus.lowlevel.HANDLER_RESULT_NOT_YET_HANDLED

        def answered() -> object | None:
            if replies:
                return replies[0]
            if not connection.get_is_connected():
                raise dbus.DBusException(
                    f"the bus closed before {interface}.{member} answered",
                    name="org.freedesktop.DBus.Error.Disconnected",
                )
            return None

        connection.add_message_filter(take)
        try:
            serial = connection.send_message(message)
            reply = self.until(answered, f"the reply to {interface}.{member} on {path}")
        finally:
            connection.remove_message_filter(take)
        values = reply.get_args_list()
        if isinstance(reply, dbus.lowlevel.ErrorMessage):
            raise dbus.DBusException(*values, name=reply.get_error_name())
        if not values:
            return None
        return values[0] if len(values) == 1 else tuple(values)

    def wait_closed(self, path: object) -> None:
        key = str(path)
        self.until(lambda: key in self.closed, f"Closed on {key}")


def options(**values: object) -> dbus.Dictionary:
    return dbus.Dictionary(values, signature="sv")


def token(prefix: str) -> str:
    return f"{prefix}_{os.getpid()}_{time.monotonic_ns()}"


def remote_was_refused(portal: PublicPortal, session: object) -> bool:
    """Whether the portal refuses a PipeWire remote before the user approved a
    source: it answers InvalidArgument for a session no picker has started."""
    try:
        remote = portal.call(
            SCREENCAST, "OpenPipeWireRemote", "oa{sv}", dbus.ObjectPath(str(session)), options()
        )
    except dbus.DBusException as error:
        if error.get_dbus_name() != INVALID_ARGUMENT:
            raise
        return True
    os.close(remote.take())
    return False


def another_remote_is_available(portal: PublicPortal, session: object) -> bool:
    """Whether the started session grants one more remote: the portal answers
    NotAllowed once its bounded pool of remotes is spent."""
    try:
        remote = portal.call(
            SCREENCAST, "OpenPipeWireRemote", "oa{sv}", dbus.ObjectPath(str(session)), options()
        )
    except dbus.DBusException as error:
        if error.get_dbus_name() != NOT_ALLOWED:
            raise
        return False
    os.close(remote.take())
    return True


def create_and_select(
    portal: PublicPortal, source_types: int, cursor_mode: int
) -> tuple[str, str]:
    request = portal.call(
        SCREENCAST,
        "CreateSession",
        "a{sv}",
        options(
            handle_token=dbus.String(token("create")),
            session_handle_token=dbus.String(token("session")),
        )
    )
    code, results = portal.response(request)
    if code != RESPONSE_SUCCESS:
        raise RuntimeError(f"CreateSession was refused with response {code}")
    session = str(results["session_handle"])
    select = portal.call(
        SCREENCAST,
        "SelectSources",
        "oa{sv}",
        dbus.ObjectPath(session),
        options(
            handle_token=dbus.String(token("select")),
            types=dbus.UInt32(source_types),
            multiple=dbus.Boolean(False),
            cursor_mode=dbus.UInt32(cursor_mode),
            # Chromium WebRTC requests transient persistence (`1`); SeedDesk deliberately reduces it
            # to a fresh picker with no restore token while completing the flow.
            persist_mode=dbus.UInt32(1),
        ),
    )
    select_code, _ = portal.response(select)
    if select_code != RESPONSE_SUCCESS:
        raise RuntimeError(f"SelectSources was refused with response {select_code}")
    portal.state.update(
        phase="selected",
        session=session,
        preapproval_remote_refused=remote_was_refused(portal, session),
    )
    return str(request), session


def exact_color_count(data: bytes, color: tuple[int, int, int, int]) -> int:
    return data.count(bytes(color))


def decode_png_rgb(data: bytes) -> tuple[int, int, bytes]:
    """Decode the bounded non-interlaced opaque RGB PNG emitted by SeedDesk."""
    if not data.startswith(b"\x89PNG\r\n\x1a\n"):
        raise RuntimeError("Screenshot URI does not contain a PNG")
    position = 8
    width = height = 0
    compressed = bytearray()
    while position + 12 <= len(data):
        length = int.from_bytes(data[position : position + 4], "big")
        kind = data[position + 4 : position + 8]
        end = position + 12 + length
        if end > len(data):
            raise RuntimeError("Screenshot PNG has a truncated chunk")
        payload = data[position + 8 : position + 8 + length]
        checksum = int.from_bytes(data[position + 8 + length : end], "big")
        if zlib.crc32(kind + payload) & 0xFFFFFFFF != checksum:
            raise RuntimeError("Screenshot PNG has a bad chunk checksum")
        if kind == b"IHDR":
            if len(payload) != 13:
                raise RuntimeError("Screenshot PNG has a malformed header")
            width = int.from_bytes(payload[0:4], "big")
            height = int.from_bytes(payload[4:8], "big")
            if payload[8:] != bytes([8, 2, 0, 0, 0]):
                raise RuntimeError("Screenshot PNG is not non-interlaced 8-bit RGB")
        elif kind == b"IDAT":
            compressed.extend(payload)
        elif kind == b"IEND":
            break
        position = end
    if width <= 0 or height <= 0 or width * height > 32 * 1024 * 1024:
        raise RuntimeError("Screenshot PNG dimensions exceed the capture bound")
    channels = 3
    stride = width * channels
    expected = height * (stride + 1)
    inflater = zlib.decompressobj()
    encoded = inflater.decompress(bytes(compressed), expected + 1)
    encoded += inflater.flush()
    if len(encoded) != expected:
        raise RuntimeError("Screenshot PNG has an invalid decompressed length")
    decoded = bytearray(height * stride)
    for row in range(height):
        source = row * (stride + 1)
        filter_kind = encoded[source]
        if filter_kind > 4:
            raise RuntimeError("Screenshot PNG uses an unknown row filter")
        for column in range(stride):
            raw = encoded[source + 1 + column]
            left = (
                decoded[row * stride + column - channels]
                if column >= channels
                else 0
            )
            above = decoded[(row - 1) * stride + column] if row else 0
            upper_left = (
                decoded[(row - 1) * stride + column - channels]
                if row and column >= channels
                else 0
            )
            if filter_kind == 1:
                raw += left
            elif filter_kind == 2:
                raw += above
            elif filter_kind == 3:
                raw += (left + above) // 2
            elif filter_kind == 4:
                estimate = left + above - upper_left
                distances = (
                    abs(estimate - left),
                    abs(estimate - above),
                    abs(estimate - upper_left),
                )
                raw += (left, above, upper_left)[distances.index(min(distances))]
            decoded[row * stride + column] = raw & 0xFF
    return width, height, bytes(decoded)


def exact_rgb_count(data: bytes, color: tuple[int, int, int, int]) -> int:
    return data.count(bytes(color[:3]))


def consume_pipewire(
    portal: PublicPortal,
    session: str,
    node_id: int,
    serial: int,
    state: State,
) -> tuple[Gst.Pipeline, Callable[[], None], int]:
    remote = portal.call(
        SCREENCAST, "OpenPipeWireRemote", "oa{sv}", dbus.ObjectPath(session), options()
    )
    descriptor = remote.take()
    pipeline = Gst.parse_launch(
        "pipewiresrc "
        f"fd={descriptor} target-object={serial} do-timestamp=true "
        "! queue max-size-buffers=2 max-size-bytes=0 max-size-time=0 leaky=downstream "
        "! video/x-raw,format=RGBA "
        "! appsink name=capture emit-signals=false max-buffers=2 drop=true sync=false"
    )
    sink = pipeline.get_by_name("capture")
    received = 0
    markers = MarkerScanner()

    def pull_sample(*, inspect_pixels: bool) -> None:
        nonlocal received
        try:
            with Path(f"{state.path}.marker").open("rb") as request:
                wanted = request.read(33).decode("ascii")
        except FileNotFoundError:
            wanted = None
        if wanted is not None and markers.arm(wanted):
            # This acknowledgment precedes sample delivery. The runner waits
            # for it before it issues the one print in the original terminal.
            state.update(marker_armed=wanted, marker_match=None)
        # Keep Python out of GStreamer's streaming thread: native callbacks raced `Session.Close`
        # retiring the PipeWire node and coredumped before `Closed` was observed.
        # Control thread polls `try-pull-sample` instead while the 2-buffer leaky queue preserves
        # bounded backpressure.
        sample = sink.emit("try-pull-sample", 0)
        if sample is None:
            return
        received += 1
        # PipeWire node owns sample backing memory, so before node removal the test disables pixel
        # inspection while continuing to drain.
        # Because this handshake runs on the control thread, observing it proves any prior pixel
        # copy finished before teardown.
        if not inspect_pixels:
            state.increment_frame()
            return
        # Inspect pixels only for first 4 frames then 1 in 15 (~2/s on >2M-pixel 1080p RGBA) so the
        # consumer doesn't cause SeedDesk backpressure.
        # Always increment frame count on every delivery because a damage-driven source may emit
        # only one frame on resume.
        if not markers.pending and received > 4 and received % 15 != 0:
            state.increment_frame()
            return
        buffer = sample.get_buffer()
        # Do NOT use `MapInfo.data` (borrowed buffer view): PipeWire node teardown mid-delivery
        # crashed `PyBuffer_ToContiguous` in a VM run.
        # `extract_dup` lets GStreamer make an owning copy while holding the buffer's memory
        # references.
        pixels = buffer.extract_dup(0, buffer.get_size())
        caps = sample.get_caps().get_structure(0)
        negotiated = {
            "format": str(caps.get_value("format")),
            "width": int(caps.get_value("width")),
            "height": int(caps.get_value("height")),
            "node_id": node_id,
            "serial": serial,
        }
        state.increment_inspected_frame(
            hashlib.sha256(pixels).hexdigest(),
            int(buffer.pts),
            negotiated,
            exact_color_count(pixels, INDICATOR_RGBA),
            exact_color_count(pixels, PICKER_VEIL_RGBA),
            exact_color_count(pixels, SELECTED_RGBA),
            exact_color_count(pixels, AUTHENTICATION_PANEL_RGBA),
            exact_color_count(pixels, (255, 0, 0, 255))
            + exact_color_count(pixels, (0, 255, 0, 255)),
            markers.inspect(pixels, negotiated["width"], negotiated["height"]),
        )

    if pipeline.set_state(Gst.State.PLAYING) == Gst.StateChangeReturn.FAILURE:
        raise RuntimeError("the real PipeWire consumer could not enter PLAYING")
    return pipeline, pull_sample, descriptor


# The consumer's half of a stalled stream: pipewiresrc and its buffer pool
# log every buffer they take and return, into this client's retained log. Set
# before GStreamer initializes, which is when it reads them.
SCREENCAST_DEBUG_ENVIRONMENT = {
    "GST_DEBUG": "2,pipewiresrc:5,pipewirepool:5",
    "GST_DEBUG_NO_COLOR": "1",
    "PIPEWIRE_DEBUG": "3",
}


def run_screencast(args: argparse.Namespace, state: State) -> None:
    for name, value in SCREENCAST_DEBUG_ENVIRONMENT.items():
        os.environ.setdefault(name, value)
    Gst.init(None)
    portal = PublicPortal(args.address, state)
    _, session = create_and_select(portal, args.types, args.cursor_mode)
    start = portal.call(
        SCREENCAST,
        "Start",
        "osa{sv}",
        dbus.ObjectPath(session),
        dbus.String(""),
        options(handle_token=dbus.String(token("start"))),
    )
    state.update(phase="picker", request=str(start))
    code, results = portal.response(start)
    if args.expect_cancel:
        if code != RESPONSE_CANCELLED:
            raise RuntimeError(f"cancelled Start returned response {code}")
        portal.wait_closed(session)
        state.update(phase="cancelled", response=code, closed=True)
        return
    if code != RESPONSE_SUCCESS:
        raise RuntimeError(f"Start was refused with response {code}")
    streams = results["streams"]
    if len(streams) != 1:
        raise RuntimeError(f"Start returned {len(streams)} streams instead of one")
    node_id, properties = streams[0]
    serial = properties["pipewire-serial"]
    logical_size = [int(value) for value in properties["size"]]
    pipeline, pull_sample, remote_descriptor = consume_pipewire(
        portal, session, int(node_id), int(serial), state
    )
    state.update(
        phase="streaming",
        response=code,
        node_id=int(node_id),
        node_serial=int(serial),
        source_type=int(properties["source_type"]),
        logical_size=logical_size,
        second_remote_available=another_remote_is_available(portal, session),
    )
    paused = False
    draining = False
    try:
        while True:
            portal.dispatch()
            if session in portal.closed:
                state.update(phase="closed", closed=True)
                return
            # Private bus daemon can close when the broker-tracked app exits before PipeWire posts
            # EOS.
            # Observe D-Bus disconnection directly rather than assuming a fixed teardown order
            # across independent transports.
            if portal.disconnected or not portal.bus.get_is_connected():
                if args.accept_transport_close:
                    state.update(
                        phase="closed", closed=True, close_reason="transport"
                    )
                    return
                raise RuntimeError("the application portal bus disconnected")
            if Path(f"{state.path}.close").exists():
                portal.call(SESSION, "Close", "", path=session)
                portal.wait_closed(session)
                state.update(phase="closed", closed=True, closed_by_client=True)
                return
            wants_drain = Path(f"{state.path}.drain").exists()
            if wants_drain != draining:
                draining = wants_drain
                state.update(draining=draining)
            wants_pause = Path(f"{state.path}.pause").exists()
            if wants_pause != paused:
                target = Gst.State.PAUSED if wants_pause else Gst.State.PLAYING
                if pipeline.set_state(target) == Gst.StateChangeReturn.FAILURE:
                    raise RuntimeError(f"PipeWire consumer could not enter {target}")
                paused = wants_pause
                state.update(phase="paused" if paused else "streaming")
            if not paused:
                pull_sample(inspect_pixels=not draining)
            message = pipeline.get_bus().pop_filtered(
                Gst.MessageType.ERROR | Gst.MessageType.EOS
            )
            if message is not None:
                # Even while the holder keeps the private bus open for a descendant, the app's
                # connection can drop before `Session.Closed` reaches this external observer.
                # An already-live stream ending at that boundary is the expected observation when
                # `accept_transport_close` is set.
                if args.accept_transport_close:
                    state.update(
                        phase="closed", closed=True, close_reason="transport"
                    )
                    return
                if message.type == Gst.MessageType.ERROR:
                    error, debug = message.parse_error()
                    failure = f"PipeWire consumer failed: {error}; {debug}"
                else:
                    failure = "PipeWire consumer ended before the portal session"
                # A stream the case did not ask to end that ends is the failure
                # itself, at once and with no clock.
                if not draining:
                    raise RuntimeError(failure)
                # During draining, `Session.Closed` and PipeWire node removal travel over
                # independent transports so media may end first.
                # Publish `pending_failure` and wait unboundedly for `Closed` (clears failure as
                # session end) or bus close (confirms failure).
                state.update(pending_failure=failure)

                def closed_or_lost() -> bool:
                    if session in portal.closed:
                        return True
                    if portal.disconnected or not portal.bus.get_is_connected():
                        raise RuntimeError(
                            f"{failure}; the portal bus then closed before Session.Closed"
                        )
                    return False

                portal.until(closed_or_lost, f"Closed on {session} after its media ended")
                state.update(
                    phase="closed", closed=True, close_reason="session", pending_failure=None
                )
                return
            time.sleep(CONTROL_POLL_SECONDS)
    finally:
        pipeline.set_state(Gst.State.NULL)
        try:
            os.close(remote_descriptor)
        except OSError:
            # pipewiresrc may have consumed the descriptor while tearing its
            # core down; either ownership outcome is a closed remote here.
            pass


def run_screenshot(args: argparse.Namespace, state: State) -> None:
    portal = PublicPortal(args.address, state)
    request = portal.call(
        SCREENSHOT,
        "Screenshot",
        "sa{sv}",
        dbus.String(""),
        options(
            handle_token=dbus.String(token("screenshot")),
            interactive=dbus.Boolean(True),
            modal=dbus.Boolean(True),
            target=dbus.UInt32(args.target),
        ),
    )
    state.update(phase="picker", request=str(request))
    code, results = portal.response(request)
    if args.expect_cancel:
        if code != RESPONSE_CANCELLED or "uri" in results:
            raise RuntimeError("cancelled Screenshot exposed a URI")
        state.update(phase="cancelled", response=code, uri_present=False)
        return
    if code != RESPONSE_SUCCESS:
        raise RuntimeError(f"Screenshot was refused with response {code}")
    uri = str(results["uri"])
    if not uri.startswith("file://"):
        raise RuntimeError("Screenshot returned a non-file URI")
    from urllib.parse import unquote, urlsplit

    parsed = urlsplit(uri)
    path = Path(unquote(parsed.path))
    data = path.read_bytes()
    width, height, pixels = decode_png_rgb(data)
    state.update(
        phase="approved",
        response=code,
        uri=uri,
        readable=True,
        png_bytes=len(data),
        png_sha256=hashlib.sha256(data).hexdigest(),
        path_mode=path.stat().st_mode & 0o777,
        png_size=[width, height],
        indicator_pixels=exact_rgb_count(pixels, INDICATOR_RGBA),
        picker_pixels=exact_rgb_count(pixels, PICKER_VEIL_RGBA),
        selected_pixels=exact_rgb_count(pixels, SELECTED_RGBA),
    )


def nul_path(path: str) -> dbus.ByteArray:
    return dbus.ByteArray(os.fsencode(path) + b"\0")


def fixture_filter(name: str) -> dbus.Struct:
    definitions = {
        "text": ("Text documents", ((0, "*.txt"),)),
        "image": ("PNG images", ((1, "image/png"),)),
    }
    label, rules = definitions[name]
    return dbus.Struct(
        (
            dbus.String(label),
            dbus.Array(
                [
                    dbus.Struct((dbus.UInt32(kind), dbus.String(pattern)))
                    for kind, pattern in rules
                ],
                signature="(us)",
            ),
        )
    )


def file_chooser_options(args: argparse.Namespace) -> dbus.Dictionary:
    values: dict[str, object] = {
        "handle_token": dbus.String(token("files")),
        "modal": dbus.Boolean(not args.non_modal),
    }
    if args.accept_label is not None:
        values["accept_label"] = dbus.String(args.accept_label)
    if args.current_folder is not None:
        values["current_folder"] = nul_path(args.current_folder)
    if args.method == "open":
        values["multiple"] = dbus.Boolean(args.multiple)
        values["directory"] = dbus.Boolean(args.directory)
    elif args.method == "save":
        if args.current_file is not None:
            values["current_file"] = nul_path(args.current_file)
        if args.current_name is not None:
            values["current_name"] = dbus.String(args.current_name)
    else:
        values["files"] = dbus.Array(
            [nul_path(name) for name in args.file], signature="ay"
        )
    if args.filters:
        offered = [fixture_filter("text"), fixture_filter("image")]
        values["filters"] = dbus.Array(offered, signature="(sa(us))")
        values["current_filter"] = fixture_filter(args.current_filter)
    if args.choices:
        values["choices"] = dbus.Array(
            [
                dbus.Struct(
                    (
                        dbus.String("encoding"),
                        dbus.String("Encoding"),
                        dbus.Array(
                            [
                                dbus.Struct(
                                    (dbus.String("utf8"), dbus.String("Unicode"))
                                ),
                                dbus.Struct(
                                    (dbus.String("latin1"), dbus.String("Western"))
                                ),
                            ],
                            signature="(ss)",
                        ),
                        dbus.String("utf8"),
                    )
                ),
                dbus.Struct(
                    (
                        dbus.String("readonly"),
                        dbus.String("Read only"),
                        dbus.Array([], signature="(ss)"),
                        dbus.String("false"),
                    )
                ),
            ],
            signature="(ssa(ss)s)",
        )
    return options(**values)


def file_uri_path(uri: str) -> str:
    parsed = urlsplit(uri)
    if parsed.scheme != "file" or parsed.netloc not in ("", "localhost"):
        raise RuntimeError(f"FileChooser returned an invalid URI {uri!r}")
    raw = unquote_to_bytes(parsed.path)
    if not raw.startswith(b"/") or b"\0" in raw:
        raise RuntimeError("FileChooser returned an invalid file path")
    return os.fsdecode(raw)


def normalized_filter(value: object) -> list[object]:
    label, rules = value
    return [
        str(label),
        [[int(kind), str(pattern)] for kind, pattern in rules],
    ]


def run_file_chooser(args: argparse.Namespace, state: State) -> None:
    portal = PublicPortal(args.address, state)
    if args.wait_trigger:
        # Connect and activate the portal before waiting for `wait_trigger` so the request follows
        # the triggering keystroke immediately.
        # Broker only credits an input to a request for a few seconds, and Python startup on a
        # loaded guest can exceed that.
        state.update(phase="armed")
        portal.until(lambda: os.path.exists(args.wait_trigger), "fixture request trigger")
    if args.probe_path is not None:
        state.update(probe_visible=os.path.exists(args.probe_path))
    chooser_options = file_chooser_options(args)
    method = {"open": "OpenFile", "save": "SaveFile", "save-files": "SaveFiles"}[args.method]
    request = portal.call(
        FILE_CHOOSER,
        method,
        "ssa{sv}",
        dbus.String(args.parent_window),
        dbus.String(args.title),
        chooser_options,
    )
    state.update(phase="picker", request=str(request), method=args.method)
    if args.close_request:
        portal.call(REQUEST, "Close", "", path=str(request))
        state.update(phase="closed", closed_by_client=True)
        return
    code, results = portal.response(request)
    if args.expect_cancel:
        if code != RESPONSE_CANCELLED or len(results) != 0:
            raise RuntimeError(
                f"cancelled FileChooser returned response {code} and {len(results)} results"
            )
        state.update(phase="cancelled", response=code, results_empty=True)
        return
    if code != RESPONSE_SUCCESS:
        raise RuntimeError(f"FileChooser was refused with response {code}")
    uris = [str(uri) for uri in results.get("uris", [])]
    if not uris:
        raise RuntimeError("FileChooser returned no URI")
    paths = [file_uri_path(uri) for uri in uris]
    if args.method == "open":
        readable = []
        writable = []
        contents = []
        listings = []
        for path in paths:
            readable.append(os.access(path, os.R_OK))
            try:
                descriptor = os.open(path, os.O_WRONLY | os.O_CLOEXEC)
            except OSError:
                writable.append(False)
            else:
                os.close(descriptor)
                writable.append(True)
            if os.path.isdir(path):
                contents.append(None)
                listings.append(sorted(os.fsencode(name).hex() for name in os.listdir(path)))
            else:
                with open(path, "rb") as selected:
                    contents.append(selected.read(4096).hex())
                listings.append(None)
    else:
        readable = [os.access(os.path.dirname(path), os.R_OK) for path in paths]
        writable = []
        contents = []
        listings = []
        if args.write_text is not None:
            for path in paths:
                with open(path, "w", encoding="utf-8") as selected:  # atomic-write: exempt writes the file the portal granted, as an application does
                    selected.write(args.write_text)
    selected_choices = [
        [str(identifier), str(selected)]
        for identifier, selected in results.get("choices", [])
    ]
    current_filter = (
        normalized_filter(results["current_filter"])
        if "current_filter" in results
        else None
    )
    state.update(
        phase="approved",
        response=code,
        uris=uris,
        paths=paths,
        path_hex=[os.fsencode(path).hex() for path in paths],
        readable=readable,
        writable=writable,
        contents=contents,
        listings=listings,
        choices=selected_choices,
        current_filter=current_filter,
        sandbox_paths=all(path.startswith("/run/flatpak/doc/") for path in paths),
        written=[os.path.exists(path) for path in paths],
    )


def run_malformed_flood(args: argparse.Namespace, state: State) -> None:
    """Send bounded invalid public calls (no private hook); portal must refuse `Screenshot` missing
    parent window/options with `InvalidArgument` or fail.
    """
    portal = PublicPortal(args.address, state)
    refused = 0
    for index in range(args.calls):
        try:
            portal.call(SCREENSHOT, "Screenshot", "u", dbus.UInt32(index))
        except dbus.DBusException as error:
            if error.get_dbus_name() != INVALID_ARGUMENT:
                raise
            refused += 1
    if refused != args.calls:
        raise RuntimeError(
            f"{args.calls - refused} malformed Screenshot calls were not refused"
        )
    state.update(phase="flooded", calls=args.calls, refused=refused)


class GtkPrintExchange:
    """Observe GTK's real calls; no call or successful response is synthesized."""

    def __init__(self, sender=None):
        self.calls = {}
        self.paths = {}
        self.responses = {}
        self.sender = sender
        self.prepared = None
        self.accepted = None
        self.document = None

    def call(self, member, serial, *, token=None, document=None):
        if (member not in {"PreparePrint", "Print"} or type(serial) is not int or serial <= 0
                or serial in self.calls or member in self.calls.values()):
            raise ValueError("GTK repeated or misidentified a print method")
        if member == "Print":
            if self.prepared is None or type(token) is not int or token != self.prepared:
                raise ValueError("GTK did not consume this preparation's token")
            if (type(document) is not dict or type(document.get("bytes")) is not int
                    or not 0 < document["bytes"] <= 2097152
                    or type(document.get("sha256")) is not str or len(document["sha256"]) != 64
                    or any(c not in "0123456789abcdef" for c in document["sha256"])):
                raise ValueError("GTK Print omitted its actual PDF descriptor evidence")
            self.document = document
        self.calls[serial] = member

    def reply(self, serial, sender, path):
        if serial not in self.calls:
            raise ValueError("the GTK print reply names another method call")
        member = self.calls[serial]
        if (type(sender) is not str or not sender.startswith(":")
                or self.sender is not None and sender != self.sender
                or type(path) is not str or len(path.encode()) > 512
                or not path.startswith("/org/freedesktop/portal/desktop/request/")
                or member in self.paths or path in self.paths.values()):
            raise ValueError("the GTK print reply changed its portal or request identity")
        self.sender = sender
        self.paths[member] = path
        self._consume(member)

    def response(self, sender, path, code, values):
        key = (sender, path)
        if key in self.responses or len(self.responses) >= 32:
            raise ValueError("the GTK print connection repeated or flooded a response")
        self.responses[key] = (code, values)
        for member in self.paths:
            self._consume(member)

    def _consume(self, member):
        response = self.responses.get((self.sender, self.paths[member]))
        if response is None:
            return
        code, values = response
        if type(code) is not int or code != 0 or type(values) is not dict:
            raise ValueError("GTK's exact print request was not accepted")
        if member == "PreparePrint":
            token = values.get("token")
            if type(token) is not int or token <= 0 or "settings" not in values:
                raise ValueError("GTK preparation omitted its actual settings and token")
            self.prepared = token
        else:
            job = values.get("seeddesk-job-id")
            if type(job) is not int or job <= 0 or self.document is None:
                raise ValueError("GTK Print omitted its actual CUPS job or PDF")
            self.accepted = job

    def publication(self):
        value = dict(toolkit="GTK 3")
        if "PreparePrint" in self.paths:
            value.update(phase="picker", request=self.paths["PreparePrint"],
                         prepare_request=self.paths["PreparePrint"], portal_sender=self.sender)
        if "Print" in self.paths:
            value.update(phase="submitted", request=self.paths["Print"], token=self.prepared,
                         document=self.document)
        if self.accepted is not None:
            value.update(phase="accepted", response=0, job=self.accepted,
                         response_request=self.paths["Print"],
                         method_calls={member: serial for serial, member in self.calls.items()})
        return value


def run_gtk_printing(args: argparse.Namespace, state: State) -> None:
    import math
    import queue
    import stat

    if not math.isfinite(args.completion_seconds) or args.completion_seconds <= 0:
        raise ValueError("GTK printing requires the caller's remaining operation deadline")
    # One hang guard starts before GTK, including its consent dialog. A late
    # method reply never starts a fresh response wait or repeats the print.
    deadline = time.monotonic() + args.completion_seconds
    os.environ["GTK_USE_PORTAL"] = "1"
    os.environ["DBUS_SESSION_BUS_ADDRESS"] = args.address
    gi.require_version("Gtk", "3.0")
    from gi.repository import Gtk, Gio
    Gtk.init([])
    connection = Gio.bus_get_sync(Gio.BusType.SESSION, None)
    portal_owner = connection.call_sync("org.freedesktop.DBus", "/org/freedesktop/DBus",
        "org.freedesktop.DBus", "GetNameOwner", GLib.Variant("(s)", (PORTAL_NAME,)),
        GLib.VariantType.new("(s)"), Gio.DBusCallFlags.NONE,
        max(1, int((deadline - time.monotonic()) * 1000)), None).unpack()[0]
    exchange = GtkPrintExchange(portal_owner)
    messages, watched, failures = queue.SimpleQueue(), set(), []
    loop = GLib.MainLoop()
    operation = Gtk.PrintOperation()
    parent = Gtk.Window(title="SeedDesk printing fixture")
    parent.set_default_size(400, 240)
    parent.add(Gtk.Label(label="This window owns the test print request."))
    parent.show_all()

    def inspect_document(message, handle):
        descriptors = message.get_unix_fd_list()
        if descriptors is None:
            raise ValueError("GTK's Print method carried no file descriptor")
        descriptor = descriptors.get(handle)
        try:
            before = os.fstat(descriptor)
            if not stat.S_ISREG(before.st_mode) or not 0 < before.st_size <= 2097152:
                raise ValueError("GTK's Print descriptor is not a bounded regular document")
            data = os.pread(descriptor, before.st_size + 1, 0)
            after = os.fstat(descriptor)
            if (len(data) != before.st_size or not data.startswith(b"%PDF-")
                    or (before.st_size, before.st_mtime_ns) != (after.st_size, after.st_mtime_ns)):
                raise ValueError("GTK's complete Print document changed while being observed")
            return dict(bytes=len(data), sha256=hashlib.sha256(data).hexdigest())
        finally:
            os.close(descriptor)

    def drain():
        try:
            while not messages.empty():
                incoming, message = messages.get_nowait()
                if isinstance(message, Exception):
                    raise message
                kind = message.get_message_type()
                body = message.get_body().unpack()
                if not incoming:
                    member = message.get_member()
                    if member == "Print":
                        exchange.call(member, message.get_serial(), token=body[3].get("token"),
                                      document=inspect_document(message, body[2]))
                    else:
                        exchange.call(member, message.get_serial())
                elif kind == Gio.DBusMessageType.METHOD_RETURN:
                    exchange.reply(message.get_reply_serial(), message.get_sender(), body[0])
                elif kind == Gio.DBusMessageType.ERROR:
                    raise RuntimeError("GTK's actual portal method returned an error: " + str(body))
                else:
                    exchange.response(message.get_sender(), message.get_path(), body[0], body[1])
                publication = exchange.publication()
                if "phase" in publication:
                    state.update(**publication)
            if exchange.accepted is not None:
                loop.quit()
        except Exception as error:
            failures.append(error)
            operation.cancel()
            loop.quit()
        return GLib.SOURCE_REMOVE

    def observe(_connection, message, incoming, *_unused):
        # GDBus invokes filters on its IO thread. Queue references only; file
        # reads, validation and state publication happen in the main context.
        try:
            kind = message.get_message_type()
            if (not incoming and kind == Gio.DBusMessageType.METHOD_CALL
                    and message.get_destination() in {PORTAL_NAME, portal_owner}
                    and message.get_interface() == "org.freedesktop.portal.Print"
                    and message.get_path() == PORTAL_PATH
                    and message.get_member() in {"PreparePrint", "Print"}):
                watched.add(message.get_serial())
            elif not (incoming and (
                    kind in {Gio.DBusMessageType.METHOD_RETURN, Gio.DBusMessageType.ERROR}
                    and message.get_reply_serial() in watched
                    or kind == Gio.DBusMessageType.SIGNAL
                    and message.get_interface() == REQUEST and message.get_member() == "Response")):
                return message
            messages.put((incoming, message))
        except Exception as error:
            messages.put((incoming, error))
        GLib.idle_add(drain)
        return message

    def expired():
        failures.append(TimeoutError("GTK's originating print operation expired"))
        operation.cancel()
        loop.quit()
        return GLib.SOURCE_REMOVE

    subscription = connection.signal_subscribe(PORTAL_NAME, REQUEST, "Response", None, None,
        Gio.DBusSignalFlags.NONE, lambda *_unused: None)
    observer = connection.add_filter(observe)
    timer = GLib.timeout_add(max(1, int((deadline - time.monotonic()) * 1000)), expired)
    try:
        operation.set_n_pages(1)
        operation.set_job_name(args.title or "SeedDesk GTK printing fixture")
        print_settings = Gtk.PrintSettings()
        print_settings.set_n_copies(2)
        print_settings.set_duplex(Gtk.PrintDuplex.VERTICAL)
        print_settings.set("paper-format", "iso_a4_210x297mm")
        operation.set_print_settings(print_settings)
        def draw_page(_operation, context, _page):
            cairo = context.get_cairo_context()
            cairo.set_source_rgb(0.2, 0.4, 0.6)
            cairo.rectangle(20, 20, 100, 60)
            cairo.fill()
        operation.connect("draw-page", draw_page)
        result = operation.run(Gtk.PrintOperationAction.PRINT_DIALOG, parent)
        drain()
        if result != Gtk.PrintOperationResult.APPLY and not failures:
            raise RuntimeError(f"GTK printing failed: {result}")
        if exchange.accepted is None and not failures:
            loop.run()
        if failures:
            raise failures[0]
        if exchange.accepted is None:
            raise RuntimeError("GTK has no exact successful Print response")
        state.update(**exchange.publication())
    finally:
        connection.remove_filter(observer)
        connection.signal_unsubscribe(subscription)
        if GLib.MainContext.default().find_source_by_id(timer) is not None:
            GLib.source_remove(timer)
        parent.destroy()


def run_printing(args: argparse.Namespace, state: State) -> None:
    if args.gtk:
        run_gtk_printing(args, state)
        return
    portal = PublicPortal(args.address, state)
    prepared = 0
    if args.prepare:
        request = portal.call(
            PRINT, "PreparePrint", "ssa{sv}a{sv}a{sv}", args.parent_window, args.title or "Isolated print fixture",
            options(**{"n-copies": "2", "duplex": "vertical", "paper-format": "iso_a4_210x297mm"}),
            options(), options(handle_token=token("prepare"), modal=not args.non_modal),
        )
        state.update(phase="picker", request=str(request))
        code, result = portal.response(request)
        if code != 0 or int(result.get("token", 0)) == 0:
            raise RuntimeError(f"PreparePrint failed: {code}")
        prepared = int(result["token"])
        settings = result["settings"]
        if str(settings["n-copies"]) != "1" or int(result.get("seeddesk-copies", 0)) != 2 or str(settings["duplex"]) != "vertical":
            raise RuntimeError(f"PreparePrint lost supported options: {settings}")
        if float(result["page-setup"]["Width"]) != 210.0:
            raise RuntimeError("PreparePrint returned the wrong paper geometry")
        state.update(phase="prepared", token=prepared)
        if args.wait_submit:
            portal.until(lambda: os.path.exists(args.wait_submit), "fixture submission trigger")
    with open(args.document, "rb") as document:
        request = portal.call(
            PRINT, "Print", "ssha{sv}", args.parent_window, args.title or "Isolated print fixture",
            dbus.types.UnixFd(document.fileno()),
            options(handle_token=token("print"), token=dbus.UInt32(prepared), modal=not args.non_modal),
        )
    state.update(phase="submitted" if prepared else "picker", request=str(request))
    if args.close_request:
        portal.call(REQUEST, "Close", "", path=str(request))
        state.update(phase="closed")
        return
    code, result = portal.response(request)
    if args.expect_response is not None:
        if code != args.expect_response:
            raise RuntimeError(f"Print returned {code}, expected {args.expect_response}: {result}")
        state.update(phase="checked", response=code)
        return
    if code != 0 or int(result.get("seeddesk-job-id", 0)) == 0:
        raise RuntimeError(f"Print failed: {code}: {result}")
    if prepared:
        # The portal refuses a spent preparation token as an invalid argument
        # (portal_print.rs); any other error says nothing about the token.
        try:
            with open(args.document, "rb") as document:
                portal.call(PRINT, "Print", "ssha{sv}", "", "Token reuse",
                            dbus.types.UnixFd(document.fileno()),
                            options(handle_token=token("reuse"), token=dbus.UInt32(prepared)))
        except dbus.DBusException as error:
            if error.get_dbus_name() != INVALID_ARGUMENT:
                raise
        else:
            raise RuntimeError("Print reused a consumed preparation token")
    state.update(phase="accepted", response=code, job=int(result["seeddesk-job-id"]), reuse_refused=bool(prepared))

class ShortcutPublication:
    """One producer's bounded, immutable signal and command history."""

    def __init__(self, state, allocation, sender, portal_owner):
        if (type(allocation) is not str or len(allocation) != 32
                or any(c not in "0123456789abcdef" for c in allocation)
                or state.values.get("allocation") != allocation):
            raise ValueError("shortcut startup does not match its held allocation")
        self.state = state
        self.sequence = 0
        self.values = dict(shortcut_schema=1, allocation=allocation, nonce=allocation, sender=sender,
            portal_owner=portal_owner, phase="creating", events=[], event_ordinal=0,
            commands=[], foreign=[], configured=False, changed=False)
        self.failure = None
        self.publish()

    def publish(self, **fields):
        self.values.update(fields)
        self.sequence += 1
        # Snapshot lists as well: a later callback cannot rewrite an already
        # published ordinal while State writes its atomic JSON record.
        self.state.update(**self.values, sequence=self.sequence)

    def refuse(self, reason):
        self.failure = reason
        self.publish(phase="failed", protocol_failure=reason)

    def check(self):
        if self.failure is not None:
            raise RuntimeError("shortcut client refused " + self.failure)

    def transition(self, name, handle, action, timestamp, *, sender):
        if (sender != self.values["portal_owner"] or str(handle) != self.values.get("session")
                or str(action) != "talk"):
            self.refuse("foreign_signal")
            return
        events = self.values["events"]
        ordinal = len(events) + 1
        if ordinal > 128 or name != ("activated" if ordinal % 2 else "deactivated"):
            self.refuse("signal_order_or_overflow")
            return
        events = events + [dict(ordinal=ordinal, event=name, session=str(handle),
                                id=str(action), timestamp=int(timestamp))]
        self.publish(events=events, event_ordinal=ordinal)

    def admit(self, command):
        self.check()
        fields = ("allocation", "pid", "start_ticks", "sender", "portal_owner", "session", "bind_request")
        current = {**self.state.values, **self.values}
        history = self.values["commands"]
        if (type(command) is not dict or set(command) != {*fields, "schema", "ordinal", "nonce", "operation"}
                or type(command["schema"]) is not int or command["schema"] != 1
                or any(type(command[name]) is not type(current.get(name))
                       or command[name] != current.get(name) for name in fields)
                or type(command["ordinal"]) is not int or command["ordinal"] != len(history) + 1
                or len(history) >= 16 or history and history[-1]["stage"] != "completed"
                or type(command["nonce"]) is not str or len(command["nonce"]) != 32
                or any(c not in "0123456789abcdef" for c in command["nonce"])
                or any(item["nonce"] == command["nonce"] for item in history)
                or command["operation"] not in {"configure", "close", "list"}
                or self.values["phase"] != "bound"):
            self.refuse("stale_or_duplicate_command")
            self.check()
        issued = {name: command[name] for name in ("ordinal", "nonce", "operation")}
        issued.update(stage="issued", event_ordinal=self.values["event_ordinal"])
        # Consume admission before the public API can have effects.
        self.publish(commands=history + [issued])
        return issued

    def complete(self, issued, **fields):
        self.check()
        history = self.values["commands"]
        if not history or history[-1] is not issued or issued["stage"] != "issued":
            raise RuntimeError("shortcut completion belongs to another command")
        completed = {**issued, "stage": "completed", "event_ordinal": self.values["event_ordinal"]}
        self.publish(commands=history[:-1] + [completed], **fields)


def run_global_shortcuts(args: argparse.Namespace, state: State) -> None:
    """An ordinary v2 client: no access to SeedDesk's policy or keyboard state."""
    state.update(parent_pid=os.getppid())
    portal = PublicPortal(args.address, state)
    owner = portal.owner(PORTAL_NAME)
    if not owner:
        raise RuntimeError("no portal owns its name on the application's bus")
    journal = ShortcutPublication(state, args.allocation, portal.unique_name, owner)
    interface = "org.freedesktop.portal.GlobalShortcuts"
    responses, consumed, closed = {}, set(), set()

    def response_signal(code, result, *, object_path, sender):
        path = str(object_path)
        if sender != owner or path in responses or path in consumed:
            journal.refuse("duplicate_or_foreign_response")
        else:
            responses[path] = (int(code), result)

    def closed_signal(details, *, object_path, sender):
        del details
        if sender != owner or str(object_path) != journal.values.get("session") or str(object_path) in closed:
            journal.refuse("duplicate_or_foreign_close")
        else:
            closed.add(str(object_path))

    portal.receive(response_signal, "Response", REQUEST, owner, path_keyword="object_path", sender_keyword="sender")
    portal.receive(closed_signal, "Closed", SESSION, owner, path_keyword="object_path", sender_keyword="sender")

    def check_owner():
        journal.check()
        if portal.owner(PORTAL_NAME) != owner:
            journal.refuse("portal_owner_replaced")
            journal.check()

    def response(path):
        path = str(path)
        def ready():
            check_owner()
            return responses.get(path)
        result = portal.until(ready, "the exact owned shortcut request response")
        consumed.add(path)
        del responses[path]
        return result

    def wait_closed():
        def ready():
            check_owner()
            return str(session) in closed
        portal.until(ready, "the exact owned shortcut Session.Closed")

    version = int(portal.call("org.freedesktop.DBus.Properties", "Get", "ss", interface, "version", destination=owner))
    if version != 2:
        raise RuntimeError(f"GlobalShortcuts version {version}, expected 2")
    request = portal.call(interface, "CreateSession", "a{sv}", options(handle_token=dbus.String(token("create")), session_handle_token=dbus.String(token("session"))), destination=owner)
    journal.publish(create_request=str(request))
    code, results = response(request)
    if code:
        raise RuntimeError(f"CreateSession failed: {code}")
    session = dbus.ObjectPath(str(results["session_handle"]))
    journal.publish(session=str(session), create_response=code)
    def transition(name, handle, action, timestamp, details, *, sender):
        del details
        journal.transition(name, handle, action, timestamp, sender=sender)
    def changed(handle, shortcuts, *, sender):
        if sender == owner and str(handle) == str(session):
            journal.publish(shortcuts=[[str(i), str(p.get("trigger_description", ""))] for i, p in shortcuts], changed=True)
        else:
            journal.refuse("foreign_binding_change")
    portal.receive(lambda *a, **k: transition("activated", *a, **k), "Activated", interface, owner, path=PORTAL_PATH, sender_keyword="sender")
    portal.receive(lambda *a, **k: transition("deactivated", *a, **k), "Deactivated", interface, owner, path=PORTAL_PATH, sender_keyword="sender")
    portal.receive(changed, "ShortcutsChanged", interface, owner, path=PORTAL_PATH, sender_keyword="sender")
    # Another connection on the very same bus must not borrow this session:
    # the portal refuses it as not allowed. Any other error, NoReply from a
    # portal that never answered among them, says nothing about isolation.
    outsider, _ = portal.connect(args.address)
    isolated = False
    try:
        portal.call(interface, "ListShortcuts", "oa{sv}", session, options(), destination=owner, bus=outsider)
    except dbus.DBusException as error:
        if error.get_dbus_name() != NOT_ALLOWED:
            raise
        isolated = True
    finally:
        outsider.close()
    if not isolated:
        raise RuntimeError("Another sender inherited the shortcut session")
    actions = dbus.Array([dbus.Struct((dbus.String(args.action), options(description=dbus.String("Push to talk"), preferred_trigger=dbus.String(args.trigger))))], signature="(sa{sv})")
    request = portal.call(interface, "BindShortcuts", "oa(sa{sv})sa{sv}", session, actions, "", options(handle_token=dbus.String(token("bind"))), destination=owner)
    journal.publish(phase="approving", bind_request=str(request), isolated=isolated)
    if args.close_request:
        portal.call(REQUEST, "Close", "", path=str(request), destination=owner)
        wait_closed()
        journal.publish(phase="cancelled")
        return
    code, result = response(request)
    journal.publish(phase="bound" if code == 0 else "refused", response=code, shortcuts=[[str(i), str(p.get("trigger_description", ""))] for i, p in result.get("shortcuts", [])])
    if code:
        return
    control = args.state.with_suffix(".control")
    # No lifetime of its own: the commands come when the case sends them,
    # however late a loaded guest makes that, and the case's wait for this
    # client's state and the guest's lifetime bound a client left waiting.
    while True:
        portal.dispatch()
        check_owner()
        if str(session) in closed:
            journal.publish(phase="closed")
            return
        if control.exists():
            data = control.read_bytes()
            if len(data) > 4096:
                raise ValueError("shortcut command exceeded its bound")
            command = json.loads(data)
            issued = journal.admit(command)
            control.unlink()
            if issued["operation"] == "close":
                portal.call(SESSION, "Close", "", path=str(session), destination=owner)
                wait_closed()
                journal.complete(issued, phase="closed")
                return
            if issued["operation"] == "configure":
                portal.call(interface, "ConfigureShortcuts", "osa{sv}", session, "", options(), destination=owner)
                check_owner()
                journal.complete(issued, configured=True)
            if issued["operation"] == "list":
                code, result = response(portal.call(interface, "ListShortcuts", "oa{sv}", session, options(), destination=owner))
                if code:
                    raise RuntimeError("the owned shortcut list request was refused")
                journal.complete(issued, list_response=code, shortcuts=[[str(i), str(p.get("trigger_description", ""))] for i, p in result.get("shortcuts", [])])
        time.sleep(CONTROL_POLL_SECONDS)


def run_remote_input(args, state):
    """The sole VM probe: a consented EIS descriptor must close across VT loss."""
    import select
    import ctypes
    portal = PublicPortal(args.address, state)
    operation_end = time.monotonic() + args.seconds
    original_until = portal.until
    def until(predicate, description, timeout=None):
        remaining = operation_end - time.monotonic()
        if remaining <= 0:
            raise TimeoutError("the remote input operation deadline ended")
        return original_until(predicate, description,
                              timeout=remaining if timeout is None else min(timeout, remaining))
    portal.until = until
    code, result = portal.response(portal.call(REMOTE_DESKTOP, "CreateSession", "a{sv}", options(
        handle_token=token("remote_create"), session_handle_token=token("remote_session"))))
    if code:
        raise RuntimeError("RemoteDesktop CreateSession was refused")
    session = dbus.ObjectPath(result["session_handle"])
    code, _ = portal.response(portal.call(REMOTE_DESKTOP, "SelectDevices", "oa{sv}", session, options(
        handle_token=token("remote_devices"), types=dbus.UInt32(3))))
    if code:
        raise RuntimeError("RemoteDesktop SelectDevices was refused")
    started = portal.call(REMOTE_DESKTOP, "Start", "osa{sv}", session, "", options(handle_token=token("remote_start")))
    state.update(phase="picker", session=str(session))
    code, result = portal.response(started)
    if code or int(result.get("devices", 0)) != 3:
        raise RuntimeError("fresh remote consent did not grant keyboard and pointer")
    endpoint = portal.call(REMOTE_DESKTOP, "ConnectToEIS", "oa{sv}", session, options()).take()
    ei = ctypes.CDLL("libei.so.1")
    pointer = ctypes.c_void_p
    for name, result, arguments in [
        ("ei_new_sender", pointer, [pointer]),
        ("ei_setup_backend_fd", ctypes.c_int, [pointer, ctypes.c_int]),
        ("ei_dispatch", None, [pointer]), ("ei_get_event", pointer, [pointer]),
        ("ei_event_get_type", ctypes.c_int, [pointer]),
        ("ei_event_get_seat", pointer, [pointer]),
        ("ei_event_unref", pointer, [pointer]), ("ei_unref", pointer, [pointer]),
    ]:
        function = getattr(ei, name)
        function.restype, function.argtypes = result, arguments
    ei.ei_seat_bind_capabilities.restype = None
    ei.ei_seat_bind_capabilities.argtypes = [pointer]
    context = ei.ei_new_sender(None)
    if not context:
        raise RuntimeError("libei could not create a sender")
    # libei owns the endpoint after setup; the duplicate only observes kernel EOF.
    observed = os.dup(endpoint)
    if ei.ei_setup_backend_fd(context, endpoint) != 0:
        ei.ei_unref(context)
        os.close(observed)
        raise RuntimeError("libei did not accept the consented descriptor")
    connected, resumed, disconnected = False, False, False
    def dispatch_ei():
        nonlocal connected, resumed, disconnected
        ei.ei_dispatch(context)
        while True:
            event = ei.ei_get_event(context)
            if not event:
                break
            try:
                kind = ei.ei_event_get_type(event)
                if kind == 1:
                    connected = True
                elif kind == 2:
                    disconnected = True
                elif kind == 3:
                    # Handshake only: no key, motion or button is injected by
                    # this VM probe. Real delivery remains in deterministic tests.
                    ei.ei_seat_bind_capabilities(ei.ei_event_get_seat(event), ctypes.c_int(4), pointer())
                elif kind == 8:
                    resumed = True
            finally:
                ei.ei_event_unref(event)
    def ready():
        dispatch_ei()
        if disconnected:
            raise RuntimeError("EIS disconnected before the VT boundary")
        return connected and resumed
    poll = select.poll()
    poll.register(observed, select.POLLIN | select.POLLHUP | select.POLLERR)
    try:
        portal.until(ready, "the original EIS sender handshake")
        state.update(phase="authorized", endpoint_closed=False)
        def closed():
            if portal.disconnected:
                raise RuntimeError("the application bus disappeared during the VT probe")
            dispatch_ei()
            events = poll.poll(0)
            hup = any(flags & (select.POLLHUP | select.POLLERR) for _, flags in events)
            return disconnected and hup and str(session) in portal.closed
        portal.until(closed, "the original EIS endpoint EOF and matching Session.Closed")
        state.update(phase="closed", endpoint_closed=True)
        verify = Path(str(args.state) + ".verify")
        close = Path(str(args.state) + ".close")
        def finished():
            if verify.exists() and not state.values.get("verified_after_return"):
                try:
                    portal.call(REMOTE_DESKTOP, "NotifyPointerMotion", "oa{sv}dd", session, options(),
                                dbus.Double(0), dbus.Double(0))
                except dbus.DBusException as error:
                    if error.get_dbus_name() not in (
                        "org.freedesktop.portal.Error.NotAllowed",
                        "org.freedesktop.portal.Error.InvalidArgument"):
                        raise
                else:
                    raise RuntimeError("a revoked remote session revived after VT return")
                state.update(verified_after_return=True)
            return close.exists()
        portal.until(finished, "the VT probe owner to retire its client")
    finally:
        ei.ei_unref(context)
        os.close(observed)


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--address", required=True)
    parser.add_argument("--state", type=Path, required=True)
    subcommands = parser.add_subparsers(dest="operation", required=True)
    remote_input = subcommands.add_parser("remote-input")
    remote_input.add_argument("--seconds", type=float, required=True)
    screencast = subcommands.add_parser("screencast")
    screencast.add_argument("--types", type=int, choices=[1, 2, 3], default=1)
    screencast.add_argument("--cursor-mode", type=int, choices=[1, 2], default=2)
    screencast.add_argument("--expect-cancel", action="store_true")
    screencast.add_argument("--accept-transport-close", action="store_true")
    screenshot = subcommands.add_parser("screenshot")
    screenshot.add_argument("--target", type=int, choices=[0, 1, 2], default=0)
    screenshot.add_argument("--expect-cancel", action="store_true")
    flood = subcommands.add_parser("malformed-flood")
    flood.add_argument("--calls", type=int, choices=range(1, 513), default=256)
    shortcuts = subcommands.add_parser("global-shortcuts")
    shortcuts.add_argument("--allocation", required=True)
    shortcuts.add_argument("--action", default="talk")
    shortcuts.add_argument("--trigger", default="CTRL+F8")
    shortcuts.add_argument("--close-request", action="store_true")
    file_chooser = subcommands.add_parser("file-chooser")
    file_chooser.add_argument(
        "--method", choices=["open", "save", "save-files"], default="open"
    )
    file_chooser.add_argument("--parent-window", default="")
    file_chooser.add_argument("--title", default="Choose a file")
    file_chooser.add_argument("--accept-label")
    file_chooser.add_argument("--non-modal", action="store_true")
    file_chooser.add_argument("--multiple", action="store_true")
    file_chooser.add_argument("--directory", action="store_true")
    file_chooser.add_argument("--filters", action="store_true")
    file_chooser.add_argument(
        "--current-filter", choices=["text", "image"], default="text"
    )
    file_chooser.add_argument("--choices", action="store_true")
    file_chooser.add_argument("--current-folder")
    file_chooser.add_argument("--current-file")
    file_chooser.add_argument("--current-name")
    file_chooser.add_argument("--file", action="append", default=[])
    file_chooser.add_argument("--write-text")
    file_chooser.add_argument("--probe-path")
    file_chooser.add_argument("--expect-cancel", action="store_true")
    file_chooser.add_argument("--close-request", action="store_true")
    file_chooser.add_argument("--wait-trigger")
    printing = subcommands.add_parser("printing")
    printing.add_argument("--document", required=True)
    printing.add_argument("--title")
    printing.add_argument("--gtk", action="store_true")
    printing.add_argument("--completion-seconds", type=float, default=CALL_TIMEOUT_SECONDS)
    printing.add_argument("--prepare", action="store_true")
    printing.add_argument("--parent-window", default="")
    printing.add_argument("--non-modal", action="store_true")
    printing.add_argument("--close-request", action="store_true")
    printing.add_argument("--wait-submit")
    printing.add_argument("--expect-response", type=int, choices=[0, 1, 2])
    args = parser.parse_args()
    state = State(args.state)
    try:
        load_guest_bindings()
        if args.operation == "remote-input":
            run_remote_input(args, state)
        elif args.operation == "screencast":
            run_screencast(args, state)
        elif args.operation == "screenshot":
            run_screenshot(args, state)
        elif args.operation == "printing":
            run_printing(args, state)
        elif args.operation == "global-shortcuts":
            run_global_shortcuts(args, state)
        elif args.operation == "file-chooser":
            if args.method == "save-files" and not args.file:
                raise ValueError("save-files requires at least one --file")
            run_file_chooser(args, state)
        else:
            run_malformed_flood(args, state)
        return 0
    except Exception as error:
        state.update(phase="failed", error=f"{type(error).__name__}: {error}")
        print(f"portal client failed: {error}", file=sys.stderr)
        return 1


if __name__ == "__main__":
    raise SystemExit(main())
