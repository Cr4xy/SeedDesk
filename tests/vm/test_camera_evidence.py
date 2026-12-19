"""False-pass controls for source identity, graph scope and actual closure."""
from __future__ import annotations

import unittest
import copy
import json
import os
import socket
import struct
from contextlib import ExitStack, contextmanager, nullcontext
from pathlib import Path
from tempfile import TemporaryDirectory
from types import SimpleNamespace
from unittest.mock import patch

import atomic_file
from camera_evidence import (CameraObservations, ROLES, closed_capture, frame, graph_nodes,
                             inspect_frame, pending_camera_request, remote_nodes, stop_baseline)
from vm_acceptance.camera_sources import consent_from_inventory, plate_from_inventory, stop_from_inventory
from vm_acceptance.operation import ObservationAuthority, StaleObservation


ALLOCATION, REVISION, SOURCE = "12" * 16, "34" * 20, "56" * 32


class MediaRestartHistory(unittest.TestCase):
    def record(self, entry, target=None):
        return {"complete": True, "same_process": True, "same_executable": True,
                "same_uid": True, "search_root_present": False,
                "startup_bound": {"btime_seconds": 1000, "ticks_per_second": 100},
                "selected_level": 1, "levels": [{"lstat_errno": 2}, {
                    "entry": {"last_changed_ns": entry},
                    "target": {"last_changed_ns": entry if target is None else target}}]}

    def test_restart_waits_past_the_conservative_bound_and_one_tick(self):
        from camera_service_observer import restart_readiness
        # A directory changed after the current lower bound can still predate
        # the actual service birth. Only a later kernel birth orders a restart.
        changed = 1000_165_000_000
        record = self.record(changed)
        self.assertFalse(restart_readiness(record, 10)["ready"])
        self.assertFalse(restart_readiness(record, 17)["ready"])
        self.assertTrue(restart_readiness(record, 18)["ready"])
        equality = self.record(1000_170_000_000)
        self.assertFalse(restart_readiness(equality, 18)["ready"])
        self.assertTrue(restart_readiness(equality, 19)["ready"])
        newer_target = self.record(changed, 1000_180_000_000)
        self.assertFalse(restart_readiness(newer_target, 19)["ready"])
        self.assertTrue(restart_readiness(newer_target, 20)["ready"])

    def test_incomplete_replaced_or_custom_history_cannot_order_a_restart(self):
        from camera_service_observer import restart_readiness
        for key in ("complete", "same_process", "same_executable", "same_uid"):
            record = self.record(0)
            record[key] = False
            with self.subTest(key=key), self.assertRaises(ValueError):
                restart_readiness(record, 100)
        record = self.record(0)
        record["search_root_present"] = True
        with self.assertRaises(ValueError):
            restart_readiness(record, 100)


def nodes():
    return {role: {"id": index, "serial": index + 100,
                  "name": "seeddesk-camera-fixture-" + ALLOCATION + "-" + role,
                  "class": media_class, "role": media_role, "permissions": 0o700}
            for index, (role, (media_class, media_role)) in enumerate(ROLES.items(), 10)}


def streaming():
    graph = nodes()
    return {"schema": 1, "sequence": 5, "phase": "streaming",
            "allocation": ALLOCATION, "revision": REVISION, "fixture_sha256": SOURCE,
            "pid": 200, "start_ticks": 100, "request_number": 2, "graph": graph,
            "remote_nodes": [graph["camera"]], "sync": 0x40000001,
            "fds_received": 2, "enumeration_transport": "pw_context_connect_fd",
            "remote_facts": [{"call": index, "socket_cookie": 100 + index,
                               "peer": "/run/user/1000/pipewire-0", "family": "AF_UNIX", "type": "SOCK_STREAM"}
                              for index in (1, 2)],
            "consumer_transport": "GStreamer.pipewiresrc.connect_fd",
            "gstreamer_version": "GStreamer 1.24.2", "consumer_plugin_version": "1.0.5",
            "frame": inspect_frame(frame(ALLOCATION, 27), ALLOCATION)}


def capture(task="started", when=10):
    playing = {"result": "success", "current": "playing", "pending": "void-pending"}
    return {"pad": "ab" * 16, "same_pad": True, "task": task, "boottime_ns": when,
            "source": dict(playing), "pipeline": dict(playing)}


def armed():
    value = streaming()
    value["stop_baseline"] = {"nonce": "cd" * 16, "pid": value["pid"], "start_ticks": value["start_ticks"],
        "request": 2, "frame_sequence": value["frame"]["sequence"], "socket_cookies": [101, 102],
        "sockets_hup": [False, False], "local_close": False, "capture": capture()}
    return value


