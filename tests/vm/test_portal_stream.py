"""A newer delivery cannot replace the original stream's consumer or source, and the guest's public portal client
waits for the portal itself and counts only the portal's own refusals."""
from contextlib import contextmanager
import importlib.util
import json
import os
from pathlib import Path
import sys
import tempfile
from types import SimpleNamespace
import unittest
import atomic_file
from unittest import mock

from capture_marker import CaptureMarker
from vm_acceptance import portals
from vm_acceptance.application_operations import ApplicationInstance, ProcessIdentity
from vm_acceptance.operation import ObservationAuthority
from vm_acceptance.owned_process import ProcessPublication
from vm_acceptance.portal_stream import OwnedScreencast, StreamIdentity, StreamMarker, StreamObservations


def streaming(**changes):
    return dict(phase="streaming", pid=17, start_ticks=94,
        session="/org/freedesktop/portal/desktop/session/1/original", node_id=12,
        node_serial=45, source_type=1, logical_size=[1280, 800], frames=5,
        inspected_frames=2, **changes)


def owned_screencast():
    """An owned ScreenCast client built by its own constructor for a terminal application
    that never ran in a guest: its owner is replaced by each test. One assembled with
    `__new__` lacks whatever the step reads next (scripts/bypassed_constructor_check.py)."""
    terminal = ApplicationInstance("seedterm", "session", 1, ProcessIdentity(42, 4200), 7,
                                   ObservationAuthority().capture())
    return OwnedScreencast(SimpleNamespace(), SimpleNamespace(instance=terminal), 1000)


