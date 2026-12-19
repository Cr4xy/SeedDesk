"""Guest-only synthetic producers and public D-Bus Camera client; production PipeWire/WirePlumber
and its SeedDesk adapter remain the permission authority. Graph producers use explicit guest
sockets, while consumers use only returned FDs.
"""
from __future__ import annotations

import json
import os
from pathlib import Path
import signal
import select
import socket
import struct
import sys
import threading
import time
import atomic_file

from camera_evidence import (FRAME_BYTES, HEIGHT, WIDTH, closed_capture, frame, graph_nodes,
                             inspect_frame, remote_nodes, stop_baseline, token)
from camera_pw_native import Registry, manager_descriptor


def bindings():
    global GLib, Gst, dbus, DBusGMainLoop
    import dbus
    import dbus.connection
    from dbus.mainloop.glib import DBusGMainLoop
    import gi
    gi.require_version("Gst", "1.0")
    from gi.repository import GLib, Gst
    Gst.init(None)


class State:
    def __init__(self, request):
        self.path = Path(request["state"])
        self.lock = threading.RLock()
        self.values = {"schema": 1, "sequence": 0, "phase": "starting",
            "allocation": request["allocation"], "revision": request["revision"],
            "fixture_sha256": request["fixture_sha256"], "pid": os.getpid(),
            "start_ticks": int(Path("/proc/self/stat").read_text().rsplit(")", 1)[1].split()[19])}
        if request["mode"] == "client":
            if os.environ.get("SEEDDESK_PROCESS_ALLOCATION") != request["allocation"]:
                raise RuntimeError("Camera client is outside its held process allocation")
            parent = os.getppid()
            self.values.update(parent_pid=parent, parent_start_ticks=int(
                Path(f"/proc/{parent}/stat").read_text().rsplit(")", 1)[1].split()[19]))
        self.update()

    def update(self, **values):
        with self.lock:
            if self.values.get("phase") == "failed":
                return
            self.values.update(values)
            self.values["sequence"] += 1
            encoded = json.dumps(self.values, separators=(",", ":"))
            if len(encoded.encode()) > 32768 or self.values["sequence"] > 128:
                raise RuntimeError("Camera publication bound exceeded")
            atomic_file.write_text(self.path, encoded)

    def fail(self, error):
        self.update(phase="failed", error=str(error)[:1024])


def watched_bus(pipeline, failure, ended=None):
    bus = pipeline.get_bus()
    bus.add_signal_watch()
    def message(_bus, value):
        if value.type == Gst.MessageType.ERROR:
            error, _debug = value.parse_error()
            if ended:
                ended("error", str(error))
            else:
                failure(str(error))
        elif value.type == Gst.MessageType.EOS:
            if ended:
                ended("eos", "")
            else:
                failure("synthetic producer ended unexpectedly")
    handler = bus.connect("message", message)
    return bus, handler