def closed():
    value = armed()
    value.update(phase="closed", closure={"sockets_hup": [True, True], "stream_ended": True,
        "local_close": False, "capture": capture("paused", 30)},
        socket_closure=[{"call": index, "socket_cookie": 100 + index,
            "nonce": value["stop_baseline"]["nonce"], "hup": True, "local_close": False,
            "boottime_ns": 20} for index in (1, 2)])
    return value


class PendingConsentEvidence(unittest.TestCase):
    def pending(self):
        return {"phase": "picker", "pid": 200, "start_ticks": 100, "sender": ":1.2",
                "request_number": 1, "request_path": "/request/camera1", "response_match_installed": True}

    def test_cancelled_or_failed_caller_cannot_leave_a_wait_live(self):
        value = self.pending()
        original = pending_camera_request(value)
        for phase in ("failed", "denied", "closed"):
            with self.subTest(phase=phase), self.assertRaises(ValueError):
                pending_camera_request(dict(value, phase=phase), original)

    def test_replaced_caller_or_request_cannot_borrow_an_old_consent(self):
        value = self.pending()
        original = pending_camera_request(value)
        for update in ({"pid": 201}, {"start_ticks": 101}, {"sender": ":1.3"},
                       {"request_number": 2}, {"request_path": "/request/camera2"}):
            with self.subTest(update=update), self.assertRaises(ValueError):
                pending_camera_request(dict(value, **update), original)

    def test_response_publication_before_phase_failure_already_ends_pending(self):
        value = self.pending()
        for code in (0, 1, 2):
            with self.subTest(code=code), self.assertRaises(ValueError):
                pending_camera_request(dict(value, public_response={"request": 1, "code": code}))

    def test_second_request_may_retain_the_first_denial(self):
        value = dict(self.pending(), request_number=2, request_path="/request/camera2",
                     public_response={"request": 1, "code": 1, "error": "denied"})
        original = pending_camera_request(value)
        self.assertEqual(pending_camera_request(dict(value), original), original)

    def test_live_wait_rechecks_the_caller_before_accepting_a_stale_control(self):
        from vm_acceptance.camera_fixture_backend import GuestCameraFixtures
        backend = "vm_acceptance.camera_fixture_backend."
        # Its own constructor builds the fixture backend, over no guest it ever reaches.
        fixture = GuestCameraFixtures(object(), None, None, None, None)
        publications = iter((self.pending(), dict(self.pending(), phase="failed")))
        fixture.client_value = lambda *_: next(publications)
        fixture.keep_consent_evidence = lambda: None
        client = SimpleNamespace(terminal=SimpleNamespace(instance=SimpleNamespace(session="session")),
                                 receiver=SimpleNamespace(token=object()))
        with patch(backend + "operation_scope", lambda *_, **__: nullcontext()), \
                patch(backend + "observe_camera", side_effect=lambda _guest, select, **_: select({})), \
                patch(backend + "consent_from_inventory", return_value=object()):
            with self.assertRaises(ValueError):
                fixture.consent(client, deadline=object())


class FrameEvidence(unittest.TestCase):
    def test_requires_the_whole_nonce_sequence_payload(self):
        data = frame(ALLOCATION, 27)
        self.assertEqual(inspect_frame(data, ALLOCATION)["sequence"], 27)
        for bad in (data[:-1], data + b"x", data[:100] + b"x" + data[101:],
                    frame("ff" * 16, 27), frame(ALLOCATION, 27, "screen")):
            with self.subTest(size=len(bad)), self.assertRaises(ValueError):
                inspect_frame(bad, ALLOCATION)

    def test_zero_sequence_cannot_certify_a_sample(self):
        with self.assertRaises(ValueError):
            frame(ALLOCATION, 0)


class GraphEvidence(unittest.TestCase):
    def test_both_unrelated_positive_controls_must_really_exist(self):
        graph = nodes()
        self.assertEqual(graph_nodes(list(graph.values()), ALLOCATION), graph)
        for role in ("audio", "screen"):
            with self.subTest(role=role), self.assertRaises(ValueError):
                graph_nodes([row for key, row in graph.items() if key != role], ALLOCATION)

    def test_duplicate_or_reused_node_identity_is_refused(self):
        graph = nodes()
        with self.assertRaises(ValueError):
            graph_nodes(list(graph.values()) + [graph["audio"]], ALLOCATION)
        graph["screen"]["serial"] = graph["camera"]["serial"]
        with self.assertRaises(ValueError):
            graph_nodes(list(graph.values()), ALLOCATION)

    def test_remote_scope_cannot_be_proven_by_empty_or_foreign_enumeration(self):
        graph = nodes()
        remote_nodes([graph["camera"]], graph)
        for rows in ([], [graph["camera"], graph["audio"]],
                     [graph["camera"], graph["screen"]],
                     [dict(graph["camera"], serial=999)]):
            with self.subTest(rows=rows), self.assertRaises(ValueError):
                remote_nodes(rows, graph)