class PortalStreamTests(unittest.TestCase):
    def test_camera_plates_do_not_replace_capture_indicator_pixels(self):
        import tempfile
        from pathlib import Path
        from vm_acceptance import capture_portals
        from vm_acceptance.visual_constants import PORTAL_INDICATOR_COLOR

        def camera_inventory(top):
            plate = {"role": "panel", "sources": [{
                "file": "crates/seeddesk-desktop/src/desktop/camera_awareness_ui.rs"}],
                "region": {"spans": [{"coverage": 255, "rectangle": {
                    "x": 0, "y": top * 1024, "width": 4 * 1024, "height": 2 * 1024}}]}}
            return {"sources": [{"application_id": "seeddesk-desktop", "nodes": [plate, plate]}]}

        with tempfile.TemporaryDirectory() as directory:
            frame = Path(directory) / "indicator.ppm"
            color = bytes(PORTAL_INDICATOR_COLOR)
            atomic_file.write_bytes(frame, b"P6\n4 4\n255\n" + color * 16)
            with mock.patch.object(capture_portals, "semantic_ui_inventory", return_value=camera_inventory(0)):
                self.assertEqual(capture_portals.portal_indicator_pixels(mock.Mock(), frame), 8)
            # The capture ends and the surviving Camera plate moves into its
            # old row. Its same-coloured pixels are still not a live capture.
            atomic_file.write_bytes(frame, b"P6\n4 4\n255\n" + bytes(24) + color * 8)
            with mock.patch.object(capture_portals, "semantic_ui_inventory", return_value=camera_inventory(2)):
                self.assertEqual(capture_portals.portal_indicator_pixels(mock.Mock(), frame), 0)
            with mock.patch.object(capture_portals, "semantic_ui_inventory", return_value={"sources": []}):
                self.assertEqual(capture_portals.portal_indicator_pixels(mock.Mock(), frame), 8,
                                 "missing Camera evidence never masks pixels")

    def test_original_stream_accepts_delayed_delivery(self):
        observations = StreamObservations()
        original = observations.require_identity(streaming())
        later = {**streaming(), "frames": 16, "inspected_frames": 4}
        self.assertEqual(observations.require_identity(later), original)
        self.assertEqual(observations.frames, 16)

    def test_every_original_identity_component_is_required(self):
        for key in ("pid", "start_ticks", "session", "node_id", "node_serial", "source_type", "logical_size"):
            with self.subTest(key=key), self.assertRaises(ValueError):
                StreamIdentity.parse({k: v for k, v in streaming().items() if k != key})

    def test_new_frames_from_replaced_consumer_or_source_are_refused(self):
        for key, value in (("pid", 18), ("start_ticks", 95),
                ("session", "/org/freedesktop/portal/desktop/session/1/replacement"),
                ("node_id", 13), ("node_serial", 46), ("source_type", 2), ("logical_size", [800, 600])):
            source = StreamObservations()
            source.observe(streaming())
            with self.subTest(key=key), self.assertRaises(RuntimeError):
                source.observe({**streaming(), key: value, "frames": 99})

    def test_numeric_booleans_strings_and_missing_counters_are_not_evidence(self):
        for key in ("pid", "start_ticks", "node_id", "node_serial", "source_type", "frames", "inspected_frames"):
            for wrong in (None, True, "1", -1):
                with self.subTest(key=key, wrong=wrong), self.assertRaises(ValueError):
                    StreamObservations().observe({**streaming(), key: wrong})

    def test_failure_cannot_be_replaced_by_a_later_successful_publication(self):
        source = StreamObservations()
        source.observe(streaming())
        with self.assertRaises(RuntimeError):
            source.observe({**streaming(), "phase": "failed"})
        with self.assertRaises(RuntimeError):
            source.observe({**streaming(), "frames": 99})

    def test_regression_is_sticky_and_inspected_never_exceeds_delivered(self):
        source = StreamObservations()
        source.observe(streaming())
        with self.assertRaises(ValueError):
            source.observe({**streaming(), "frames": 4})
        with self.assertRaises(ValueError):
            source.observe(streaming())
        with self.assertRaises(ValueError):
            StreamObservations().observe({**streaming(), "inspected_frames": 6})

    def test_closed_session_cannot_resume_even_with_same_identity(self):
        source = StreamObservations()
        source.observe(streaming())
        source.observe({**streaming(), "phase": "closed"})
        with self.assertRaises(RuntimeError):
            source.observe(streaming())

    def test_new_delivery_and_arrival_timestamp_cannot_replace_marker_pixels(self):
        source = StreamObservations()
        source.observe(streaming())
        marker = StreamMarker(source.identity, CaptureMarker("a" * 32), source.frames)
        later = source.observe({**streaming(), "frames": 6, "last_pts": 9000000})
        self.assertEqual(source.frames, 6)
        self.assertFalse(marker.observed(later))
        counts = dict(frame=6, indicator_pixels=0, picker_pixels=0, selected_pixels=0,
                      authentication_pixels=0)
        wrong = source.observe({**later, "marker_armed": "b" * 32,
                                 "marker_match": dict(token="b" * 32, **counts)})
        self.assertFalse(marker.observed(wrong))
        exact = source.observe({**later, "marker_armed": marker.token,
                                "marker_match": dict(token=marker.token, **counts)})
        self.assertTrue(marker.observed(exact))

    def _manual_clock(self):
        from vm_acceptance.configuration import Clock
        now = [0.0]
        def sleep(seconds):
            now[0] += seconds
        return Clock(lambda: now[0], sleep), now

    @staticmethod
    def _stream_client(**extra):
        return {"state": "/owned/state", "log": "/owned/log", **extra}

    def test_an_owned_wait_ends_when_the_session_closes_before_its_outcome(self):
        # Mirrors `full/reload-vt` and `desktop/reload`: idle blanking closing the session must end
        # waits promptly instead of stalling on a dead stream, while waiting for "closed" itself
        # still completes.
        from vm_acceptance.operation import Deadline, operation_scope
        clock, now = self._manual_clock()
        states = iter([{**streaming(), "frames": 38}] + [{**streaming(), "frames": 38, "phase": "closed"}] * 2)
        source = mock.Mock()
        source.read.side_effect = lambda _deadline: next(states)
        client = self._stream_client(stream_source=source)
        with operation_scope(Deadline(1000.0, clock)):
            with self.assertRaisesRegex(RuntimeError, "closed after 38 delivered samples before a marker"):
                portals.await_portal_client(mock.Mock(), client, lambda _value: False, "a marker")
            self.assertLess(now[0], 1.0)
            closed = portals.await_portal_client(
                mock.Mock(), client, lambda value: value.get("phase") == "closed", "Session.Closed")
        self.assertEqual(closed["phase"], "closed")

    def test_a_stream_that_stops_delivering_has_its_media_threads_recorded_once(self):
        # A stalled consumer leaves no other trace: its helpers are killed when
        # the session closes. The record is evidence only; the wait goes on.
        from vm_acceptance.operation import Deadline, operation_scope
        clock, now = self._manual_clock()
        source = mock.Mock()
        source.read.side_effect = lambda _deadline: (
            {**streaming(), "frames": 8} if now[0] < 40 else {**streaming(), "frames": 9})
        client = self._stream_client(stream_source=source)
        with tempfile.TemporaryDirectory() as work:
            guest = mock.Mock()
            guest.work = Path(work)
            guest.ssh.return_value = mock.Mock(stdout="threads\n", stderr="")
            with operation_scope(Deadline(1000.0, clock)):
                reached = portals.await_portal_client(
                    guest, client, lambda value: value["frames"] == 9, "a later sample")
            self.assertEqual(reached["frames"], 9)
            self.assertEqual(guest.ssh.call_count, 1)
            self.assertIn("pgrep", guest.ssh.call_args.args[0])
            self.assertEqual((Path(work) / "screencast-stall-media.txt").read_text(), "threads\n")

    def test_media_diagnostics_are_best_effort(self):
        guest = mock.Mock()
        guest.ssh.side_effect = ConnectionError("the guest is gone")
        self.assertIsNone(portals.retain_media_diagnostics(guest, "media.txt", threads=False))

    def test_marker_requires_exact_stream_new_frame_and_same_sample_privacy_counts(self):
        marker = StreamMarker(StreamIdentity.parse(streaming()), CaptureMarker("a" * 32), 5)
        state = {**streaming(), "frames": 6, "marker_armed": marker.token,
                 "marker_match": dict(token=marker.token, frame=6, indicator_pixels=0,
                                      picker_pixels=0, selected_pixels=0, authentication_pixels=0)}
        with self.assertRaises(RuntimeError):
            marker.observed({**state, "node_serial": 46})
        for frame in (None, True, 5, 7):
            with self.subTest(frame=frame), self.assertRaises(ValueError):
                marker.observed({**state, "marker_match": {**state["marker_match"], "frame": frame}})
        with self.assertRaises(ValueError):
            StreamObservations().observe({**state, "marker_match": {
                key: value for key, value in state["marker_match"].items() if key != "authentication_pixels"}})

    def test_owned_source_reads_final_publication_after_the_original_producer_ends(self):
        source = owned_screencast()
        source.owner = mock.Mock()
        closed = {**streaming(), "phase": "closed"}
        source.owner.read_publication.return_value = ProcessPublication((streaming(), closed), True)
        self.assertEqual(source.read(mock.Mock()), closed)
        source.observations = StreamObservations()
        source.owner.read_publication.return_value = ProcessPublication((streaming(), streaming()), True)
        with self.assertRaises(RuntimeError):
            source.read(mock.Mock())

    def test_owned_source_retains_failure_even_if_a_later_record_claims_closed(self):
        source = owned_screencast()
        source.owner = mock.Mock()
        source.owner.read_publication.return_value = ProcessPublication(
            ({**streaming(), "phase": "failed"}, {**streaming(), "phase": "closed"}), True)
        with self.assertRaises(RuntimeError):
            source.read(mock.Mock())

    def test_close_waits_for_original_reaping_then_rereads_terminal_state(self):
        source = StreamObservations()
        original = streaming()
        source.observe(original)
        closed = {**original, "phase": "closed"}
        client = self._stream_client(stream_observations=source)
        guest = mock.Mock()
        sequence = []
        def retired(_guest, identity):
            self.assertEqual(identity, source.identity.producer)
            sequence.append("retired")
            return True
        def final(_guest, _client):
            sequence.append("final")
            return source.observe(closed)
        with mock.patch.object(portals, "prepare_portal_stream_teardown"), \
                mock.patch.object(portals, "await_portal_client", return_value=closed), \
                mock.patch.object(portals, "process_retired", side_effect=retired), \
                mock.patch.object(portals, "read_portal_client_state", side_effect=final):
            self.assertEqual(portals.close_portal_session(guest, client), closed)
        self.assertEqual(sequence, ["retired", "final"])

    def test_post_exit_failure_after_closed_is_not_success(self):
        source = StreamObservations()
        original = streaming()
        source.observe(original)
        client = self._stream_client(stream_observations=source)
        with mock.patch.object(portals, "prepare_portal_stream_teardown"), \
                mock.patch.object(portals, "await_portal_client", return_value={**original, "phase": "closed"}), \
                mock.patch.object(portals, "process_retired", return_value=True), \
                mock.patch.object(portals, "read_portal_client_state", side_effect=lambda *_:
                    source.observe({**original, "phase": "failed"})):
            with self.assertRaises(RuntimeError):
                portals.close_portal_session(mock.Mock(), client)