class Graph:
    def __init__(self, request, publish):
        self.request, self.publish = request, publish
        self.state = State(request)
        self.registry = None
        self.pipelines = []
        self.ready = False
        self.barrier_armed = False
        self.barrier_sequence = None
        self.loop = GLib.MainLoop()
        self.runtime = request["runtime"]

    def failure(self, error):
        self.state.fail(error)
        self.loop.quit()

    def changed(self):
        GLib.idle_add(self.arm)

    def arm(self):
        if self.registry is None:
            return False
        try:
            current = graph_nodes(list(self.registry.nodes.values()), self.request["allocation"])
        except ValueError:
            if self.ready:
                self.failure("the held synthetic graph lost one of its positive controls")
            return False
        if self.ready and current != self.state.values["graph"]:
            self.failure("the held synthetic graph replaced one of its original source identities")
            return False
        if self.barrier_armed:
            return False
        self.barrier_armed = True
        self.registry.sync()
        self.barrier_sequence = self.registry.pending
        return False

    def synchronized(self, sequence, rows):
        GLib.idle_add(self.completed, sequence, rows)

    def completed(self, sequence, rows):
        if not self.barrier_armed or sequence != self.barrier_sequence:
            return False
        try:
            nodes = graph_nodes(rows, self.request["allocation"])
            current = graph_nodes(list(self.registry.nodes.values()), self.request["allocation"])
        except ValueError:
            self.barrier_armed = False
            self.arm()
            return False
        if nodes != current:
            self.barrier_armed = False
            self.arm()
            return False
        if not self.ready:
            self.ready = True
            self.state.update(phase="ready", graph=nodes, sync=sequence,
                graph_socket=self.runtime + "/pipewire-0", pipewire_version=self.registry.version)
            self.publish(dict(self.state.values))
        return False

    def producer(self, role):
        pipeline = Gst.Pipeline.new("camera-fixture-" + role)
        self.pipelines.append(pipeline)
        sink = Gst.ElementFactory.make("pipewiresink")
        if not sink:
            raise RuntimeError("the guest has no maintained PipeWire GStreamer sink")
        descriptor = manager_descriptor(self.runtime)
        try:
            sink.set_property("fd", descriptor)
            sink.set_property("mode", 2)  # provide: ordinary Source, not a capture consumer
            sink.set_property("sync", False)
            properties = Gst.Structure.new_empty("props")
            properties.set_value("node.name", "seeddesk-camera-fixture-" + self.request["allocation"] + "-" + role)
            properties.set_value("node.description", "Synthetic Camera " + role)
            properties.set_value("media.class", "Audio/Source" if role == "audio" else "Video/Source")
            properties.set_value("media.role", {"camera": "Camera", "screen": "Screen", "audio": "Communication"}[role])
            sink.set_property("stream-properties", properties)
            if role == "audio":
                source = Gst.ElementFactory.make("audiotestsrc")
                source.set_property("is-live", True)
                pipeline.add(source)
                pipeline.add(sink)
                if not source.link(sink):
                    raise RuntimeError("synthetic audio source did not link")
            else:
                source = Gst.ElementFactory.make("appsrc")
                source.set_property("is-live", True)
                source.set_property("format", Gst.Format.TIME)
                source.set_property("caps", Gst.Caps.from_string(
                    f"video/x-raw,format=RGBA,width={WIDTH},height={HEIGHT},framerate=25/1"))
                source.set_property("max-buffers", 8)
                source.set_property("block", False)
                source.set_property("leaky-type", 2)
                sequence = 0
                def demand(element, _length):
                    nonlocal sequence
                    try:
                        sequence += 1
                        data = frame(self.request["allocation"], sequence, role)
                        buffer = Gst.Buffer.new_allocate(None, len(data), None)
                        buffer.fill(0, data)
                        buffer.pts = (sequence - 1) * Gst.SECOND // 25
                        buffer.duration = Gst.SECOND // 25
                        result = element.emit("push-buffer", buffer)
                        if result not in (Gst.FlowReturn.OK, Gst.FlowReturn.FLUSHING):
                            GLib.idle_add(self.failure, "synthetic frame push failed: " + str(result))
                    except Exception as error:
                        GLib.idle_add(self.failure, str(error))
                source.connect("need-data", demand)
                pipeline.add(source)
                pipeline.add(sink)
                if not source.link(sink):
                    raise RuntimeError("synthetic video source did not link")
            watched_bus(pipeline, self.failure)
            if pipeline.set_state(Gst.State.PLAYING) == Gst.StateChangeReturn.FAILURE:
                raise RuntimeError("synthetic source refused startup")
            # Plugin takes a dup while opening its core. Keep the original
            # until NULL cleanup, avoiding an asynchronous-start fd reuse.
            return descriptor
        except BaseException:
            os.close(descriptor)
            raise

    def run(self):
        descriptors = []
        try:
            self.registry = Registry(manager_descriptor(self.runtime), synchronized=self.synchronized,
                failed=lambda error: GLib.idle_add(self.failure, error), changed=self.changed)
            for role in ("camera", "screen", "audio"):
                descriptors.append(self.producer(role))
            self.loop.run()
            if self.state.values["phase"] == "failed":
                raise RuntimeError(self.state.values["error"])
        finally:
            for pipeline in reversed(self.pipelines):
                pipeline.set_state(Gst.State.NULL)
            if self.registry:
                self.registry.close()
            for descriptor in descriptors:
                os.close(descriptor)