class PublicationEvidence(unittest.TestCase):
    def observer(self):
        return CameraObservations(ALLOCATION, REVISION, SOURCE)

    def test_an_exact_native_sample_is_accepted(self):
        self.observer().observe(streaming())

    def test_missing_barrier_or_path_connected_consumer_cannot_pass(self):
        for update in ({"sync": 0}, {"enumeration_transport": "socket-path"},
                       {"consumer_transport": "default-remote"}, {"fds_received": 1}):
            with self.subTest(update=update), self.assertRaises(ValueError):
                self.observer().observe(dict(streaming(), **update))

    def test_stale_revision_fixture_or_birth_cannot_supply_evidence(self):
        for update in ({"allocation": "aa" * 16}, {"revision": "bb" * 20},
                       {"fixture_sha256": "cc" * 32}, {"pid": True}, {"start_ticks": 0}):
            with self.subTest(update=update), self.assertRaises(ValueError):
                self.observer().observe(dict(streaming(), **update))
        observer = self.observer()
        observer.observe(streaming())
        with self.assertRaises(ValueError):
            observer.observe(dict(streaming(), sequence=6, start_ticks=101))

    def test_failure_sticks_after_a_later_good_publication(self):
        observer = self.observer()
        with self.assertRaises(ValueError):
            observer.observe(dict(streaming(), sync=0))
        with self.assertRaises(ValueError):
            observer.observe(streaming())

    def test_equal_sequence_cannot_replace_observed_content(self):
        observer = self.observer()
        observer.observe(streaming())
        with self.assertRaises(ValueError):
            observer.observe(dict(streaming(), frame=inspect_frame(frame(ALLOCATION, 28), ALLOCATION)))

    def test_denial_requires_public_response_and_public_no_fd(self):
        denial = {"response": 1, "error": "denied", "fd_received": False,
                  "open_error": "org.freedesktop.portal.Error.NotAllowed"}
        self.observer().observe(dict(streaming(), phase="denied", denial=denial))
        for update in ({"response": 0}, {"fd_received": True}, {"open_error": None}, {"error": "cancelled"}):
            with self.subTest(update=update), self.assertRaises(ValueError):
                self.observer().observe(dict(streaming(), phase="denied", denial=dict(denial, **update)))

    def test_both_sockets_and_stream_must_end_without_local_close(self):
        value = closed()
        self.observer().observe(value)
        for update in ({"sockets_hup": [True, False]}, {"sockets_hup": []},
                       {"stream_ended": False}, {"local_close": True}, {"sockets_hup": [1, 1]}):
            with self.subTest(update=update), self.assertRaises(ValueError):
                self.observer().observe(dict(value, closure=dict(value["closure"], **update)))

    def test_duplicate_socket_or_missing_socket_identity_cannot_pass(self):
        facts = streaming()["remote_facts"]
        for wrong in (None, [], [facts[0]], [facts[0], dict(facts[1], socket_cookie=facts[0]["socket_cookie"])],
                      [facts[0], dict(facts[1], peer="/run/foreign/pipewire-0")]):
            with self.subTest(facts=wrong), self.assertRaises(ValueError):
                self.observer().observe(dict(streaming(), remote_facts=wrong))