# The guest's public portal client (tests/vm/portal_client.py) on doubles of its D-Bus, GLib and GStreamer
# bindings. Time is the world's own: the client's pace (`time.sleep`) moves it, and what the portal says arrives
# when the world's time reaches it, through the GLib context the client dispatches.

INVALID_ARGUMENT = "org.freedesktop.portal.Error.InvalidArgument"
NOT_ALLOWED = "org.freedesktop.portal.Error.NotAllowed"
NO_REPLY = "org.freedesktop.DBus.Error.NoReply"
#: The limit libdbus gives a call dbus-python tracks when the call names none (`timeout=-1`).
LIBDBUS_DEFAULT_SECONDS = 25.0
#: When a late portal answers: past every limit the client ever wrote for a call (10 s, 3 s, 2 s) and past libdbus's.
LATE = 60.0
SESSION = "/org/freedesktop/portal/desktop/session/1_5/original"
HANDLED, NOT_YET_HANDLED = 0, 1
PORTAL_NAME = "org.freedesktop.portal.Desktop"
PORTAL_OWNER = ":1.2"
BUS_DAEMON = "org.freedesktop.DBus"
NO_OWNER = "org.freedesktop.DBus.Error.NameHasNoOwner"
SERVICE_UNKNOWN = "org.freedesktop.DBus.Error.ServiceUnknown"


class DBusError(Exception):

    def __init__(self, *arguments, name=None):
        super().__init__(*arguments)
        self.name = name

    def get_dbus_name(self):
        return self.name


class Call:

    def __init__(self, destination, path, interface, method):
        self.destination, self.path, self.interface, self.member = destination, path, interface, method
        self.arguments, self.signature = (), None

    def append(self, *arguments, signature=None):
        self.arguments, self.signature = arguments, signature


class Return:

    def __init__(self, serial, values):
        self.serial, self.values = serial, values

    def get_reply_serial(self):
        return self.serial

    def get_args_list(self):
        return list(self.values)


class Failure:

    def __init__(self, serial, name):
        self.serial, self.name = serial, name

    def get_reply_serial(self):
        return self.serial

    def get_error_name(self):
        return self.name

    def get_args_list(self):
        return [f"the portal answered {self.name}"]


class Remote:
    """A PipeWire remote the portal grants: a real descriptor, so the client's own close of it is real."""

    def __init__(self, test):
        read, self.descriptor = os.pipe()
        test.addCleanup(os.close, read)

    def take(self):
        return self.descriptor


class Pipeline:

    def __init__(self, messages=()):
        self.messages, self.states = list(messages), []

    def get_by_name(self, _name):
        return SimpleNamespace(emit=lambda *_arguments: None)

    def set_state(self, target):
        self.states.append(target)
        return "success"

    def get_bus(self):
        return SimpleNamespace(pop_filtered=lambda _kinds: self.messages.pop(0) if self.messages else None)


class Match:
    """A signal receiver as dbus-python's `SignalMatch` keeps it: a signal reaches it only from its sender's
    owner, and until a bus connection learns that owner (`set_sender_name_owner`) the sender is compared as
    written, which no signal's sender, a unique name, ever is."""

    def __init__(self, handler, signal_name, interface, sender, path=None, path_keyword=None, sender_keyword=None,
                 **arguments):
        self.handler, self.signal_name, self.interface, self.sender = handler, signal_name, interface, sender
        self.owner = sender
        self.path, self.path_keyword, self.sender_keyword = path, path_keyword, sender_keyword
        self.arguments = arguments

    def set_sender_name_owner(self, owner):
        self.owner = owner

    def __str__(self):
        rule = ["type='signal'", f"sender='{self.sender}'"] + ([f"path='{self.path}'"] if self.path else [])
        rule += [f"interface='{self.interface}'", f"member='{self.signal_name}'"]
        return ",".join(rule + [f"{key}='{value}'" for key, value in self.arguments.items()])

    def deliver(self, signal, arguments, sender, path):
        if (signal != self.signal_name or sender != self.owner or self.path not in (None, path)
                or any(arguments[int(key[3:])] != value for key, value in self.arguments.items())):
            return
        keywords = {}
        if self.path_keyword is not None:
            keywords[self.path_keyword] = path
        if self.sender_keyword is not None:
            keywords[self.sender_keyword] = sender
        self.handler(*arguments, **keywords)


