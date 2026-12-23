from __future__ import annotations

import base64
from dataclasses import replace
import hashlib
import json
from pathlib import Path
import shlex
import subprocess
import uuid
import atomic_file

from camera_evidence import CameraObservations, graph_nodes, pending_camera_request, stop_baseline
from .causal_wait import await_condition
from .camera_fixtures import CameraClient
from .camera_sources import (camera_inventory_summary, consent_from_inventory, observe_camera,
                             plate_from_inventory, stop_from_inventory)
from .configuration import ROOT
from .guest_probe_process import GuestProbeProcess
from .operation import StaleObservation, operation_scope
from .owned_process import OwnedProcessSource, launch_source
from .operation_executor import Press
from .scheduling import OBSERVATION_QUIET_FLOOR
from .ui_outcomes import ControlFlags, ReceiverObservation, ReceiverRef, WindowRef


GUEST_LEAVES = ("camera_guest_fixture.py", "camera_pw_native.py", "camera_evidence.py",
                "camera_service_observer.py")


class GuestCameraFixtures:
    def __init__(self, guest, bridge, observations, executor, receivers):
        self.guest, self.bridge, self.observations, self.receivers = guest, bridge, observations, receivers
        self.executor = executor
        self.allocation = uuid.uuid4().hex
        self.directory = "/home/seedtest/seeddesk-camera-fixture-" + self.allocation
        self.revision = subprocess.check_output(["git", "rev-parse", "HEAD"], cwd=ROOT, text=True).strip()
        self.sources = {name: (ROOT / "tests/vm" / name).read_bytes() for name in GUEST_LEAVES}
        self.sources["atomic_file.py"] = (ROOT / "scripts/atomic_file.py").read_bytes()
        self.source_hash = hashlib.sha256(b"".join(name.encode() + b"\0" + self.sources[name]
                                                 for name in self.sources)).hexdigest()
        self.client_observer = CameraObservations(self.allocation, self.revision, self.source_hash)
        self.graph_observer = CameraObservations(self.allocation, self.revision, self.source_hash)
        self.graph_owner = self.client_owner = None
        self.terminal = self.client = self.graph = None
        self.services = None
        self.service_command = None
        self.directory_created = False
        self.prepared = False
        self.request_again_sent = False
        self.stop = None
        self.stop_arm_nonce = None
        self.service_history = []
        self.consent_history = {"observations": 0, "changes": [], "changes_omitted": 0}

    def write(self, path, data):
        if type(data) is str:
            data = data.encode()
        self.guest.ssh("printf %s " + shlex.quote(base64.b64encode(data).decode())
            + " | base64 -d | sudo -u seedtest tee " + shlex.quote(path) + " >/dev/null")

    def prepare(self, *, deadline):
        with operation_scope(deadline, guest=self.guest):
            if self.prepared or self.directory_created:
                raise RuntimeError("Camera fixture was prepared twice")
            self.uid = int(self.guest.ssh("id -u seedtest").stdout.strip())
            self.runtime = f"/run/user/{self.uid}"
            self.guest.ssh("sudo -u seedtest mkdir -m 0700 " + shlex.quote(self.directory))
            self.directory_created = True
            for name, data in self.sources.items():
                self.write(self.directory + "/" + name, data)
            # Start the maintained user services using their normal user bus.
            # They use the normally installed adapter, never a fixture policy.
            service_command = ("sudo -u seedtest env XDG_RUNTIME_DIR=" + shlex.quote(self.runtime)
                + " DBUS_SESSION_BUS_ADDRESS=" + shlex.quote("unix:path=" + self.runtime + "/bus")
                + " systemctl --user ")
            self.service_command = service_command
            active = self.guest.ssh(service_command + "is-active pipewire.service wireplumber.service", check=False)
            self.services = tuple(line == "active" for line in active.stdout.splitlines())
            if len(self.services) != 2:
                raise RuntimeError("Camera fixture has no complete production user-service baseline")
            installed = self.guest.ssh("sha256sum /usr/share/wireplumber/scripts/seeddesk-managed-client.lua && "
                "find /etc/wireplumber -type f -name '*seeddesk-managed-client*' -exec sha256sum {} +")
            if not installed.stdout.strip():
                raise RuntimeError("Camera guest has no installed managed-client adapter evidence")
            self.installed_policy = installed.stdout.strip()
            expected_build = subprocess.check_output([str(ROOT / "target/release/seeddesk"),
                                                       "--seeddesk-build-id"], text=True).strip()
            actual_build = self.guest.ssh("/opt/seeddesk/seeddesk --seeddesk-build-id").stdout.strip()
            if actual_build != expected_build or not actual_build:
                raise StaleObservation("Camera fixture guest runs a different runtime build")
            self.runtime_build = actual_build
            # The guest's user manager may have started media before normal
            # host setup installed the adapter. Load that installed policy
            # through the stock units before creating any fixture nodes.
            self.await_restart_history(deadline)
            self.guest.ssh(service_command + "restart pipewire.service wireplumber.service")
            self.capture_service_history("after_restart")
            request = self.request("graph", deadline)
            request.update(runtime=self.runtime, seconds=None)
            # The root supervisor/cgroup owns the payload before it drops uid.
            source = ("import json, os, sys\n"
                + "os.initgroups('seedtest', " + str(self.uid) + ")\n"
                + "os.setgid(" + str(self.uid) + "); os.setuid(" + str(self.uid) + ")\n"
                + "sys.path.insert(0, " + repr(self.directory) + ")\n"
                + "from camera_guest_fixture import main\n"
                + "main(json.loads(" + repr(json.dumps(request)) + "), publish)\n")
            self.graph_owner = GuestProbeProcess(self.guest, self.bridge.shell().session,
                                                source, (), lifetime=None)
            self.graph_owner.start(deadline=deadline)
            evidence = self.graph_owner.read(deadline=deadline)
            self.graph = self.graph_observer.observe(evidence)
            if self.graph["phase"] != "ready" or self.graph.get("graph_socket") != self.runtime + "/pipewire-0":
                raise RuntimeError("Camera fixture did not complete on the guest production graph")
            graph_nodes(list(self.graph["graph"].values()), self.allocation)
            self.graph_owner.acknowledge(deadline=deadline)
            self.prepared = True

    def await_restart_history(self, deadline):
        # Prove an absent WirePlumber data root via its surviving ancestor and observe the btime
        # bound before the single restart (new account dirs can predate service birth yet beat
        # whole-second btime).
        # Never retry access or restart media in response to a failed Camera request.
        def observe():
            main = self.guest.ssh(self.service_command
                + "show wireplumber.service --property=MainPID --value").stdout.strip()
            if not main.isascii() or not main.isdecimal() or len(main) > 10:
                raise RuntimeError("Camera fixture cannot order an unidentified media service")
            result = self.guest.ssh("sudo -u seedtest /usr/bin/python3 "
                + shlex.quote(self.directory + "/camera_service_observer.py")
                + " --before-restart " + main + " " + str(self.uid))
            if len(result.stdout.encode()) > 32768:
                raise RuntimeError("Camera restart history exceeded its bound")
            return json.loads(result.stdout)
        await_condition(observe, lambda value: value["ready"] is True,
                        boundary="account data predates the media startup lower bound",
                        seconds=deadline.remaining)

    def request(self, mode, deadline):
        return {"allocation": self.allocation, "revision": self.revision, "fixture_sha256": self.source_hash,
                "state": self.directory + "/" + mode + ".json", "mode": mode,
                "seconds": deadline.remaining, "graph_state": self.directory + "/graph.json",
                "control": self.directory + "/control",
                "observation_interval_ms": max(1, int(1000 * OBSERVATION_QUIET_FLOOR))}

    def launch_client(self, *, deadline):
        with operation_scope(deadline, guest=self.guest):
            if not self.prepared or self.client_owner:
                raise RuntimeError("Camera client requires its one ready graph allocation")
            self.capture_service_history("before_client_launch")
            self.terminal = self.bridge.new_terminal(deadline)
            path = self.directory + "/client.json"
            self.client_owner = OwnedProcessSource(self.guest, self.terminal.instance, self.allocation,
                self.directory + "/camera-" + self.allocation + ".owner",
                self.directory + "/camera-" + self.allocation + ".release")
            self.guest.ssh("sudo -u seedtest mkfifo -m 0600 " + shlex.quote(self.directory + "/control"))
            reference = ReceiverRef("camera-portal", self.allocation, self.allocation,
                                    "camera-returned-fd-v1", self.terminal.instance.observation)
            self.client = CameraClient(reference, self.terminal)
            self.receivers.register(reference, lambda bound: self.read(bound))
            command = ("/usr/bin/python3", self.directory + "/camera_guest_fixture.py",
                       json.dumps(self.request("client", deadline)))
            stub, marker = self.directory + "/startup.py", self.directory + "/started"
            self.write(stub, launch_source(command, self.allocation, self.client_owner.owner_path,
                                          self.client_owner.release_path, seconds=deadline.remaining))
            self.bridge.submit_terminal(self.terminal,
                "python3 " + shlex.quote(stub) + " > " + shlex.quote(self.directory + "/client.log")
                + " 2>&1 &\n: > " + shlex.quote(marker), marker, deadline=deadline)
            self.client_owner.await_owner(deadline)
            self.capture_service_history("before_access")
            self.client_owner.release(deadline)
            return self.client

    def capture_service_history(self, phase):
        """Keep four best-effort snapshots; these are never scenario assertions."""
        if len(self.service_history) >= 4:
            return
        record = {"phase": phase, "complete": False}
        try:
            if self.service_command is None or not self.directory_created:
                record["unavailable"] = "fixture_not_prepared"
            else:
                main = self.guest.ssh(self.service_command
                    + "show wireplumber.service --property=MainPID --value", check=False)
                value = main.stdout.strip()
                if main.returncode or not value.isascii() or not value.isdecimal() or len(value) > 10:
                    record["unavailable"] = "service_pid"
                else:
                    result = self.guest.ssh("sudo -u seedtest /usr/bin/python3 "
                        + shlex.quote(self.directory + "/camera_service_observer.py")
                        + " " + value + " " + str(self.uid), check=False)
                    if result.returncode or len(result.stdout.encode()) > 32768:
                        record["unavailable"] = "observer_command_or_bound"
                    else:
                        record.update(json.loads(result.stdout))
        except Exception as error:
            record["unavailable"] = type(error).__name__
        self.service_history.append(record)
        try:
            evidence = {"schema": 1, "revision": self.revision, "allocation": self.allocation,
                        "fixture_sha256": self.source_hash, "runtime_build": getattr(self, "runtime_build", None),
                        "snapshots": self.service_history}
            atomic_file.write_text(self.guest.work / "camera-service-history.json",
                                  json.dumps(evidence, indent=2) + "\n")
        except OSError:
            # Losing optional diagnostics cannot change the Camera verdict.
            record["artifact_unavailable"] = True

    def graph_current(self, deadline):
        result = self.guest.ssh("cat " + shlex.quote(self.directory + "/graph.json"))
        value = self.graph_observer.observe(json.loads(result.stdout))
        if value.get("graph") != self.graph["graph"] or value["phase"] != "ready":
            raise StaleObservation("the original Camera fixture graph changed")
        return value

    def read(self, deadline):
        with operation_scope(deadline, guest=self.guest):
            self.graph_current(deadline)
            publication = self.client_owner.read_publication(self.directory + "/client.json", deadline)
            value = None
            for record in publication.records:
                if record is not None:
                    value = self.client_observer.observe(record)
            if publication.ended:
                raise RuntimeError("Camera public caller exited before owned fixture retirement")
            return None if value is None else ReceiverObservation(self.client.receiver, value["sequence"], value)

    def client_value(self, client, deadline):
        if client is not self.client:
            raise StaleObservation("Camera command belongs to another client allocation")
        observed = self.read(deadline)
        if observed is None:
            raise RuntimeError("Camera client has no complete publication")
        return observed.state

    def consent(self, client, *, deadline):
        with operation_scope(deadline, guest=self.guest):
            original = pending_camera_request(self.client_value(client, deadline))

            def select(inventory):
                summary = camera_inventory_summary(inventory)
                history = self.consent_history
                history["observations"] += 1
                history.setdefault("first", summary)
                if history.get("last") != summary:
                    if len(history["changes"]) < 6:
                        history["changes"].append({"observation": history["observations"], "source": summary})
                    else:
                        history["changes_omitted"] += 1
                history["last"] = summary
                pending_camera_request(self.client_value(client, deadline), original)
                return consent_from_inventory(inventory, client.terminal.instance.session, client.receiver.token)

            try:
                return observe_camera(self.guest, select, deadline=deadline,
                    boundary="the original Camera request's complete consent provider")
            finally:
                self.keep_consent_evidence()

    def keep_consent_evidence(self):
        evidence = {"schema": 1, "allocation": self.allocation, "revision": self.revision,
                    "fixture_sha256": self.source_hash, "consent": self.consent_history}
        try:
            encoded = json.dumps(evidence, indent=2) + "\n"
            if len(encoded.encode()) > 131072:
                encoded = json.dumps({"schema": 1, "allocation": self.allocation,
                    "revision": self.revision, "unavailable": "consent_artifact_bound"}) + "\n"
            atomic_file.write_text(self.guest.work / "camera-consent-observer.json",
                                  encoded)
        except OSError:
            pass  # Optional diagnostic loss never changes the Camera verdict.

    def request_again(self, client, *, deadline):
        with operation_scope(deadline, guest=self.guest):
            if self.request_again_sent or self.client_value(client, deadline)["phase"] != "denied":
                raise RuntimeError("Camera second request has no original public denial")
            self.request_again_sent = True
            self.guest.ssh("python3 -c " + shlex.quote(
                "import os; fd=os.open(" + repr(self.directory + "/control")
                + ",os.O_WRONLY|os.O_NONBLOCK); os.write(fd,b'allow\\n'); os.close(fd)"))

    def verify_frame(self, client, *, deadline):
        with operation_scope(deadline, guest=self.guest):
            value = self.client_value(client, deadline)
            if value["phase"] != "streaming" or value["graph"] != self.graph["graph"]:
                raise RuntimeError("Camera has no complete sample from its original production graph")
            self.keep_evidence(value)

    def verify_plate(self, client, *, deadline):
        with operation_scope(deadline, guest=self.guest):
            def select(inventory):
                value = self.client_value(client, deadline)
                if value["phase"] != "streaming" or value["graph"] != self.graph["graph"]:
                    raise RuntimeError("Camera stream ended before the Camera in use indicator appeared")
                return plate_from_inventory(inventory, client.terminal.instance.session,
                                            client.receiver.token)

            observe_camera(self.guest, select, deadline=deadline,
                           boundary="the desktop's Camera in use indicator")

    def stop_control(self, client, *, deadline):
        with operation_scope(deadline, guest=self.guest):
            value = self.client_value(client, deadline)
            if value["phase"] != "streaming" or self.stop is not None:
                raise RuntimeError("Camera Stop has no original held stream")
            owner = self.client_owner.process_owner
            if owner is None or (value["pid"], value["start_ticks"]) != (owner.pid, owner.start_ticks):
                raise StaleObservation("Camera Stop caller no longer matches its held process birth")
            window = WindowRef(self.bridge.menu_entry("Settings", "settings", True, deadline))
            def row(identity):
                return self.observations.resolve_control(replace(
                    window.instance.selector("tree-item", ""), control_id=identity), deadline=deadline)

            # Settings names only the sidebar rows in view. Folding the two long groups above
            # Security & Privacy brings Camera up on the guest's small display.
            for group in (row("group-personal"), row("group-devices")):
                self.executor.ensure(Press(group), ControlFlags(group, expanded=False), deadline=deadline)
            page = row("page-camera")
            self.executor.ensure(Press(page), ControlFlags(page, selected=True), deadline=deadline)
            self.stop = observe_camera(self.guest, lambda inventory: stop_from_inventory(inventory,
                window.instance.session, window.instance.window, owner.pid, owner.start_ticks,
                window.instance.observation), deadline=deadline,
                boundary="the original public Camera caller's complete grant row and Stop control")
            self.arm_stop(client, owner, deadline)
            return self.stop

    def arm_stop(self, client, owner, deadline):
        if self.stop_arm_nonce is not None:
            raise RuntimeError("Camera Stop baseline cannot be replayed")
        self.stop_arm_nonce = uuid.uuid4().hex
        command = json.dumps({"arm_stop": self.stop_arm_nonce, "pid": owner.pid,
                              "start_ticks": owner.start_ticks}, separators=(",", ":")) + "\n"
        self.guest.ssh("python3 -c " + shlex.quote(
            "import os; fd=os.open(" + repr(self.directory + "/control")
            + ",os.O_WRONLY|os.O_NONBLOCK)\ntry:\n os.write(fd," + repr(command.encode())
            + ")\nfinally:\n os.close(fd)"))
        def acknowledged(value):
            if (value["phase"] != "streaming" or value.get("closure") is not None
                    or any(receipt is not None for receipt in value.get("socket_closure", []))):
                raise RuntimeError("Camera capture ended before its Stop input")
            baseline = value.get("stop_baseline")
            if baseline is None:
                return False
            stop_baseline(value, self.stop_arm_nonce)
            return True
        await_condition(lambda: self.client_value(client, deadline), acknowledged,
            boundary="the original running Camera capture's Stop baseline", seconds=deadline.remaining)

    def keep_evidence(self, value):
        evidence = dict(value, installed_adapter=self.installed_policy,
                        runtime_build=self.runtime_build, runtime_revision=self.revision)
        if self.stop is not None:
            evidence["selected_stop"] = dict(namespace=self.stop.key.namespace, grant=self.stop.key.identity,
                                             caller_birth=self.stop.key.incarnation)
        atomic_file.write_text(self.guest.work / "camera-returned-fd.json", json.dumps(evidence, indent=2) + "\n")

    def verify_closure(self, client, *, deadline):
        with operation_scope(deadline, guest=self.guest):
            value = self.client_value(client, deadline)
            if value["phase"] != "closed":
                raise RuntimeError("Camera Stop did not close both already-issued remotes and stream")
            if self.stop_arm_nonce is None:
                raise RuntimeError("Camera Stop has no original armed capture")
            stop_baseline(value, self.stop_arm_nonce)
            self.keep_evidence(value)

    def capture_failure(self, error, *, deadline):
        with operation_scope(deadline, guest=self.guest):
            self.capture_service_history("failure")
            result = self.guest.ssh("cat " + shlex.quote(self.directory + "/client.log")
                + "; cat " + shlex.quote(self.directory + "/client.json")
                + "; cat " + shlex.quote(self.directory + "/graph.json")
                + ("; " + self.service_command + "status pipewire.service wireplumber.service"
                   if self.service_command else ""), check=False)
            source = dict(revision=self.revision, fixture_sha256=self.source_hash,
                          runtime_build=getattr(self, "runtime_build", None),
                          installed_adapter=getattr(self, "installed_policy", None))
            atomic_file.write_text(self.guest.work / "camera-fixture-failure.txt",
                                  json.dumps(source, indent=2) + "\n" + result.stdout + result.stderr)

    def retire_dependents(self, *, deadline):
        errors = []
        if self.client_owner:
            try:
                self.client_owner.terminate(deadline)
            except BaseException as error:
                errors.append(error)
        if self.graph_owner:
            try:
                self.graph_owner.retire(deadline=deadline)
            except BaseException as error:
                errors.append(error)
        if errors:
            for other in errors[1:]:
                errors[0].add_note(str(other))
            raise errors[0]

    def restore_resources(self, *, deadline):
        with operation_scope(deadline, guest=self.guest):
            if self.services is not None:
                stopped = [name for name, was_active in zip(("pipewire.service", "wireplumber.service"), self.services)
                           if not was_active]
                if stopped:
                    self.guest.ssh(self.service_command + "stop " + " ".join(stopped))