class CaptureClosureEvidence(unittest.TestCase):
    def test_arm_requires_live_frame_caller_sockets_task_and_nonce(self):
        value = armed()
        stop_baseline(value, "cd" * 16)
        for update in ({"pid": 201}, {"start_ticks": 101}, {"request": 1}, {"nonce": "ef" * 16},
                       {"frame_sequence": 26}, {"socket_cookies": [101, 101]}, {"sockets_hup": [False, True]},
                       {"local_close": True}, {"capture": capture("paused")}, {"capture": capture("stopped")}):
            with self.subTest(update=update), self.assertRaises(ValueError):
                stop_baseline(dict(value, stop_baseline=dict(value["stop_baseline"], **update)), "cd" * 16)
        for update in ({"frame": None}, {"remote_facts": [None, None]}, {"gstreamer_version": ""},
                       {"consumer_plugin_version": None}):
            with self.subTest(update=update), self.assertRaises(ValueError):
                stop_baseline(dict(value, **update))

    def test_terminal_task_cannot_be_foreign_running_unavailable_or_earlier(self):
        value = closed()
        for update in ({"pad": "ef" * 16}, {"same_pad": False}, {"task": "started"},
                       {"task": "future-state"}, {"task": None}, {"boottime_ns": 9}):
            bad = dict(value["closure"], capture=dict(value["closure"]["capture"], **update))
            with self.subTest(update=update), self.assertRaises(ValueError):
                closed_capture(dict(value, closure=bad))

    def test_both_elements_must_be_settled_playing_at_arm_and_end(self):
        for phase in ("stop_baseline", "closure"):
            for element in ("source", "pipeline"):
                for update in ({"result": "async"}, {"result": "failure"}, {"current": "paused"},
                               {"pending": "paused"}, {"pending": "null"}, {"pending": None}):
                    value = closed()
                    value[phase]["capture"][element].update(update)
                    with self.subTest(phase=phase, element=element, update=update), self.assertRaises(ValueError):
                        closed_capture(value)

    def test_each_hup_must_identify_its_original_socket_arm_and_interval(self):
        for index in (0, 1):
            for update in ({"call": 3}, {"call": True}, {"socket_cookie": 999}, {"nonce": "ef" * 16},
                           {"hup": False}, {"local_close": True}, {"boottime_ns": 9}, {"boottime_ns": 31}):
                value = closed()
                value["socket_closure"][index].update(update)
                with self.subTest(index=index, update=update), self.assertRaises(ValueError):
                    closed_capture(value)
        for receipts in (None, [], [closed()["socket_closure"][0], None]):
            with self.subTest(receipts=receipts), self.assertRaises(ValueError):
                closed_capture(dict(closed(), socket_closure=receipts))