class Bus:
    """dbus.bus.BusConnection (tracked=True) issues implicit tracked calls (Hello, AddMatch,
    GetNameOwner, Introspect for proxies); a plain dbus.connection.Connection (tracked=False) issues
    none.
    """

    def __init__(self, world, *, tracked):
        self.world, self.tracked = world, tracked
        self.filters, self.matches, self.disconnection = [], [], []
        self.serial = 0
        if tracked:
            world.tracked.append("Hello")

    def call_on_disconnection(self, callback):
        self.disconnection.append(callback)

    def add_signal_receiver(self, handler, signal_name=None, dbus_interface=None, bus_name=None, path=None,
                            **keywords):
        match = Match(handler, signal_name, dbus_interface, bus_name, path=path, **keywords)
        self.matches.append(match)
        if self.tracked:
            self.world.tracked.append("AddMatch")
            if bus_name is not None and not bus_name.startswith(":") and bus_name != BUS_DAEMON:
                self.world.tracked.append("GetNameOwner")
                match.set_sender_name_owner(self.world.owners.get(bus_name, ""))
        return match

    def get_object(self, name, path, introspect=True):
        if self.tracked and not name.startswith(":"):
            self.world.tracked.append("GetNameOwner")
        if introspect:
            self.world.tracked.append("Introspect")
        return (name, path)

    def get_name_owner(self, name):
        self.world.tracked.append("GetNameOwner")
        return self.world.owners[name]

    def get_unique_name(self):
        return ":1.5"

    def get_is_connected(self):
        return self.world.connected

    def add_message_filter(self, function):
        self.filters.append(function)

    def remove_message_filter(self, function):
        self.filters.remove(function)

    def send_message(self, message):
        self.serial += 1
        serial = self.serial
        if message.destination == BUS_DAEMON:
            delay, error, values, then = self.world.daemon(message)
        else:
            delay, error, values, then = self.world.next_answer(message.member)
        self.world.sent.append(message)
        reply = Failure(serial, error) if error else Return(serial, values)
        self.world.at(self.world.now + delay, lambda: self.deliver(reply, then))
        return serial

    def deliver(self, reply, then):
        for function in list(self.filters):
            if function(self, reply) == HANDLED:
                break
        if then is not None:
            then()

    def call_blocking(self, _destination, _path, _interface, member, _signature, _arguments, timeout=-1.0, **_):
        return self.world.blocking(member, timeout)

    def close(self):
        pass


class Proxy:

    def __init__(self, world, root, interface):
        self.world, self.root, self.interface = world, root, interface

    def __getattr__(self, member):
        return lambda *_arguments, timeout=-1.0, **_keywords: self.world.blocking(member, timeout)