PORTAL = "org.freedesktop.portal.Desktop"
BUS_DAEMON = ("org.freedesktop.DBus", "/org/freedesktop/DBus", "org.freedesktop.DBus")


class Client:
    def __init__(self, request):
        self.request = request
        self.state = State(request)
        self.loop = GLib.MainLoop()
        self.bus = None
        self.unique_name = self.portal_owner = None
        self.response_matches = []
        self.registry = self.pipeline = None
        self.descriptors = []
        self.closed = [False, False]
        self.sample = None
        self.graph = graph_nodes(list(json.loads(Path(request["graph_state"]).read_text())["graph"].values()), request["allocation"])
        self.graph_socket = json.loads(Path(request["graph_state"]).read_text())["graph_socket"]
        self.request_number = 0
        self.control = None
        self.response_seen = False
        self.enumerated = False
        self.response_log_count = 0
        self.retiring = False
        self.source = self.source_pad = None
        self.pad_identity = os.urandom(16).hex()
        self.hup_watches = {}
        self.hup_receipts = [None, None]
        self.control_watch = self.task_watch = None
        self.gst_bus = self.gst_handler = None
        self.arm = None

    def failure(self, error):
        if self.retiring:
            return False
        self.state.fail(error)
        self.loop.quit()
        return False

    def access(self):
        self.request_number += 1
        request_number = self.request_number
        self.response_seen = False
        handle = "camera" + self.request["allocation"] + str(self.request_number)
        sender = self.unique_name
        path = "/org/freedesktop/portal/desktop/request/" + sender[1:].replace(".", "_") + "/" + handle
        def response(code, results):
            if self.response_log_count < 4:
                self.response_log_count += 1
                print("CAMERA_RESPONSE " + json.dumps({"realtime_ns": time.time_ns(),
                    "boottime_ns": time.clock_gettime_ns(time.CLOCK_BOOTTIME),
                    "request": request_number, "code": int(code)}, separators=(",", ":")), flush=True)
            if self.response_seen:
                self.failure("Camera Response was delivered twice")
                return
            self.response_seen = True
            try:
                self.response(code, results)
            except Exception as error:
                self.failure(error)
        self.receive(response, "Response", "org.freedesktop.portal.Request", PORTAL, path=path)
        returned = self.camera.AccessCamera(dbus.Dictionary({"handle_token": dbus.String(handle)}, signature="sv"),
            timeout=self.request["seconds"])
        if str(returned) != path:
            raise RuntimeError("Camera returned a request owned by another caller")
        self.state.update(phase="picker", request_path=path, sender=sender,
            request_number=self.request_number, response_match_installed=True)

    def response(self, code, results):
        self.state.update(public_response={"request": self.request_number, "code": int(code),
                                          "error": str(results.get("error", ""))[:128]})
        if self.request_number == 1:
            if int(code) != 1 or str(results.get("error")) != "denied":
                raise RuntimeError("Camera denial returned no explicit denied Response: "
                    + repr(self.state.values["public_response"]))
            try:
                descriptor = self.camera.OpenPipeWireRemote(dbus.Dictionary({}, signature="sv"),
                    timeout=self.request["seconds"]).take()
            except dbus.DBusException as error:
                public_error = error.get_dbus_name()
            else:
                os.close(descriptor)
                raise RuntimeError("denied Camera caller received a remote FD")
            self.state.update(phase="denied", denial={"response": int(code), "error": str(results["error"]),
                "fd_received": False, "open_error": public_error})
            return
        if int(code) != 0:
            raise RuntimeError("approved Camera returned a failed public Response")
        self.descriptors.append(self.camera.OpenPipeWireRemote(dbus.Dictionary({}, signature="sv"),
            timeout=self.request["seconds"]).take())
        self.descriptors.append(self.camera.OpenPipeWireRemote(dbus.Dictionary({}, signature="sv"),
            timeout=self.request["seconds"]).take())
        if len(set(self.descriptors)) != 2:
            raise RuntimeError("Camera did not issue two independent returned descriptors")
        remote_facts = []
        for index, descriptor in enumerate(self.descriptors):
            connection = socket.socket(fileno=os.dup(descriptor))
            try:
                if connection.family != socket.AF_UNIX or connection.type != socket.SOCK_STREAM:
                    raise RuntimeError("Camera returned no native Unix stream remote")
                if connection.getpeername() != self.graph_socket:
                    raise RuntimeError("Camera FD belongs to another PipeWire server")
                cookie = struct.unpack("=Q", connection.getsockopt(socket.SOL_SOCKET, 57, 8))[0]  # Linux SO_COOKIE
                if not cookie:
                    raise RuntimeError("Camera FD has no kernel socket identity")
                remote_facts.append({"call": index + 1, "socket_cookie": cookie,
                                     "peer": self.graph_socket, "family": "AF_UNIX", "type": "SOCK_STREAM"})
            finally:
                connection.close()
            self.hup_watches[index] = GLib.io_add_watch(descriptor, GLib.IO_HUP | GLib.IO_ERR | GLib.IO_NVAL,
                lambda _channel, condition, held=index: self.remote_closed(held, condition))
        if remote_facts[0]["socket_cookie"] == remote_facts[1]["socket_cookie"]:
            raise RuntimeError("Camera returned two copies of one remote socket")
        self.state.update(remote_facts=remote_facts)
        self.registry = Registry(os.dup(self.descriptors[0]),
            synchronized=lambda sequence, rows: GLib.idle_add(self.enumeration, sequence, rows),
            failed=lambda error: GLib.idle_add(self.native_error, error))

    def native_error(self, error):
        if self.retiring:
            return False
        if not self.sample:
            return self.failure(error)
        # Core disconnect and the socket HUP are separate witnesses. A
        # teardown race does not turn a closure into a transient test error.
        self.state.update(core_disconnect=str(error)[:512])
        return False

    def enumeration(self, sequence, rows):
        if self.retiring:
            return False
        try:
            remote_nodes(rows, self.graph)
            self.enumerated = True
            self.state.update(phase="enumerated", graph=self.graph, remote_nodes=list(rows),
                sync=sequence, fds_received=2, enumeration_transport="pw_context_connect_fd")
            self.start_stream()
        except Exception as error:
            self.failure(error)
        return False

    def start_stream(self):
        self.pipeline = Gst.Pipeline.new("camera-returned-fd-consumer")
        source, sink = Gst.ElementFactory.make("pipewiresrc"), Gst.ElementFactory.make("appsink")
        if not source or not sink:
            raise RuntimeError("the guest has no maintained native PipeWire consumer")
        # Audited upstream gstpipewirecore.c (PW 1.0.5 and 1.6.9) uses
        # F_DUPFD_CLOEXEC before pw_context_connect_fd. Keep the returned
        # original alive for its independent HUP watch through retirement.
        source.set_property("fd", self.descriptors[1])
        source.set_property("target-object", str(self.graph["camera"]["serial"]))
        sink.set_property("caps", Gst.Caps.from_string(
            f"video/x-raw,format=RGBA,width={WIDTH},height={HEIGHT},framerate=25/1"))
        sink.set_property("sync", False)
        sink.set_property("emit-signals", True)
        sink.set_property("max-buffers", 8)
        sink.set_property("drop", True)
        sink.connect("new-sample", self.received)
        self.pipeline.add(source)
        self.pipeline.add(sink)
        self.source, self.source_pad = source, source.get_static_pad("src")
        if self.source_pad is None:
            raise RuntimeError("Camera consumer has no public capture pad")
        plugin = source.get_factory().get_plugin()
        if plugin is None or not plugin.get_version():
            raise RuntimeError("Camera consumer has no maintained plugin version evidence")
        self.state.update(gstreamer_version=Gst.version_string(), consumer_plugin_version=plugin.get_version())
        if not source.link(sink):
            raise RuntimeError("returned-FD Camera consumer did not link")
        self.gst_bus, self.gst_handler = watched_bus(self.pipeline, self.failure, self.stream_terminal)
        if self.pipeline.set_state(Gst.State.PLAYING) == Gst.StateChangeReturn.FAILURE:
            raise RuntimeError("returned-FD Camera consumer refused startup")

    def received(self, sink):
        if self.retiring:
            return Gst.FlowReturn.FLUSHING
        sample = sink.emit("pull-sample")
        try:
            if sample is None:
                raise RuntimeError("Camera consumer reported a missing sample")
            caps = sample.get_caps().get_structure(0)
            if caps.get_string("format") != "RGBA" or caps.get_value("width") != WIDTH or caps.get_value("height") != HEIGHT:
                raise RuntimeError("Camera negotiated a foreign frame shape")
            buffer = sample.get_buffer()
            if buffer.get_size() != FRAME_BYTES:
                raise RuntimeError("Camera delivered a partial frame")
            data = buffer.extract_dup(0, FRAME_BYTES)
            result = inspect_frame(data, self.request["allocation"])
            if self.sample is None:
                self.sample = result
                GLib.idle_add(self.frame_completed, result)
            return Gst.FlowReturn.OK
        except Exception as error:
            GLib.idle_add(self.failure, str(error))
            return Gst.FlowReturn.ERROR

    def frame_completed(self, result):
        if self.retiring:
            return False
        self.state.update(phase="streaming", frame=result,
            consumer_transport="GStreamer.pipewiresrc.connect_fd", consumer_plugin="pipewire",
            pipewire_version=self.registry.version)
        return False

    def stream_terminal(self, kind, detail):
        if self.retiring:
            return
        if not self.sample:
            self.failure("Camera stream failed before a complete positive sample: " + detail)
            return
        # A bus message is useful evidence, but normal native disconnection
        # can instead return GST_FLOW_FLUSHING and pause the source task.
        self.state.update(stream_terminal=kind)

    def capture_snapshot(self):
        if (self.retiring or self.source is None or self.source_pad is None
                or self.source.get_parent() != self.pipeline
                or self.source_pad.get_parent() != self.source
                or self.source.get_static_pad("src") != self.source_pad):
            raise RuntimeError("Camera capture pad or its original parent was lost")
        result = {"pad": self.pad_identity, "same_pad": True}
        for name, element in (("source", self.source), ("pipeline", self.pipeline)):
            status, current, pending = element.get_state(0)
            if (status not in (Gst.StateChangeReturn.SUCCESS, Gst.StateChangeReturn.NO_PREROLL)
                    or current != Gst.State.PLAYING or pending != Gst.State.VOID_PENDING):
                raise RuntimeError("Camera capture has a local or pending state change")
            result[name] = {"result": "success" if status == Gst.StateChangeReturn.SUCCESS else "no-preroll",
                            "current": "playing", "pending": "void-pending"}
        states = {Gst.TaskState.STARTED: "started", Gst.TaskState.PAUSED: "paused", Gst.TaskState.STOPPED: "stopped"}
        state = self.source_pad.get_task_state()
        if state not in states:
            raise RuntimeError("Camera capture task state is unavailable")
        result.update(task=states[state], boottime_ns=time.clock_gettime_ns(time.CLOCK_BOOTTIME))
        return result

    def arm_stop(self, command):
        if (type(command) is not dict or set(command) != {"arm_stop", "pid", "start_ticks"}
                or not token(command["arm_stop"], 32)
                or any(type(command[key]) is not int for key in ("pid", "start_ticks"))
                or (command["pid"], command["start_ticks"]) != (os.getpid(), self.state.values["start_ticks"])
                or self.arm is not None or self.request_number != 2
                or self.state.values["phase"] != "streaming" or not self.sample
                or len(self.descriptors) != 2 or any(self.closed)):
            raise RuntimeError("Camera Stop baseline belongs to another or completed caller")
        facts = self.state.values["remote_facts"]
        for index, descriptor in enumerate(self.descriptors):
            # No library owns these originals: PW's GStreamer plugin donates
            # F_DUPFD_CLOEXEC(fd), and Registry receives os.dup(first).
            poll = select.poll()
            poll.register(descriptor, select.POLLHUP | select.POLLERR | select.POLLNVAL)
            if poll.poll(0):
                raise RuntimeError("Camera remote closed before the Stop baseline")
            connection = socket.socket(fileno=os.dup(descriptor))
            try:
                cookie = struct.unpack("=Q", connection.getsockopt(socket.SOL_SOCKET, 57, 8))[0]
                if cookie != facts[index]["socket_cookie"] or connection.getpeername() != self.graph_socket:
                    raise RuntimeError("Camera Stop baseline borrowed another remote")
            finally:
                connection.close()
        baseline = {"nonce": command["arm_stop"], "pid": os.getpid(),
            "start_ticks": self.state.values["start_ticks"], "request": self.request_number,
            "frame_sequence": self.sample["sequence"], "socket_cookies": [row["socket_cookie"] for row in facts],
            "sockets_hup": [False, False], "local_close": False, "capture": self.capture_snapshot()}
        stop_baseline(dict(self.state.values, stop_baseline=baseline), command["arm_stop"])
        self.arm = baseline
        self.state.update(stop_baseline=baseline)

    def remote_closed(self, index, condition):
        self.hup_watches.pop(index, None)
        if self.retiring:
            return False
        if not condition & GLib.IO_HUP:
            return self.failure("Camera remote reported an error without actual socket HUP")
        receipt = {"call": index + 1, "socket_cookie": self.state.values["remote_facts"][index]["socket_cookie"],
            "nonce": self.arm["nonce"] if self.arm else None, "hup": True, "local_close": False,
            "boottime_ns": time.clock_gettime_ns(time.CLOCK_BOOTTIME)}
        self.hup_receipts[index] = receipt
        self.state.update(socket_closure=list(self.hup_receipts))
        if self.arm is None:
            return self.failure("Camera remote closed before the Stop baseline")
        self.closed[index] = True
        self.finish_closure()
        return False

    def finish_closure(self):
        if not self.retiring and all(self.closed) and self.task_watch is None:
            if self.observe_task_end():
                self.task_watch = GLib.timeout_add(self.request["observation_interval_ms"], self.observe_task_end)

    def observe_task_end(self):
        # Positive task state, never an interval without frames. Start this
        # cancellable observation only after both independent socket HUPs.
        if self.retiring:
            self.task_watch = None
            return False
        try:
            if self.arm is None or not all(self.closed):
                raise RuntimeError("Camera task end has no armed pair of socket HUPs")
            observed = self.capture_snapshot()
            if observed["task"] == "started":
                return True
            closure = {"sockets_hup": list(self.closed), "stream_ended": True,
                       "local_close": False, "capture": observed}
            closed_capture(dict(self.state.values, closure=closure))
            self.state.update(phase="closed", closure=closure)
        except Exception as error:
            self.failure(error)
        self.task_watch = None
        return False

    def command(self, _channel, condition):
        try:
            value = os.read(self.control, 1024)
            if self.retiring or condition & (GLib.IO_HUP | GLib.IO_ERR | GLib.IO_NVAL):
                raise RuntimeError("Camera fixture control was replayed or delivered out of order")
            if value == b"allow\n" and self.state.values["phase"] == "denied":
                self.access()
            else:
                self.arm_stop(json.loads(value))
        except Exception as error:
            self.failure(error)
            self.control_watch = None
            return False
        return True

    def bus_call(self, member, signature="", *arguments):
        return self.bus.call_blocking(*BUS_DAEMON, member, signature, arguments, timeout=self.request["seconds"])

    def receive(self, handler, signal_name, interface, sender, **keywords):
        """Deliver `sender`'s signals to `handler`. The match goes to the bus by AddMatch, and a receiver of the
        portal compares each signal's sender with the portal's owner, which follows its name."""
        match = self.bus.add_signal_receiver(handler, signal_name=signal_name, dbus_interface=interface,
                                             bus_name=sender, **keywords)
        if sender == PORTAL:
            match.set_sender_name_owner(self.portal_owner)
            self.response_matches.append(match)
        self.bus_call("AddMatch", "s", str(match))

    def owner_changed(self, _name, _previous, owner):
        self.portal_owner = str(owner)
        for match in self.response_matches:
            match.set_sender_name_owner(self.portal_owner)

    def run(self):
        DBusGMainLoop(set_as_default=True)
        # Use a plain Connection with `self.request["seconds"]` timeouts instead of BusConnection,
        # whose 25s libdbus default for Hello/AddMatch/GetNameOwner can time out and miss Response
        # signals. Subscribing to NameOwnerChanged before GetNameOwner ensures any later owner
        # change wins.
        self.bus = dbus.connection.Connection(os.environ["DBUS_SESSION_BUS_ADDRESS"])
        self.unique_name = str(self.bus_call("Hello"))
        self.receive(self.owner_changed, "NameOwnerChanged", BUS_DAEMON[2], BUS_DAEMON[0], path=BUS_DAEMON[1],
                     arg0=PORTAL)
        # Unlike BusConnection.get_object, plain Connection.get_object does not D-Bus-activate the
        # portal; call StartServiceByName explicitly so GetNameOwner sees the activated owner.
        self.bus_call("StartServiceByName", "su", PORTAL, 0)
        self.portal_owner = str(self.bus_call("GetNameOwner", "s", PORTAL))
        proxy = self.bus.get_object(PORTAL, "/org/freedesktop/portal/desktop", introspect=False)
        self.camera = dbus.Interface(proxy, "org.freedesktop.portal.Camera")
        try:
            self.control = os.open(self.request["control"], os.O_RDWR | os.O_NONBLOCK)
            if type(self.request.get("observation_interval_ms")) is not int or self.request["observation_interval_ms"] <= 0:
                raise RuntimeError("Camera has no scenario observation pacing")
            self.control_watch = GLib.io_add_watch(self.control,
                GLib.IO_IN | GLib.IO_HUP | GLib.IO_ERR | GLib.IO_NVAL, self.command)
            self.access()
            self.loop.run()
            if self.state.values["phase"] == "failed":
                raise RuntimeError(self.state.values["error"])
        finally:
            self.retire()

    def retire(self):
        # Retire the observer before anything can manufacture a task stop or
        # local socket close. Attempt every cleanup even if another one fails.
        self.retiring = True
        actions = [(GLib.source_remove, (source,))
                   for source in (*self.hup_watches.values(), self.control_watch, self.task_watch)
                   if source is not None]
        self.hup_watches.clear()
        self.control_watch = self.task_watch = None
        if self.gst_bus:
            actions.extend(((self.gst_bus.disconnect, (self.gst_handler,)),
                            (self.gst_bus.remove_signal_watch, ())))
        if self.pipeline:
            actions.append((self.pipeline.set_state, (Gst.State.NULL,)))
        if self.registry:
            actions.append((self.registry.close, ()))
        if self.bus:
            actions.append((self.bus.close, ()))
        actions.extend((os.close, (descriptor,)) for descriptor in self.descriptors)
        if self.control is not None:
            actions.append((os.close, (self.control,)))
        errors = []
        for action, arguments in actions:
            try:
                action(*arguments)
            except Exception as error:
                errors.append(error)
        if errors:
            for other in errors[1:]:
                errors[0].add_note(str(other))
            raise errors[0]


def main(request, publish=None):
    bindings()
    instance = Graph(request, publish) if request["mode"] == "graph" else Client(request)
    def interrupted(_signal, _frame):
        if instance.state.values["phase"] == "closed":
            instance.loop.quit()
        else:
            instance.failure("Camera fixture cancelled or watchdog expired")
    signal.signal(signal.SIGTERM, interrupted)
    signal.signal(signal.SIGALRM, interrupted)
    if request["seconds"] is not None:
        signal.setitimer(signal.ITIMER_REAL, request["seconds"])
    try:
        instance.run()
    except Exception as error:
        instance.state.fail(error)
        raise


if __name__ == "__main__":
    main(json.loads(sys.argv[1]))