class CaptureTaskObserver(unittest.TestCase):
    """Drive the actual guest observer in explicit orders without a Gst thread."""

    def world(self, directory):
        from camera_guest_fixture import Client, State
        calls = []
        gst = SimpleNamespace(StateChangeReturn=SimpleNamespace(SUCCESS="success", NO_PREROLL="no-preroll"),
            State=SimpleNamespace(PLAYING="playing", VOID_PENDING="void-pending", NULL="null"),
            TaskState=SimpleNamespace(STARTED="started", PAUSED="paused", STOPPED="stopped"))
        glib = SimpleNamespace(IO_HUP=1, IO_ERR=2, IO_NVAL=4,
            timeout_add=lambda interval, callback: calls.append(("observe", interval, callback)) or 44,
            source_remove=lambda source: calls.append(("cancel", source)))
        client = Client.__new__(Client)
        client.state = State({"state": str(Path(directory) / "client.json"), "mode": "graph",
                              "allocation": ALLOCATION, "revision": REVISION, "fixture_sha256": SOURCE})
        client.state.values.update(armed())
        client.retiring, client.arm = False, client.state.values["stop_baseline"]
        client.closed, client.hup_receipts, client.hup_watches = [False, False], [None, None], {0: 11, 1: 12}
        client.task_watch, client.control_watch = None, 13
        client.gst_bus = client.gst_handler = client.bus = client.registry = None
        client.control, client.descriptors = None, []
        client.request = {"observation_interval_ms": 100}
        client.sample, client.pad_identity = client.state.values["frame"], "ab" * 16
        client.loop = SimpleNamespace(quit=lambda: calls.append(("quit",)))
        playing = lambda _timeout: ("success", "playing", "void-pending")
        client.pipeline = SimpleNamespace(get_state=playing, set_state=lambda state: calls.append(("state", state)))
        client.source = SimpleNamespace(get_parent=lambda: client.pipeline, get_state=playing)
        client.source_pad = SimpleNamespace(get_parent=lambda: client.source, get_task_state=lambda: "started")
        client.source.get_static_pad = lambda _name: client.source_pad
        return client, gst, glib, calls

    @contextmanager
    def _patched_world(self, *, clock_ns=None):
        with TemporaryDirectory() as directory, ExitStack() as stack:
            client, gst, glib, calls = self.world(directory)
            stack.enter_context(patch.multiple("camera_guest_fixture", Gst=gst, GLib=glib, create=True))
            if clock_ns is not None:
                stack.enter_context(patch("camera_guest_fixture.time.clock_gettime_ns", return_value=clock_ns))
            yield client, glib, calls

    def test_actual_arm_requires_started_task_and_keeps_original_socket_fds_owned(self):
        for task in ("started", "paused", "stopped"):
            with self.subTest(task=task), self._patched_world() as (client, _glib, _calls), ExitStack() as resources:
                sockets = []
                for _index in range(2):
                    local, peer = socket.socketpair()
                    resources.enter_context(local)
                    resources.enter_context(peer)
                    sockets.append(local)
                client.descriptors = [connection.fileno() for connection in sockets]
                cookies = [struct.unpack("=Q", connection.getsockopt(socket.SOL_SOCKET, 57, 8))[0]
                           for connection in sockets]
                for fact, cookie in zip(client.state.values["remote_facts"], cookies):
                    fact["socket_cookie"] = cookie
                client.state.values.pop("stop_baseline")
                client.state.values["pid"] = os.getpid()
                client.arm, client.request_number, client.graph_socket = None, 2, ""
                client.source_pad.get_task_state = lambda: task
                command = {"arm_stop": "cd" * 16, "pid": os.getpid(), "start_ticks": 100}
                if task == "started":
                    client.arm_stop(command)
                    self.assertEqual(client.arm["socket_cookies"], cookies)
                    with self.assertRaises(RuntimeError):
                        client.arm_stop(command)
                else:
                    with self.assertRaises(ValueError):
                        client.arm_stop(command)
                    self.assertNotIn("stop_baseline", client.state.values)
                # Temporary socket wrappers and library donation use copies;
                # neither may close an original being watched for revocation.
                for connection in sockets:
                    self.assertEqual(connection.getsockopt(socket.SOL_SOCKET, socket.SO_TYPE), socket.SOCK_STREAM)

    def test_bus_and_core_errors_cannot_replace_hups_or_actual_task_end(self):
        with self._patched_world(clock_ns=20) as (client, glib, calls):
            client.stream_terminal("eos", "")
            client.stream_terminal("error", "")
            client.native_error("core disconnected")
            client.finish_closure()
            self.assertEqual(client.state.values["phase"], "streaming")
            self.assertEqual(calls, [])
            client.remote_closed(1, glib.IO_HUP)
            self.assertEqual(client.state.values["socket_closure"][1]["socket_cookie"], 102)
            self.assertIsNone(client.state.values["socket_closure"][0])
            self.assertEqual(calls, [])
            client.remote_closed(0, glib.IO_HUP)
            self.assertEqual(calls[0][:2], ("observe", 100))
            self.assertEqual(client.state.values["phase"], "streaming")
            client.source_pad.get_task_state = lambda: "paused"
            self.assertFalse(calls[0][2]())
            self.assertEqual(client.state.values["phase"], "closed")
            closed_capture(client.state.values)

    def test_already_ended_task_waits_for_second_hup_in_either_order(self):
        for order in ((0, 1), (1, 0)):
            with self.subTest(order=order), self._patched_world(clock_ns=20) as (client, glib, calls):
                client.source_pad.get_task_state = lambda: "stopped"
                client.remote_closed(order[0], glib.IO_HUP)
                self.assertEqual(client.state.values["phase"], "streaming")
                client.remote_closed(order[1], glib.IO_HUP)
                self.assertEqual(client.state.values["phase"], "closed")
                self.assertEqual(calls, [])

    def test_full_state_tuples_and_owned_parent_are_checked_by_live_sampler(self):
        for element in ("source", "pipeline"):
            for state in (("async", "playing", "paused"), ("success", "playing", "null"),
                          ("success", "paused", "void-pending"), ("future", "playing", "void-pending")):
                with self.subTest(element=element, state=state), self._patched_world() as (client, _glib, _calls):
                    getattr(client, element).get_state = lambda _timeout: state
                    with self.assertRaises(RuntimeError):
                        client.capture_snapshot()
        for problem in ("missing-pad", "foreign-parent", "unknown-task", "missing-api", "retiring"):
            with self.subTest(problem=problem), self._patched_world() as (client, _glib, _calls):
                if problem == "missing-pad":
                    client.source_pad = None
                elif problem == "foreign-parent":
                    client.source.get_parent = object
                elif problem == "unknown-task":
                    client.source_pad.get_task_state = lambda: "future"
                elif problem == "missing-api":
                    del client.source_pad.get_task_state
                else:
                    client.retiring = True
                with self.assertRaises((RuntimeError, AttributeError)):
                    client.capture_snapshot()

    def test_cleanup_cancels_observation_before_local_state_or_socket_close(self):
        with self._patched_world() as (client, glib, calls):
            client.task_watch, client.descriptors = 44, [51, 52]
            def local_null(state):
                calls.append(("state", state))
                client.source_pad.get_task_state = lambda: "stopped"
                self.assertFalse(client.observe_task_end())
                client.remote_closed(0, glib.IO_HUP)
            client.pipeline.set_state = local_null
            with patch("camera_guest_fixture.os.close", side_effect=lambda fd: calls.append(("close", fd))):
                client.retire()
            self.assertEqual(calls, [("cancel", 11), ("cancel", 12), ("cancel", 13), ("cancel", 44),
                                     ("state", "null"), ("close", 51), ("close", 52)])
            self.assertEqual(client.state.values["phase"], "streaming")
            self.assertNotIn("socket_closure", client.state.values)


class NameHasNoOwner(Exception):
    """The bus daemon's answer to GetNameOwner for a name nothing owns."""