class PortalWorld:

    #: Past every answer a test schedules: a client still waiting then waits for something that never comes.
    HORIZON = 3600.0

    def __init__(self, test):
        self.test = test
        self.now = 0.0
        self.due = []
        self.order = 0
        self.answers = {}
        self.sent = []
        self.tracked = []
        self.rules = []
        self.owners = {PORTAL_NAME: PORTAL_OWNER}
        #: The names the bus starts on request (D-Bus activation, the only way the product's portal starts), and
        #: the unique name each one's process takes.
        self.activatable = {PORTAL_NAME: PORTAL_OWNER}
        self.daemon_after = 0.0
        #: What happens on the bus right after the daemon answers the next GetNameOwner, in the same dispatch.
        self.after_owner_lookup = None
        self.connected = True
        self.buses = []
        self.pipeline = Pipeline()
        self.context = SimpleNamespace(pending=self.pending, iteration=lambda _may_block: self.iteration())
        directory = tempfile.TemporaryDirectory()
        test.addCleanup(directory.cleanup)
        self.directory = Path(directory.name)
        self.client = self._load()

    def _load(self):
        gst = SimpleNamespace(init=lambda _arguments: None, parse_launch=lambda _description: self.pipeline,
                              State=SimpleNamespace(PLAYING="playing", PAUSED="paused", NULL="null"),
                              StateChangeReturn=SimpleNamespace(FAILURE="failure"),
                              MessageType=SimpleNamespace(ERROR=1, EOS=2))
        lowlevel = SimpleNamespace(MethodCallMessage=Call, MethodReturnMessage=Return, ErrorMessage=Failure,
                                   HANDLER_RESULT_HANDLED=HANDLED, HANDLER_RESULT_NOT_YET_HANDLED=NOT_YET_HANDLED)
        dbus = SimpleNamespace(DBusException=DBusError, ObjectPath=str, String=str, UInt32=int, Boolean=bool,
                               Double=float, Dictionary=lambda values, signature=None: dict(values), lowlevel=lowlevel,
                               Interface=lambda root, interface: Proxy(self, root, interface),
                               bus=SimpleNamespace(BusConnection=lambda _address: self.connect(tracked=True)),
                               connection=SimpleNamespace(Connection=lambda _address: self.connect(tracked=False)),
                               types=SimpleNamespace(UnixFd=lambda descriptor: descriptor))
        modules = {"dbus": dbus, "dbus.lowlevel": lowlevel, "dbus.connection": dbus.connection,
                   "dbus.mainloop": SimpleNamespace(),
                   "dbus.mainloop.glib": SimpleNamespace(DBusGMainLoop=lambda **_: None),
                   "gi": SimpleNamespace(require_version=lambda *_: None),
                   "gi.repository": SimpleNamespace(GLib=SimpleNamespace(MainContext=SimpleNamespace(
                       default=lambda: self.context)), Gst=gst)}
        specification = importlib.util.spec_from_file_location(
            "portal_client_in_a_world", Path(__file__).with_name("portal_client.py"))
        client = importlib.util.module_from_spec(specification)
        with mock.patch.dict(sys.modules, modules):
            specification.loader.exec_module(client)
            client.load_guest_bindings()
        client.time = SimpleNamespace(monotonic=lambda: self.now, monotonic_ns=lambda: round(self.now * 1e9),
                                      sleep=self.sleep)
        return client

    def sleep(self, seconds):
        self.now += seconds
        if self.now > self.HORIZON:
            raise AssertionError("the client still waits after everything the portal will ever say")

    def at(self, when, action):
        self.order += 1
        self.due.append((when, self.order, action))
        self.due.sort(key=lambda item: item[:2])

    def pending(self):
        return bool(self.due) and self.due[0][0] <= self.now

    def iteration(self):
        _when, _order, action = self.due.pop(0)
        action()
        return True

    def answer(self, member, *values, error=None, after=0.0, then=None):
        self.answers.setdefault(member, []).append((after, error, values, then))

    def answer_response(self, member, request_path, code=0, results=None, *, after=0.0):
        payload = {} if results is None else results
        self.answer(member, request_path, after=after,
                    then=lambda: self.emit("Response", code, payload, object_path=request_path))

    def next_answer(self, member):
        queued = self.answers.get(member)
        if not queued:
            raise AssertionError(f"the client called {member}, which no answer was given for")
        return queued.pop(0)

    def daemon(self, message):
        """Bus daemon replies after daemon_after s: StartServiceByName emits NameOwnerChanged before
        returning 1 when activating (2 if already owned); GetNameOwner triggers after_owner_lookup
        once.
        """
        then = None
        if message.member == "Hello":
            values, error = (":1.5",), None
        elif message.member == "AddMatch":
            self.rules.append(message.arguments[0])
            values, error = (), None
        elif message.member == "StartServiceByName":
            name = message.arguments[0]
            if name in self.owners:
                values, error = (2,), None
            elif name in self.activatable:
                self.owners[name] = self.activatable[name]
                self.at(self.now + self.daemon_after, lambda: self.emit(
                    "NameOwnerChanged", name, "", self.activatable[name], object_path="/org/freedesktop/DBus",
                    sender=BUS_DAEMON))
                values, error = (1,), None
            else:
                values, error = (), SERVICE_UNKNOWN
        elif message.member == "GetNameOwner":
            owner = self.owners.get(message.arguments[0])
            values, error = ((owner,), None) if owner else ((), NO_OWNER)
            then, self.after_owner_lookup = self.after_owner_lookup, None
        else:
            raise AssertionError(f"the client asked the bus daemon for {message.member}")
        return self.daemon_after, error, values, then

    def blocking(self, member, timeout):
        self.tracked.append(member)
        delay, error, values, then = self.next_answer(member)
        limit = LIBDBUS_DEFAULT_SECONDS if timeout < 0 else timeout
        if delay > limit:
            self.now += limit
            raise DBusError("no reply within the call's limit", name=NO_REPLY)
        self.now += delay
        if then is not None:
            self.at(self.now, then)
        if error:
            raise DBusError(f"the portal answered {error}", name=error)
        return None if not values else values[0] if len(values) == 1 else values

    def emit(self, signal, *arguments, object_path, sender=PORTAL_OWNER):
        for match in list(self.buses[0].matches):
            match.deliver(signal, arguments, sender, object_path)

    def replace_owner(self, owner):
        previous, self.owners[PORTAL_NAME] = self.owners[PORTAL_NAME], owner
        self.emit("NameOwnerChanged", PORTAL_NAME, previous, owner, object_path="/org/freedesktop/DBus",
                  sender=BUS_DAEMON)

    def lose_bus(self):
        self.connected = False
        for bus in self.buses:
            for callback in bus.disconnection:
                callback(bus)

    def connect(self, *, tracked):
        bus = Bus(self, tracked=tracked)
        self.buses.append(bus)
        return bus

    def state(self):
        with mock.patch.dict(os.environ):
            os.environ.pop("SEEDDESK_PROCESS_ALLOCATION", None)
            return self.client.State(self.directory / "state.json")

    def portal(self):
        return self.client.PublicPortal("private", self.state())

    def printing(self, **changes):
        document = self.directory / "document.pdf"
        atomic_file.write_bytes(document, b"%PDF-1.4\n")
        return SimpleNamespace(**{**dict(gtk=False, address="private", prepare=False, parent_window="", title=None,
                                         non_modal=False, wait_submit=None, document=str(document),
                                         close_request=False, expect_response=None), **changes})

    def prepared_print(self, reuse, *, after=0.0, requests_after=0.0):
        self.answer_response(
            "PreparePrint", "/request/prepare", 0,
            {"token": 71, "settings": {"n-copies": "1", "duplex": "vertical"}, "seeddesk-copies": 2,
             "page-setup": {"Width": 210.0}},
            after=requests_after)
        self.answer_response("Print", "/request/print", 0, {"seeddesk-job-id": 17}, after=requests_after)
        self.answer("Print", error=reuse, after=after)
        return self.printing(prepare=True)

    def choosing(self, **changes):
        return SimpleNamespace(**{**dict(
            address="private", wait_trigger=None, probe_path=None, method="open", non_modal=False, accept_label=None,
            current_folder=None, multiple=False, directory=False, filters=False, choices=False, parent_window="",
            title="Choose a file", close_request=False, expect_cancel=False), **changes})

    def approved_screencast(self, *media, after=0.0):
        self.pipeline = Pipeline(media)
        self.answer_response("CreateSession", "/request/create", 0, {"session_handle": SESSION}, after=after)
        self.answer_response("SelectSources", "/request/select", after=after)
        self.answer("OpenPipeWireRemote", error=INVALID_ARGUMENT)
        self.answer_response("Start", "/request/start", 0, {"streams": [
            (12, {"pipewire-serial": 45, "size": (1280, 800), "source_type": 1})]}, after=after)
        self.answer("OpenPipeWireRemote", Remote(self.test))
        self.answer("OpenPipeWireRemote", Remote(self.test))
        return SimpleNamespace(address="private", types=1, cursor_mode=2, expect_cancel=False,
                               accept_transport_close=False)

    def run_screencast(self, arguments, state):
        # The client sets its media debugging in its own environment, here the test's.
        with mock.patch.dict(os.environ):
            self.client.run_screencast(arguments, state)