class Receiver:
    """A signal receiver as dbus-python's `SignalMatch` keeps it: its string is the match rule."""

    def __init__(self, signal_name):
        self.signal_name = signal_name

    def set_sender_name_owner(self, _owner):
        pass

    def __str__(self):
        return f"type='signal',member='{self.signal_name}'"


class ActivatingSessionBus:
    """The application's bus as the Camera client's plain connection meets it. The connection asks the bus
    daemon nothing on its own; the daemon answers the client's calls. The product's portal is started only by
    D-Bus activation: nothing owns its name until a client asks the bus to start it (StartServiceByName)."""

    PORTAL_PROCESS = ":1.40"

    def __init__(self):
        self.owners, self.calls, self.closed = {}, [], False

    def call_blocking(self, _destination, _path, _interface, member, _signature, arguments, timeout=-1.0):
        self.calls.append((member, tuple(arguments), timeout))
        if member == "Hello":
            return ":1.33"
        if member == "AddMatch":
            return None
        if member == "StartServiceByName":
            if arguments[0] in self.owners:
                return 2
            self.owners[arguments[0]] = self.PORTAL_PROCESS
            return 1
        if member == "GetNameOwner":
            if arguments[0] not in self.owners:
                raise NameHasNoOwner(arguments[0])
            return self.owners[arguments[0]]
        raise AssertionError(f"the client asked the bus daemon for {member}")

    def add_signal_receiver(self, _handler, signal_name=None, **_keywords):
        return Receiver(signal_name)

    def get_object(self, name, path, introspect=True):
        return (name, path, introspect)

    def close(self):
        self.closed = True


class CameraClientBusSetup(unittest.TestCase):

    def test_a_client_that_starts_before_the_portal_starts_it_within_its_own_seconds(self):
        # Portal is D-Bus activated on request; without observation pacing, the run ends at the
        # client's own refusal right after bus setup.
        from camera_guest_fixture import PORTAL, Client
        bus = ActivatingSessionBus()
        loop = SimpleNamespace(quit=lambda: None, run=lambda: None)
        glib = SimpleNamespace(MainLoop=lambda: loop, source_remove=lambda _source: None)
        dbus = SimpleNamespace(connection=SimpleNamespace(Connection=lambda _address: bus),
                               Interface=lambda proxy, interface: (proxy, interface))
        with TemporaryDirectory() as directory, \
                patch.dict(os.environ, {"SEEDDESK_PROCESS_ALLOCATION": ALLOCATION,
                                        "DBUS_SESSION_BUS_ADDRESS": "unix:path=" + directory + "/bus"}), \
                patch.multiple("camera_guest_fixture", GLib=glib, dbus=dbus,
                               DBusGMainLoop=lambda **_keywords: None, create=True):
            graph = Path(directory) / "graph.json"
            atomic_file.write_text(graph, json.dumps({"graph": nodes(), "graph_socket": ""}))
            control = Path(directory) / "control"
            atomic_file.write_text(control, "")
            client = Client({"state": str(Path(directory) / "client.json"), "mode": "client",
                             "allocation": ALLOCATION, "revision": REVISION, "fixture_sha256": SOURCE,
                             "graph_state": str(graph), "control": str(control), "seconds": 37.5})
            with self.assertRaisesRegex(RuntimeError, "no scenario observation pacing"):
                client.run()
        members = [member for member, _arguments, _timeout in bus.calls]
        self.assertEqual(bus.owners, {PORTAL: ActivatingSessionBus.PORTAL_PROCESS})
        self.assertEqual(client.portal_owner, ActivatingSessionBus.PORTAL_PROCESS)
        # The owner's changes are followed from before the portal starts, so none is missed.
        self.assertLess(members.index("AddMatch"), members.index("StartServiceByName"))
        self.assertLess(members.index("StartServiceByName"), members.index("GetNameOwner"))
        self.assertEqual({timeout for _member, _arguments, timeout in bus.calls}, {37.5})
        self.assertTrue(bus.closed)


class StopArmHostEvidence(unittest.TestCase):
    def fixture(self, publications):
        from vm_acceptance.camera_fixture_backend import GuestCameraFixtures
        writes = []
        fixture = GuestCameraFixtures(SimpleNamespace(ssh=writes.append), None, None, None, None)
        fixture.directory = "/owned-camera-fixture"
        values = iter(publications)
        fixture.client_value = lambda *_: next(values)
        return fixture, writes

    def call(self, fixture):
        def await_value(observe, accepts, **_kwargs):
            value = observe()
            while not accepts(value):
                value = observe()
            return value
        backend = "vm_acceptance.camera_fixture_backend."
        with patch(backend + "uuid.uuid4", return_value=SimpleNamespace(hex="cd" * 16)), \
                patch(backend + "await_condition", side_effect=await_value):
            fixture.arm_stop(object(), SimpleNamespace(pid=200, start_ticks=100), SimpleNamespace(remaining=300))

    def test_fresh_arm_is_one_action_and_observation_cannot_replay_it(self):
        fixture, writes = self.fixture([streaming(), armed()])
        self.call(fixture)
        self.assertEqual(len(writes), 1)
        self.assertIn("200", writes[0])
        self.assertEqual(fixture.stop_arm_nonce, "cd" * 16)
        with self.assertRaises(RuntimeError):
            self.call(fixture)
        self.assertEqual(len(writes), 1)

    def test_stale_arm_and_preinput_hup_cannot_certify_running_capture(self):
        foreign = armed()
        foreign["stop_baseline"]["nonce"] = "ef" * 16
        partial = armed()
        partial["socket_closure"] = [closed()["socket_closure"][0], None]
        for value in (foreign, partial, closed(), dict(armed(), phase="failed")):
            fixture, writes = self.fixture([value])
            with self.subTest(value=value), self.assertRaises((ValueError, RuntimeError)):
                self.call(fixture)
            self.assertEqual(len(writes), 1)


class GraphBarrierEvidence(unittest.TestCase):

    def world(self):
        from camera_guest_fixture import Graph
        directory = self.enterContext(TemporaryDirectory())
        published = []
        with patch("camera_guest_fixture.GLib", SimpleNamespace(MainLoop=lambda: SimpleNamespace(quit=lambda: None)),
                   create=True):
            graph = Graph({"state": str(Path(directory) / "graph.json"), "allocation": ALLOCATION,
                "revision": REVISION, "fixture_sha256": SOURCE, "mode": "graph", "runtime": "/run/user/1000"},
                published.append)
        graph.registry = SimpleNamespace(nodes={row["id"]: row for row in nodes().values()},
                                         pending=22, version="1.0.5")
        graph.barrier_armed, graph.barrier_sequence = True, 22
        return graph, published

    def test_an_earlier_initial_sync_cannot_publish_ready_for_a_later_barrier(self):
        graph, published = self.world()
        graph.completed(21, list(nodes().values()))
        self.assertEqual(published, [])
        self.assertFalse(graph.ready)

    def test_a_control_lost_after_sync_cannot_supply_stale_positive_evidence(self):
        graph, published = self.world()
        graph.registry.nodes.pop(nodes()["audio"]["id"])
        graph.completed(22, list(nodes().values()))
        self.assertEqual(published, [])
        self.assertFalse(graph.ready)

    def test_an_already_ready_graph_must_fail_when_a_positive_control_disappears(self):
        graph, published = self.world()
        graph.completed(22, list(nodes().values()))
        self.assertEqual(len(published), 1)
        graph.registry.nodes.pop(nodes()["screen"]["id"])
        graph.arm()
        self.assertEqual(graph.state.values["phase"], "failed")