class _PortalWorldTestCase(unittest.TestCase):
    def world_and_state(self):
        world = PortalWorld(self)
        return world, world.state()

    def world_and_portal(self):
        world = PortalWorld(self)
        return world, world.portal()

    @contextmanager
    def assert_dbus_error(self, expected_name):
        with self.assertRaises(DBusError) as raised:
            yield
        self.assertEqual(raised.exception.get_dbus_name(), expected_name)


class PortalClientRefusalTests(_PortalWorldTestCase):
    """A refusal is the portal's own error name at each call (crates/seeddesk-desktop/src/portal_dbus.rs,
    portal_print.rs); NoReply from a portal that never answered, or any other error, is no refusal."""

    def test_a_remote_before_approval_is_refused_only_by_the_portals_invalid_argument(self):
        world, portal = self.world_and_portal()
        world.answer("OpenPipeWireRemote", error=INVALID_ARGUMENT)
        self.assertTrue(world.client.remote_was_refused(portal, SESSION))
        # A hung portal is no refusal: counted as one, it passed the check that approval comes first.
        world.answer("OpenPipeWireRemote", error=NO_REPLY)
        with self.assert_dbus_error(NO_REPLY):
            world.client.remote_was_refused(portal, SESSION)

    def test_a_second_remote_is_unavailable_only_when_the_portal_refuses_it(self):
        world, portal = self.world_and_portal()
        world.answer("OpenPipeWireRemote", error=NOT_ALLOWED)
        self.assertFalse(world.client.another_remote_is_available(portal, SESSION))
        world.answer("OpenPipeWireRemote", error=NO_REPLY)
        with self.assert_dbus_error(NO_REPLY):
            world.client.another_remote_is_available(portal, SESSION)

    def test_the_malformed_flood_counts_only_the_portals_invalid_argument(self):
        world, state = self.world_and_state()
        for error in (INVALID_ARGUMENT, INVALID_ARGUMENT, INVALID_ARGUMENT):
            world.answer("Screenshot", error=error)
        world.client.run_malformed_flood(SimpleNamespace(address="private", calls=3), state)
        self.assertEqual((state.values["phase"], state.values["refused"]), ("flooded", 3))
        world, state = self.world_and_state()
        for error in (INVALID_ARGUMENT, NO_REPLY, INVALID_ARGUMENT):
            world.answer("Screenshot", error=error)
        with self.assert_dbus_error(NO_REPLY):
            world.client.run_malformed_flood(SimpleNamespace(address="private", calls=3), state)
        self.assertNotEqual(state.values["phase"], "flooded")

    def test_a_spent_print_token_is_refused_only_by_the_portals_invalid_argument(self):
        world, state = self.world_and_state()
        world.client.run_printing(world.prepared_print(INVALID_ARGUMENT), state)
        self.assertEqual((state.values["phase"], state.values["reuse_refused"]), ("accepted", True))
        world, state = self.world_and_state()
        with self.assert_dbus_error(NO_REPLY):
            world.client.run_printing(world.prepared_print(NO_REPLY), state)
        self.assertEqual(state.values["phase"], "submitted")