class ProviderOwnershipEvidence(unittest.TestCase):
    def setUp(self):
        self.authority = ObservationAuthority()
        self.token = self.authority.capture()

    @staticmethod
    def node(role, identity, parent, value=None):
        return {"role": role, "control_id": identity, "parent": parent, "label": "same translated label",
                "interaction": {"supports_press": role == "button", "enabled": True},
                "value": value, "sources": []}

    def inventory(self, *, shell=False):
        if shell:
            body = [self.node("dialog", "camera.consent", None),
                    self.node("button", "camera.allow_for_run", 0), self.node("button", "camera.deny", 0)]
        else:
            body = [self.node("page", "camera-page", None),
                    self.node("list-item", "camera.grant.91", 0, {"kind": "resource", "namespace": "camera.grant",
                        "identity": "91", "incarnation": "200:100", "complete": True}),
                    self.node("button", "camera.stop.91", 1)]
        return {"session_id": "the-session", "sources": [{"application_id": "seeddesk-desktop" if shell else "settings",
                "window": None if shell else 17, "build_id": "actual-provider", "status": "complete", "nodes": body}]}

    def stop(self, inventory):
        return stop_from_inventory(inventory, "the-session", 17, 200, 100, self.token)

    def test_stop_binds_one_grant_and_actual_birth_without_display_labels(self):
        result = self.stop(self.inventory())
        self.assertEqual((result.key.namespace, result.key.identity, result.key.incarnation),
                         ("camera.grant", "91", "200:100"))
        self.assertEqual(result.control.selector.control_id, "camera.stop.91")
        self.assertEqual(result.row.selector.control_id, "camera.grant.91")
        self.assertEqual(result.control.selector.window, 17)
        self.assertEqual(result.control.selector.build, "actual-provider")
        self.assertIs(result.control.selector.observation, self.token)

    def test_same_label_or_pid_cannot_substitute_another_process_birth(self):
        inventory = self.inventory()
        inventory["sources"][0]["nodes"][1]["value"]["incarnation"] = "200:101"
        self.assertIsNone(self.stop(inventory))

    def test_unknown_caller_and_incomplete_provider_supply_no_authority(self):
        for field, value in (("status", "truncated"), ("status", "unavailable"), ("build_id", ""), ("window", 18)):
            inventory = self.inventory()
            inventory["sources"][0][field] = value
            self.assertIsNone(self.stop(inventory))
        inventory = self.inventory()
        inventory["sources"][0]["nodes"][1]["value"] = {"kind": "resource", "namespace": "", "identity": "",
                                                         "incarnation": "", "complete": False}
        self.assertIsNone(self.stop(inventory))

    def test_a_stop_from_another_row_or_observation_cannot_be_combined(self):
        inventory = self.inventory()
        inventory["sources"][0]["nodes"][2]["parent"] = 0
        self.assertIsNone(self.stop(inventory))
        row_only, button_only = self.inventory(), self.inventory()
        row_only["sources"][0]["nodes"].pop()
        button_only["sources"][0]["nodes"][1]["value"]["incarnation"] = "201:100"
        self.assertIsNone(self.stop(row_only))
        self.assertIsNone(self.stop(button_only))

    def test_grant_id_and_resource_identity_must_agree(self):
        for identity in ("92", "091", "0", str(1 << 64)):
            inventory = self.inventory()
            inventory["sources"][0]["nodes"][1]["value"]["identity"] = identity
            with self.subTest(identity=identity), self.assertRaises(ValueError):
                self.stop(inventory)

    def test_duplicate_providers_controls_or_matching_callers_are_refused(self):
        inventory = self.inventory()
        inventory["sources"].append(copy.deepcopy(inventory["sources"][0]))
        with self.assertRaises(ValueError):
            self.stop(inventory)
        inventory = self.inventory()
        inventory["sources"][0]["nodes"].append(copy.deepcopy(inventory["sources"][0]["nodes"][2]))
        with self.assertRaises(ValueError):
            self.stop(inventory)
        inventory = self.inventory()
        other = copy.deepcopy(inventory["sources"][0]["nodes"][1])
        other["control_id"], other["value"]["identity"] = "camera.grant.92", "92"
        inventory["sources"][0]["nodes"].append(other)
        with self.assertRaises(ValueError):
            self.stop(inventory)

    def test_foreign_session_and_retired_epoch_are_refused(self):
        inventory = self.inventory()
        inventory["session_id"] = "other-session"
        with self.assertRaises(StaleObservation):
            self.stop(inventory)
        self.authority.invalidate()
        with self.assertRaises(StaleObservation):
            self.stop(self.inventory())

    def test_consent_requires_both_choices_under_one_complete_dialog(self):
        result = consent_from_inventory(self.inventory(shell=True), "the-session", self.token)
        self.assertEqual(result.allow.selector.control_id, "camera.allow_for_run")
        self.assertEqual(result.deny.selector.control_id, "camera.deny")
        for mutation in ("truncated", "outside", "absent"):
            inventory = self.inventory(shell=True)
            if mutation == "truncated":
                inventory["sources"][0]["status"] = "truncated"
            elif mutation == "outside":
                inventory["sources"][0]["nodes"][2]["parent"] = None
            else:
                inventory["sources"][0]["nodes"].pop()
            self.assertIsNone(consent_from_inventory(inventory, "the-session", self.token))

    def test_plate_requires_camera_in_use_panel_with_details_button(self):
        def plate_inventory(label="Camera in use", button="Camera details", parent=0, status="complete"):
            nodes = [
                {"role": "panel", "control_id": None, "parent": None, "label": label,
                 "interaction": {"supports_press": False, "enabled": False},
                 "value": None, "sources": []},
                {"role": "button", "control_id": None, "parent": parent, "label": button,
                 "interaction": {"supports_press": True, "enabled": True},
                 "value": None, "sources": []},
            ]
            return {"session_id": "the-session", "sources": [{"application_id": "seeddesk-desktop",
                    "window": None, "build_id": "actual-provider", "status": status, "nodes": nodes}]}

        found = plate_from_inventory(plate_inventory(), "the-session", self.token)
        self.assertEqual(found.selector.role, "panel")
        self.assertEqual(found.selector.label, "Camera in use")
        for bad in (
            plate_inventory(label="Camera use cannot be checked"),
            plate_inventory(button="Other"),
            plate_inventory(parent=None),
            plate_inventory(status="truncated"),
        ):
            self.assertIsNone(plate_from_inventory(bad, "the-session", self.token))


if __name__ == "__main__":
    unittest.main()