class PortalClientCallTests(_PortalWorldTestCase):
    """A method call waits for the portal's reply through the client's own event loop, with no limit of its own:
    a loaded guest's portal answers later than any written number, and later than the 25 seconds libdbus gives
    every call dbus-python tracks. The case that started the client bounds its wait for the client's state."""

    def test_a_call_goes_out_untracked_and_returns_its_reply_however_late(self):
        world, portal = self.world_and_portal()
        world.answer("OpenPipeWireRemote", "granted", after=LATE)
        self.assertEqual(portal.call("org.freedesktop.portal.ScreenCast", "OpenPipeWireRemote", "oa{sv}",
                                     SESSION, {}), "granted")
        self.assertGreaterEqual(world.now, LATE)
        sent = world.sent[-1]
        self.assertEqual((sent.destination, sent.path, sent.interface, sent.member, sent.signature, sent.arguments),
                         ("org.freedesktop.portal.Desktop", "/org/freedesktop/portal/desktop",
                          "org.freedesktop.portal.ScreenCast", "OpenPipeWireRemote", "oa{sv}", (SESSION, {})))
        self.assertEqual(world.buses[0].filters, [], "the reply's filter outlived its call")
        world.answer("Close", error=NOT_ALLOWED, after=LATE)
        with self.assert_dbus_error(NOT_ALLOWED):
            portal.call("org.freedesktop.portal.Request", "Close", "", path="/request/files")
        self.assertEqual(world.sent[-1].path, "/request/files")
        world.answer("Close", after=3 * LATE)
        world.at(world.now + LATE, world.lose_bus)
        with self.assert_dbus_error("org.freedesktop.DBus.Error.Disconnected"):
            portal.call("org.freedesktop.portal.Request", "Close", "", path="/request/files")
        self.assertEqual(world.buses[0].filters, [])

    def test_the_remote_checks_wait_for_a_late_portal(self):
        world, portal = self.world_and_portal()
        world.answer("OpenPipeWireRemote", error=INVALID_ARGUMENT, after=LATE)
        self.assertTrue(world.client.remote_was_refused(portal, SESSION))
        world.answer("OpenPipeWireRemote", Remote(self), after=LATE)
        self.assertTrue(world.client.another_remote_is_available(portal, SESSION))
        world.answer("OpenPipeWireRemote", error=NOT_ALLOWED, after=LATE)
        self.assertFalse(world.client.another_remote_is_available(portal, SESSION))
        self.assertGreaterEqual(world.now, 3 * LATE)

    def test_a_stream_remote_granted_late_is_still_consumed(self):
        world, portal = self.world_and_portal()
        remote = Remote(self)
        world.answer("OpenPipeWireRemote", remote, after=LATE)
        _pipeline, _pull, descriptor = world.client.consume_pipewire(portal, SESSION, 12, 45, portal.state)
        self.addCleanup(os.close, descriptor)
        self.assertEqual(descriptor, remote.descriptor)
        self.assertEqual(world.pipeline.states, ["playing"])
        self.assertGreaterEqual(world.now, LATE)

    def test_a_session_close_answered_late_still_closes_it(self):
        world, state = self.world_and_state()
        arguments = world.approved_screencast()
        atomic_file.write_text(Path(f"{state.path}.close"), "")
        world.answer("Close", after=LATE, then=lambda: world.emit("Closed", {}, object_path=SESSION))
        world.run_screencast(arguments, state)
        self.assertEqual((state.values["phase"], state.values["closed_by_client"]), ("closed", True))
        self.assertGreaterEqual(world.now, LATE)

    def test_a_request_close_answered_late_still_closes_it(self):
        world, state = self.world_and_state()
        world.answer("OpenFile", "/request/files")
        world.answer("Close", after=LATE)
        world.client.run_file_chooser(world.choosing(close_request=True), state)
        self.assertEqual((state.values["phase"], state.values["closed_by_client"]), ("closed", True))
        self.assertEqual(world.sent[-1].path, "/request/files")
        world, state = self.world_and_state()
        world.answer("Print", "/request/print")
        world.answer("Close", after=LATE)
        world.client.run_printing(world.printing(close_request=True), state)
        self.assertEqual(state.values["phase"], "closed")
        self.assertEqual(world.sent[-1].path, "/request/print")

    def test_the_flood_and_a_spent_token_wait_for_a_late_refusal(self):
        world, state = self.world_and_state()
        for error in (INVALID_ARGUMENT, INVALID_ARGUMENT):
            world.answer("Screenshot", error=error, after=LATE)
        world.client.run_malformed_flood(SimpleNamespace(address="private", calls=2), state)
        self.assertEqual((state.values["phase"], state.values["refused"]), ("flooded", 2))
        self.assertGreaterEqual(world.now, 2 * LATE)
        world, state = self.world_and_state()
        world.client.run_printing(world.prepared_print(INVALID_ARGUMENT, after=LATE), state)
        self.assertEqual((state.values["phase"], state.values["reuse_refused"]), ("accepted", True))
        self.assertGreaterEqual(world.now, LATE)


class PortalClientMediaEndTests(_PortalWorldTestCase):
    """Unexpected stream end fails at once. During drain, Session.Closed and PipeWire node loss race
    over independent transports; client records pending failure and waits unboundedly for Closed
    (bus disconnect becomes failure; caller bounds overall wait).
    """

    ERROR = SimpleNamespace(type=1, parse_error=lambda: ("stream lost", "pipewiresrc"))
    END_OF_STREAM = SimpleNamespace(type=2)

    @staticmethod
    def draining(state):
        atomic_file.write_text(Path(f"{state.path}.drain"), "")

    def test_a_stream_that_ends_while_not_draining_fails_at_once(self):
        # Waiting for a Closed failed such a stream only at the end of the case's operation, the client blocked
        # where it could not acknowledge a drain.
        world, state = self.world_and_state()
        arguments = world.approved_screencast(self.ERROR)
        world.at(LATE, lambda: world.emit("Closed", {}, object_path=SESSION))
        with self.assertRaisesRegex(RuntimeError, "^PipeWire consumer failed: stream lost; pipewiresrc$"):
            world.run_screencast(arguments, state)
        self.assertLess(world.now, LATE, "the client waited for a Closed before failing")

    def test_a_late_closed_after_the_media_ended_while_draining_is_the_sessions_end(self):
        world, state = self.world_and_state()
        self.draining(state)
        arguments = world.approved_screencast(self.ERROR)
        published = []

        def closed():
            published.append(json.loads(state.path.read_text())["pending_failure"])
            world.emit("Closed", {}, object_path=SESSION)

        world.at(LATE, closed)
        world.run_screencast(arguments, state)
        self.assertEqual(published, ["PipeWire consumer failed: stream lost; pipewiresrc"],
                         "the failure was not published before the wait for Closed")
        self.assertEqual((state.values["phase"], state.values["close_reason"]), ("closed", "session"))
        self.assertIsNone(state.values["pending_failure"])
        self.assertGreaterEqual(world.now, LATE)

    def test_a_bus_that_closes_before_closed_makes_the_media_end_the_failure(self):
        world, state = self.world_and_state()
        self.draining(state)
        arguments = world.approved_screencast(self.END_OF_STREAM)
        world.at(LATE, world.lose_bus)
        with self.assertRaisesRegex(RuntimeError, "^PipeWire consumer ended before the portal session"):
            world.run_screencast(arguments, state)
        self.assertGreaterEqual(world.now, LATE)
        self.assertEqual(state.values["pending_failure"], "PipeWire consumer ended before the portal session")


class PortalClientUntrackedTests(_PortalWorldTestCase):
    """No call of the client is one dbus-python tracks, so none runs under libdbus's 25 seconds: not the portal's
    methods, and not what a `dbus.bus.BusConnection` asks the bus daemon on the client's behalf (Hello, AddMatch,
    GetNameOwner, a proxy's Introspect), whose GetNameOwner running out would leave every portal signal unseen."""

    def test_a_client_that_starts_before_the_portal_starts_it_and_follows_its_owner(self):
        # The product's portal is started only by D-Bus activation. A dbus.bus.BusConnection's proxy object asked
        # the bus to start it as the proxy was made; the client's plain connection makes no proxy that asks, and
        # a client that only looks for the portal's owner finds none (the GlobalShortcuts client then fails).
        world = PortalWorld(self)
        world.owners = {}
        world.daemon_after = LATE
        portal = world.portal()
        self.assertEqual(portal.owner(PORTAL_NAME), PORTAL_OWNER)
        world.emit("Response", 0, {}, object_path="/request/a")
        self.assertEqual(sorted(portal.responses), ["/request/a"])
        self.assertEqual(world.tracked, [], "dbus-python tracked calls for the client")

    def test_an_owner_change_reported_with_the_owner_lookup_wins_over_its_answer(self):
        # The portal's name changes hands as the client asks who owns it: the bus daemon's answer names the previous
        # owner, and the NameOwnerChanged that follows it is dispatched in the same drain, before the client reads
        # the answer. The change is the newer fact.
        world = PortalWorld(self)
        world.after_owner_lookup = lambda: world.replace_owner(":1.9")
        portal = world.portal()
        world.emit("Response", 0, {}, object_path="/request/previous")
        world.emit("Response", 0, {}, object_path="/request/current", sender=":1.9")
        self.assertEqual(sorted(portal.responses), ["/request/current"])

    def test_the_client_connects_and_listens_untracked_and_follows_the_portals_owner(self):
        world = PortalWorld(self)
        world.daemon_after = LATE
        portal = world.portal()
        self.assertEqual(world.tracked, [], "dbus-python tracked calls for the client")
        self.assertGreaterEqual(world.now, LATE)
        self.assertEqual(portal.unique_name, ":1.5")
        self.assertIn("type='signal',sender='org.freedesktop.portal.Desktop',"
                      "interface='org.freedesktop.portal.Request',member='Response'", world.rules)
        world.emit("Response", 0, {}, object_path="/request/a")
        world.replace_owner(":1.9")
        world.emit("Response", 0, {}, object_path="/request/stale")
        world.emit("Response", 0, {}, object_path="/request/b", sender=":1.9")
        self.assertEqual(sorted(portal.responses), ["/request/a", "/request/b"])

    def test_a_screencast_and_a_screenshot_wait_for_a_late_portal_untracked(self):
        world, state = self.world_and_state()
        arguments = world.approved_screencast(after=LATE)
        atomic_file.write_text(Path(f"{state.path}.close"), "")
        world.answer("Close", then=lambda: world.emit("Closed", {}, object_path=SESSION))
        world.run_screencast(arguments, state)
        self.assertEqual((state.values["phase"], state.values["preapproval_remote_refused"],
                          state.values["second_remote_available"]), ("closed", True, True))
        self.assertGreaterEqual(world.now, 3 * LATE)
        self.assertEqual(world.tracked, [])
        shot, state = self.world_and_state()
        shot.answer_response("Screenshot", "/request/shot", 1, after=LATE)
        shot.client.run_screenshot(SimpleNamespace(address="private", target=0, expect_cancel=True), state)
        self.assertEqual(state.values["phase"], "cancelled")
        self.assertEqual(shot.tracked, [])

    def test_a_file_chooser_and_a_print_wait_for_a_late_portal_untracked(self):
        world, state = self.world_and_state()
        world.answer_response("OpenFile", "/request/files", 1, after=LATE)
        world.client.run_file_chooser(world.choosing(expect_cancel=True), state)
        self.assertEqual((state.values["phase"], state.values["results_empty"]), ("cancelled", True))
        self.assertEqual(world.tracked, [])
        printing, state = self.world_and_state()
        printing.client.run_printing(printing.prepared_print(INVALID_ARGUMENT, requests_after=LATE), state)
        self.assertEqual((state.values["phase"], state.values["job"]), ("accepted", 17))
        self.assertGreaterEqual(printing.now, 2 * LATE)
        self.assertEqual(printing.tracked, [])

    def test_remote_input_asks_for_consent_and_its_endpoint_untracked(self):
        world, state = self.world_and_state()
        endpoint = Remote(self)
        self.addCleanup(os.close, endpoint.descriptor)
        world.answer_response("CreateSession", "/request/remote_create", 0, {"session_handle": SESSION}, after=LATE)
        world.answer_response("SelectDevices", "/request/remote_devices", after=LATE)
        world.answer_response("Start", "/request/remote_start", 0, {"devices": 3}, after=LATE)
        world.answer("ConnectToEIS", endpoint, after=LATE)

        class EmulatedInputLibrary(Exception):
            """Where the probe loads libei, past every portal call before the VT boundary."""

        with mock.patch("ctypes.CDLL", side_effect=EmulatedInputLibrary):
            with self.assertRaises(EmulatedInputLibrary):
                world.client.run_remote_input(SimpleNamespace(address="private", state=state.path, seconds=10 * LATE),
                                              state)
        self.assertEqual([message.member for message in world.sent if message.destination != BUS_DAEMON],
                         ["CreateSession", "SelectDevices", "Start", "ConnectToEIS"])
        self.assertEqual(world.tracked, [])
