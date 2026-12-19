from __future__ import annotations

from .guest_recipes import selected_guest_recipe
from .guest_facts import discover_guest_executable

import base64
from dataclasses import asdict, dataclass
import json
from pathlib import Path
import shlex
import uuid

from .fixture_backend import (
    GuestFixtureBackend, capture_ui_inventory_summary, raise_cleanup_failures, run_cleanup_steps,
    run_probe_once
)
from .operation import StaleObservation, operation_scope
from .owned_process import OwnedProcessSource, launch_source
from .portal_source import PortalCodec, PortalSource
from . import printing_probe
from .printing_fixtures import (
    DiscoveredPrinter, PrintClient, PrintJob, PrintRequest, PrintStatus,
    PrintingApp, PrintingFiles,
)
from .printing_sources import (
    _advertised_row, _printing_await, _printing_controls, _printing_fragment, _printing_dialog,
    _exact_print_job, _approved_print_options, _exact_user_default,
)
from .ui_outcomes import ControlRef, ReceiverObservation, ReceiverRef, WindowRef
from .visual import ppm_color_count, settle_frame
import atomic_file
import test_capabilities


QUEUE = "SeedDeskFixture"
ADDRESS = "ipp://localhost:8631/ipp/print"
# The search reports the sink at the host name the guest advertises, over
# each transport it registers; the queue is added at this transport and port.
ADVERTISED_TRANSPORT = "ipp://"
ADVERTISED_ENDPOINT = ":8631/ipp/print"
# The face of every plain button Settings' Printers page draws: the shared
# button's resting colour (`BUTTON_IDLE` in seeddesk-app-commons' theme,
# Original's `widgets.shared_button_idle`).
PLAIN_BUTTON_FACE = (60, 65, 77)
# A queue the case never added is already restored.
REMOVE_QUEUE = "sudo lpadmin -x " + QUEUE + " || ! lpstat -p " + QUEUE + " >/dev/null 2>&1"
POLICY = b'''polkit.addRule(function(action, subject) {
  if (subject.user == "seedtest" &&
      (action.id == "org.seeddesk.printing-admin-v1" ||
       action.id.indexOf("org.opensuse.cupspkhelper.mechanism.") == 0)) return polkit.Result.YES;
});\n'''


PRINT_EXIT_RECEIPT = r'''import json, os, sys
from pathlib import Path
owner_path, result_path, waited_pid, status = sys.argv[1:]
owner = json.loads(Path(owner_path).read_text())
parent = os.getppid()
parent_birth = int(Path(f"/proc/{parent}/stat").read_text().rsplit(")", 1)[1].split()[19])
if (any(type(owner.get(key)) is not int or owner[key] <= 0
        for key in ("pid", "start_ticks", "parent_pid", "parent_start_ticks"))
        or owner["pid"] != int(waited_pid) or owner["parent_pid"] != parent
        or owner["parent_start_ticks"] != parent_birth):
    raise RuntimeError("the shell wait does not belong to the owned Printing child")
result = dict(owner, status=int(status), reaped=True)
path = Path(result_path)
with path.with_suffix(".new").open("x") as stream:
    json.dump(result, stream)
if path.exists():
    raise RuntimeError("Printing already published the child's terminal result")
path.with_suffix(".new").replace(path)
'''


@dataclass
class _Client:
    source: PortalSource
    owner: OwnedProcessSource
    path: str
    submit: str
    terminal_submission: object | None = None
    terminal_finish_attempted: bool = False
    terminal_result: object | None = None


class GuestPrintingFixtures(GuestFixtureBackend):

    def __init__(self, guest, bridge, observations, executor, receivers, *, recipe=None):
        self._init_backend(guest, bridge, observations, executor, receivers, with_token=False, with_observer=True)
        self._allocation = uuid.uuid4().hex
        self._directory = "/home/seedtest/seeddesk-printing-fixture-" + self._allocation
        self._unit = "seeddesk-print-sink-" + self._allocation
        self._recipe = recipe if recipe is not None else selected_guest_recipe()
        self._policy = self._recipe.printing.polkit_rules_directory + "/00-seeddesk-print-fixture-" + self._allocation + ".rules"
        self._files = PrintingFiles(self._allocation, QUEUE, ADDRESS)
        self._windows = []
        self._owned_windows = []
        self._dependents_retired = False
        self._restoration_attempted = False
        self._clients = {}
        self._jobs = set()
        self._gtk_documents = {}
        self._prepared = False
        self._prepared_once = False
        self._uid = None
        self._runtime = None
        self._probe_sequence = 0
        self._probe_owners = []
        self._sink_owner = None
        self._sink_birth = None
        self._sink_printer = None
        self._advertised_uri = None
        self._advertised_address = None
        self._device_uri = None
        self._queue_printer = None
        self._sink_document = None
        self._sink_release_issued = False
        self._completed = {}

    def _write(self, path, content, *, privileged=False):
        if isinstance(content, str):
            content = content.encode("utf-8")
        encoded = base64.b64encode(content).decode("ascii")
        target = ("sudo tee " + shlex.quote(path) + " >/dev/null" if privileged
                  else "cat > " + shlex.quote(path))
        self._guest.ssh("printf %s " + shlex.quote(encoded) + " | base64 -d | " + target)

    def _new_sink_owner(self):
        # Shared custody fences the creator as well as the eventual service.
        # Retain this inert owner before any fallible start or readiness step.
        from .guest_probe_process import GuestProbeProcess
        return GuestProbeProcess(self._guest, None, printing_probe.SINK_SERVICE,
                                 (self._directory,), lifetime=None, allocation=self._allocation)

    def _probe(self, command, deadline, *, privileged=False, allow_unready=False, **values):
        deadline.check("observing the allocated printing endpoint")
        self._probe_sequence += 1
        request = dict(allocation=self._allocation, sequence=self._probe_sequence,
                       command=command, seconds=deadline.remaining, privileged=privileged, **values)
        owner = self._new_probe_owner(request, deadline)
        # Registration, release, child tools and creator transport all belong to
        # this retained scope, even when start/read loses its first reply.
        self._probe_owners.append(owner)
        def accept(result):
            if (type(result) is not dict or result.get("allocation") != self._allocation
                    or set(result) != {"allocation", "sequence", "success", "result", "failure"}
                    or type(result.get("sequence")) is not int
                    or result["sequence"] != self._probe_sequence
                    or type(result.get("success")) is not bool
                    or result["success"] and result["failure"] is not None
                    or not result["success"] and (result["result"] is not None
                        or type(result["failure"]) is not dict
                        or set(result["failure"]) != {"kind", "detail"}
                        or any(type(value) is not str for value in result["failure"].values()))):
                raise StaleObservation("printing returned a stale or foreign observation")
            return result
        result = run_probe_once(
            owner, deadline, accept, "the finite printing observation produced a second result",
            retirement_message="the finite printing observer has no completed retirement",
        )
        if not result["success"]:
            if allow_unready and result["failure"]["kind"] == "RuntimeError":
                return None
            raise RuntimeError("the allocated printing observation failed: " + result["failure"]["detail"])
        return result["result"]

    def _new_probe_owner(self, request, deadline):
        from .guest_probe_process import GuestProbeProcess
        return GuestProbeProcess(self._guest, None, printing_probe.OBSERVATION_SERVICE,
            (self._directory, json.dumps(request)), lifetime=deadline)

    def _ready_queue(self, deadline):
        uri = "ipp://localhost/printers/" + QUEUE
        queue = self._probe("printer", deadline, uri=uri)
        if (queue.get("device-uri") != self._device_uri
                or queue.get("printer-is-accepting-jobs") is not True
                or type(queue.get("printer-uuid")) is not str
                or not queue["printer-uuid"].startswith("urn:uuid:")):
            raise RuntimeError("the installed queue does not target the verified advertised printer")
        if (self._probe("jobs", deadline, uri=uri)
                or self._probe("jobs", deadline, uri=ADDRESS)
                or self._probe("documents", deadline)):
            raise RuntimeError("the printing allocation already contains an earlier job or document")
        self._queue_printer = queue

    def _live(self):
        self._observer.observation.check()
        if self._retired or not self._prepared:
            raise StaleObservation("the Printing fixture is not an active allocation")

    def _window(self, window, deadline, *, live=True):
        self._live()
        return self._require_owned_window(
            window, deadline, live=live,
            not_owned_message="Printing did not allocate this native window",
            closed_message="the allocated Printing window has closed",
        )

    def _client(self, client):
        self._live()
        if type(client) is not PrintClient or client not in self._clients:
            raise StaleObservation("Printing did not allocate this portal caller")
        client.receiver.token.check()
        return self._clients[client]

    def _job(self, job):
        if type(job) is not PrintJob or job not in self._jobs:
            raise StaleObservation("the CUPS job was not accepted for this Printing allocation")
        self._client(job.client)
        return job.number

    def prepare(self, *, deadline):
        with operation_scope(deadline, guest=self._guest) as deadline:
            if self._prepared_once:
                raise RuntimeError("the Printing fixture was already prepared")
            self._prepared_once = True
            self._bridge.ensure_unlocked(deadline=deadline)
            self._uid = int(self._guest.ssh("id -u").stdout.strip())
            self._runtime = f"/run/user/{self._uid}"
            if self._uid <= 0:
                raise RuntimeError("Printing requires its ordinary desktop user")
            existing = self._guest.ssh("lpstat -p", check=False)
            if existing.stdout.strip():
                raise RuntimeError("printing guest already has queues; use a fresh disposable fixture")
            self._prepared = True
            document = (Path(__file__).resolve().parents[3]
                        / "crates/seeddesk-printing/tests/document.pdf").read_bytes()
            self._guest.ssh("mkdir -m 700 -- " + shlex.quote(self._directory))
            self._guest.ssh("mkdir -m 700 -- " + shlex.quote(self._directory + "/sink")
                            + " " + shlex.quote(self._directory + "/receipts"))
            self._write(self._directory + "/probe.py", Path(printing_probe.__file__).read_bytes())
            self._sink_owner = self._new_sink_owner()
            self._unit = self._sink_owner.unit
            self._write(self._directory + "/printing.json", json.dumps(dict(
                allocation=self._allocation, unit=self._unit, name="SeedDesk Printing Fixture " + self._allocation,
                guard_seconds=deadline.remaining, user=self._recipe.user,
                services=self._recipe.printing.services,
                scheduler_log=self._recipe.printing.scheduler_log,
                lpinfo=discover_guest_executable(self._guest, self._recipe.executable_candidates["lpinfo"]),
                ippeveprinter=discover_guest_executable(self._guest, self._recipe.executable_candidates["ippeveprinter"]))))
            callback = self._directory + "/consume"
            self._write(callback, "#!/bin/sh\nexec /usr/bin/python3 -I -B "
                + shlex.quote(self._directory + "/probe.py") + ' callback "$@"\n')
            self._guest.ssh("chmod 700 -- " + shlex.quote(callback))
            if self._recipe.printing.stop_services:
                self._guest.ssh("sudo systemctl stop " + shlex.join(self._recipe.printing.stop_services), check=False)
            self._write(self._directory + "/document.pdf", document)
            self._write(self._policy, POLICY, privileged=True)
            self._guest.ssh("sudo systemctl start " + shlex.join(self._recipe.printing.services))
            self._guest.ssh("sudo cupsctl PreserveJobFiles=Yes PreserveJobHistory=Yes LogLevel=debug")
            # Leave the listener on the guest's interfaces. `-n localhost`
            # binds loopback only, while Avahi advertises its network address.
            self._sink_owner.start(deadline=deadline)
            started = self._sink_owner.read(deadline=deadline)
            if (type(started) is not dict or started.get("kind") != "printer-started"
                    or started.get("allocation") != self._allocation
                    or type(started.get("server")) is not dict
                    or set(started["server"]) != {"pid", "start_ticks"}
                    or any(type(value) is not int or value <= 0 for value in started["server"].values())):
                raise RuntimeError("the owned printer omitted its actual server process birth")
            self._sink_birth = started["server"]
            self._sink_printer = _printing_await(deadline, "the real IPP listener answering", lambda:
                self._probe("printer", deadline, uri=ADDRESS, allow_unready=True))
            if (type(self._sink_printer.get("printer-uuid")) is not str
                    or not self._sink_printer["printer-uuid"].startswith("urn:uuid:")
                    or self._sink_printer.get("printer-is-accepting-jobs") is not True
                    or "application/pdf" not in self._sink_printer.get("document-format-supported", [])
                    or self._probe("jobs", deadline, uri=ADDRESS)):
                raise RuntimeError("the fresh printer is not ready to accept its first PDF")
            def advertised():
                uris = self._probe("advertisements", deadline)
                if not uris:
                    return None
                if (len(uris) != 1 or type(uris[0]) is not dict
                        or type(uris[0].get("uri")) is not str or type(uris[0].get("address")) is not str
                        or any(not uris[0][key].startswith(ADVERTISED_TRANSPORT)
                               or not uris[0][key].endswith(ADVERTISED_ENDPOINT) for key in ("uri", "address"))):
                    raise RuntimeError("Avahi returned an ambiguous or foreign printing endpoint")
                value = self._probe("printer", deadline, uri=uris[0]["address"], allow_unready=True)
                if value is None:
                    return None
                if value.get("printer-uuid") != self._sink_printer["printer-uuid"]:
                    raise RuntimeError("the advertised endpoint names another IPP printer")
                return uris[0]
            ready = _printing_await(deadline,
                "the owned Avahi advertisement answering as the exact receiver", advertised)
            self._advertised_uri, self._advertised_address = ready["uri"], ready["address"]
            self._sink_owner.acknowledge(deadline=deadline)
            self._files = PrintingFiles(self._allocation, QUEUE, self._advertised_uri)
            return self._files

    def launch(self, app, *, deadline):
        self._live()
        if type(app) is not PrintingApp:
            raise TypeError("Printing can launch only its declared native applications")
        with operation_scope(deadline, guest=self._guest) as deadline:
            if app is PrintingApp.TERMINAL:
                window = self._bridge.new_terminal(deadline)
            else:
                identity, label = app.value
                window = WindowRef(self._bridge.menu_entry(label, identity, True, deadline=deadline))
            self.retain_window(window, deadline=deadline)
            if window.instance.window is None or window.instance.client_process is None:
                raise RuntimeError("Printing launch has no mapped window and native client birth")
            return window

    def await_printers(self, window, *, deadline):
        """
        Opening the Printers page triggers an initial foreground refresh; do not treat its pending
        receipt as the baseline for another operation.
        Settings exposes the active page's work state on its window root, so that state belongs to
        Printers only while shown.
        """
        with operation_scope(deadline, guest=self._guest) as deadline:
            self._window(window, deadline)

            def settled():
                nodes = _printing_controls(self._guest, window, deadline)
                pages = [node for node in nodes if node.get("control_id") == "printers-page"]
                roots = [node for node in nodes if node.get("control_id") == "settings-window"]
                if len(pages) > 1 or len(roots) > 1:
                    raise RuntimeError("Settings repeats its Printers page's or its window's root observation")
                if not pages or not roots:
                    return None
                value = roots[0].get("value")
                if not isinstance(value, dict) or value.get("kind") != "scope" or value.get("complete") is not True:
                    return None
                work = value.get("work")
                return window if work is None or work.get("state") in {"succeeded", "failed"} else None
            _printing_await(deadline, "the Printers page's initial service observation", settled)

    def retain_window(self, window, *, deadline):
        self._live()
        if type(window) is not WindowRef or window in self._owned_windows:
            raise StaleObservation("Printing requires a newly acquired native window")
        window.instance.check(self._guest)
        self._bridge.require_native(window.instance, deadline=deadline)
        self._windows.append(window)
        # These references restrict this fixture's operations; process signal
        # authority and births remain solely in the shared native tracker.
        self._owned_windows.append(window)

    def allocate_client(self, terminal, request, *, deadline):
        with operation_scope(deadline, guest=self._guest) as deadline:
            instance = self._window(terminal, deadline)
            if instance.application != "seedterm" or type(request) is not PrintRequest:
                raise TypeError("Printing callers require the owned terminal and a declared request")
            if any(client.request is request for client in self._clients):
                raise ValueError("the declared Printing request was already allocated")
            if request is PrintRequest.GTK:
                self._ready_queue(deadline)
            nonce = uuid.uuid4().hex
            path = self._runtime + f"/seeddesk-portal-vm-{nonce}.json"
            owner = OwnedProcessSource(self._guest, instance, nonce, path + ".owner", path + ".release")
            source = PortalSource(self._guest, path, path + ".log", instance,
                                  codec=PortalCodec.PRINTING, process_source=owner)
            reference = ReceiverRef("printing-portal", nonce, nonce, "printing-v1",
                                    instance.observation, terminal)
            client = PrintClient(reference, terminal, request, "Fixture " + nonce)
            allocation = _Client(source, owner, path, path + ".submit")
            self._clients[client] = allocation
            self._receivers.register(reference, lambda bound: self._read(client, bound))
            document = "/dev/zero" if request is PrintRequest.INVALID_DOCUMENT else self._directory + "/document.pdf"
            args = ["printing", "--document", document, "--title", client.title]
            if request is PrintRequest.PREPARED:
                args.extend(("--prepare", "--wait-submit", allocation.submit))
            elif request in {PrintRequest.REFUSED, PrintRequest.INVALID_DOCUMENT, PrintRequest.INVALID_PARENT}:
                args.extend(("--expect-response", "2"))
            elif request in {PrintRequest.CANCELLED, PrintRequest.LOCKED}:
                args.extend(("--expect-response", "1"))
            elif request is PrintRequest.CLOSED:
                args.append("--close-request")
            elif request is PrintRequest.GTK:
                args.extend(("--gtk", "--completion-seconds", str(deadline.remaining)))
            if request is PrintRequest.INVALID_PARENT:
                args.extend(("--parent-window", "wayland:missing-print-parent"))
            command = ('exec /opt/seeddesk/portal-client --address "$DBUS_SESSION_BUS_ADDRESS" --state '
                       + shlex.quote(path) + " " + shlex.join(args))
            stub = path + ".startup.py"
            self._write(stub, launch_source(("/bin/sh", "-c", command), nonce,
                owner.owner_path, owner.release_path, seconds=deadline.remaining))
            script = path + ".sh"
            self._write(script, "python3 " + shlex.quote(stub) + " > " + shlex.quote(path + ".log")
                + " 2>&1 &\nseeddesk_printing_pid=$!\n"
                + 'if wait "$seeddesk_printing_pid"; then seeddesk_printing_status=0; '
                + 'else seeddesk_printing_status=$?; fi\n'
                + "python3 -c " + shlex.quote(PRINT_EXIT_RECEIPT) + " "
                + shlex.quote(owner.owner_path) + " " + shlex.quote(path + ".completion")
                + ' "$seeddesk_printing_pid" "$seeddesk_printing_status" || return $?\n'
                + 'return "$seeddesk_printing_status"\n')
            allocation.terminal_submission = self._bridge.submit_terminal_pending(
                terminal, ". " + shlex.quote(script), deadline=deadline)
            allocation.terminal_submission.await_started(deadline=deadline)
            owner.await_owner(deadline)
            return client

    def _read(self, client, deadline):
        value = self._client(client).source.read(deadline)
        return None if value is None else ReceiverObservation(client.receiver, 0, value)

    def release_client(self, client, *, deadline):
        with operation_scope(deadline, guest=self._guest):
            self._client(client).owner.release(deadline)

    def dialog(self, client, *, deadline):
        with operation_scope(deadline, guest=self._guest):
            allocation = self._client(client)
            value = allocation.source.read(deadline)
            if value is None or value.get("phase") != "picker":
                raise RuntimeError("dialog ownership requires this caller's actual pending request")
            return _printing_await(deadline, "the allocated public document in its actual Print dialog",
                               lambda: _printing_dialog(self._guest, client, deadline))

    def accepted_job(self, client, *, deadline):
        with operation_scope(deadline, guest=self._guest):
            value = self._client(client).source.read(deadline)
            if value is None or value.get("phase") != "accepted":
                raise RuntimeError("the allocated caller has no actual accepted job")
            job = PrintJob(client, value["job"])
            self._jobs.add(job)
            return job

    def discovered_printer(self, window, *, deadline):
        with operation_scope(deadline, guest=self._guest):
            self._window(window, deadline)
            node = _advertised_row(self._guest, window, ADVERTISED_TRANSPORT, ADVERTISED_ENDPOINT, deadline)
            uri = node["label"].rsplit(" — ", 1)[-1]
            printer = self._probe("printer", deadline, uri=uri)
            if (self._sink_printer is None or printer.get("printer-uuid") != self._sink_printer["printer-uuid"]
                    or self._device_uri is not None and uri != self._device_uri):
                raise RuntimeError("the Printers page discovered a different advertised printer")
            self._device_uri = uri
            return DiscoveredPrinter(ControlRef.from_node("settings", node), node["label"])

    def queue_control(self, window, *, deadline):
        with operation_scope(deadline, guest=self._guest):
            self._window(window, deadline)
            node = _printing_fragment(self._guest, window, QUEUE + " —", deadline, button=True)
            identity = node.get("control_id")
            if type(identity) is not str or not identity.startswith("printer-queue-"):
                raise RuntimeError("the actual queue has no retained control identity")
            return ControlRef.from_node("settings", node)

    def assert_status(self, window, status, *, deadline):
        if type(status) is not PrintStatus:
            raise TypeError("Printing status checks name only declared business results")
        with operation_scope(deadline, guest=self._guest):
            self._window(window, deadline)
            _printing_fragment(self._guest, window, status.value, deadline)

    def assert_no_queues(self, *, deadline):
        self._live()
        with operation_scope(deadline, guest=self._guest):
            if self._guest.ssh("lpstat -p", check=False).stdout.strip():
                raise RuntimeError("discovery created a queue instead of remaining read-only")

    def assert_user_default(self, *, deadline):
        self._live()
        with operation_scope(deadline, guest=self._guest):
            value = self._guest.ssh("head -c 65537 ~/.cups/lpoptions").stdout
            _exact_user_default(value, QUEUE)

    def assert_options(self, job, *, deadline):
        with operation_scope(deadline, guest=self._guest):
            number = self._job(job)
            uri = "ipp://localhost/printers/" + QUEUE
            attributes = _exact_print_job(self._probe("jobs", deadline, uri=uri), number, uri)
            _approved_print_options(attributes)
            if attributes.get("media") != "iso_a4_210x297mm":
                raise RuntimeError("CUPS did not retain the exact approved media keyword")

    def _delivery(self, job, deadline):
        number = self._job(job)
        if self._queue_printer is None or self._sink_document is None:
            raise RuntimeError("delivery has no fresh queue baseline and received document")
        source_uri = "ipp://localhost/printers/" + QUEUE
        source = _exact_print_job(self._probe("jobs", deadline, uri=source_uri), number, source_uri)
        sink = _exact_print_job(self._probe("jobs", deadline, uri=ADDRESS),
                               self._sink_document["job"], self._device_uri)
        for value in (source, sink):
            _approved_print_options(value)
            if value["job-state"] in {7, 8}:
                raise RuntimeError("the real print pipeline ended unsuccessfully")
        queue = self._probe("printer", deadline, uri=source_uri)
        receiver = self._probe("printer", deadline, uri=ADDRESS)
        if (queue.get("printer-uuid") != self._queue_printer["printer-uuid"]
                or queue.get("device-uri") != self._device_uri
                or receiver.get("printer-uuid") != self._sink_printer["printer-uuid"]):
            raise StaleObservation("the accepted job's actual queue or receiver was replaced")
        return dict(scheduler=source, receiver=sink)

    def complete_delivery(self, job, *, deadline):
        with operation_scope(deadline, guest=self._guest):
            number = self._job(job)
            if job not in self._gtk_documents:
                raise RuntimeError("delivery has no proved original GTK fixture document")
            if self._sink_release_issued:
                raise StaleObservation("the receiver completion decision was already issued")
            content_evidence = None
            def document():
                nonlocal content_evidence
                records = self._probe("documents", deadline)
                if not records:
                    return None
                if len(records) != 1:
                    raise RuntimeError("the receiver delivered more than one document")
                value = records[0]
                if (not printing_probe.valid_callback(value, self._allocation, reaped=True)
                        or not printing_probe.same_json(value["parent"], self._sink_birth)
                        or value.get("reaped") is not False):
                    raise StaleObservation("the complete PDF has no live callback owned by this printer")
                self._sink_document = value
                # Preserve this authenticated, already-read callback before
                # any semantic rejection; optional later guest probes may fail.
                self._cached_diagnostics()
                evidence = value.get("document", {})
                try:
                    if (value["options"].get("CONTENT_TYPE") != "application/pdf"
                            or value["options"].get("IPP_COPIES") != "2"):
                        raise RuntimeError("the receiver lost the approved PDF format or two copies")
                    rasters = self._probe("receiver_rasters", deadline, path=value["path"], expected=evidence)
                    if not printing_probe.valid_receiver_rasters(rasters, evidence):
                        raise RuntimeError("the receiver has no uniform fixed-shape and copy raster proof")
                    exact_colour = test_capabilities.vm_check("receiver-exact-colour", rasters, evidence)
                    content = {key: rasters[key] for key in ("document", "page_kinds")}
                    page_sequence = test_capabilities.vm_check("receiver-page-sequence", content, evidence)
                    content_evidence = dict(rasters,
                        receiver_exact_colour="passed" if exact_colour else "unsupported",
                        receiver_page_sequence="passed" if page_sequence else "unsupported")
                    atomic_file.write_text(self._guest.work / "printing-receiver-content.json", json.dumps(content_evidence), encoding="utf-8")
                except Exception as rejected:
                    failure = RuntimeError("the receiver did not consume the complete one-page PDF and two copies")
                    failure.add_note("fixed document proof: " + type(rejected).__name__ + ": " + str(rejected)[:4096])
                    try:
                        self._retain_receiver_pdf(value)
                    except Exception as capture:
                        failure.add_note("receiver PDF evidence unavailable: " + type(capture).__name__
                                         + ": " + str(capture)[:4096])
                    raise failure from rejected
                return value
            received = _printing_await(deadline, "the real receiver's held complete PDF callback", document)
            held = self._delivery(job, deadline)
            if held["receiver"]["job-state"] != 5:
                raise RuntimeError("the receiver completed before its explicit document release")
            target = "job-uri uri " + held["receiver"]["job-uri"]
            def linked():
                trace = self._probe("trace", deadline, privileged=True, job=number, sink_job=received["job"])
                if target in trace["scheduler"]:
                    return trace
                if any(line.startswith("job-uri uri ") for line in trace["scheduler"]):
                    raise RuntimeError("CUPS identified another receiver job for this scheduler job")
                return None
            # Retain the causal mapping while the real callback is still held;
            # later observation traffic must not depend on an old log rotation.
            accepted_trace = _printing_await(deadline, "CUPS identifying the exact receiver job", linked)
            self._sink_release_issued = True
            self._probe("release", deadline, job=received["job"], outcome="success")

            def completed():
                result = self._delivery(job, deadline)
                if result["scheduler"]["job-state"] != 9 or result["receiver"]["job-state"] != 9:
                    return None
                identity_fields = ("job-id", "job-uri", "job-uuid", "job-printer-uri")
                if any(not printing_probe.same_json({key: result[side].get(key) for key in identity_fields},
                       {key: held[side].get(key) for key in identity_fields})
                       for side in ("scheduler", "receiver")):
                    raise StaleObservation("a completed print job changed its accepted identity")
                records = self._probe("documents", deadline)
                if (len(records) != 1
                        or not printing_probe.valid_callback(records[0], self._allocation, reaped=True)
                        or not printing_probe.same_json(
                            {key: value for key, value in records[0].items() if key != "reaped"},
                            {key: value for key, value in received.items() if key != "reaped"})):
                    raise RuntimeError("the receiver changed its completed document identity")
                if records[0].get("reaped") is not True:
                    return None
                if not printing_probe.same_json(self._probe("pdf", deadline, path=received["path"]),
                                                received["document"]):
                    raise RuntimeError("the completed receiver PDF differs from its actual callback document")
                trace = self._probe("trace", deadline, privileged=True, job=number, sink_job=received["job"])
                if result["receiver"]["job-uri"] != held["receiver"]["job-uri"]:
                    raise StaleObservation("the completed receiver job changed its accepted object")
                if ("Job completed." not in trace["scheduler"]
                        or not any(f"[Job {received['job']}] Processing time was " in line
                                   for line in trace["receiver"])):
                    return None
                return dict(result, document=records[0], gtk=self._client(job.client).source.last,
                            queue_uuid=self._queue_printer["printer-uuid"],
                            receiver_uuid=self._sink_printer["printer-uuid"],
                            advertised_uri=self._advertised_uri, advertised_address=self._advertised_address,
                            queue_device_uri=self._device_uri, scheduler_to_receiver=target,
                            receiver_callback_reaped=True, receiver_content=content_evidence,
                            accepted_trace=accepted_trace, completed_trace=trace)
            result = _printing_await(deadline, "both exact print jobs and the receiver callback completing", completed)
            self._completed[job] = result
            atomic_file.write_text(self._guest.work / "printing-completed-delivery.json",
                json.dumps(result, indent=2), encoding="utf-8")

    def _retain_receiver_pdf(self, callback):
        # The original callback is still held under this exact printer. Copy
        # only its bounded document and require the already admitted digest;
        # a later file or partial read cannot become the consumed artifact.
        encoded = self._guest.ssh("sudo head -c " + str(printing_probe.MAX_DOCUMENT + 1)
            + " -- " + shlex.quote(callback["path"]) + " | base64 -w0").stdout
        data = base64.b64decode(encoded, validate=True)
        import hashlib
        evidence = callback["document"]
        if len(data) != evidence["bytes"] or hashlib.sha256(data).hexdigest() != evidence["sha256"]:
            raise RuntimeError("the receiver PDF changed after its authenticated callback")
        atomic_file.write_bytes(self._guest.work / "printing-receiver.pdf", data)

    def assert_gtk_document(self, job, *, deadline):
        with operation_scope(deadline, guest=self._guest):
            number = self._job(job)
            if job.client.request is not PrintRequest.GTK:
                raise TypeError("the toolkit document oracle requires its actual GTK job")
            path = f"/var/spool/cups/d{number:05d}-001"
            evidence = self._probe("pdf", deadline, privileged=True, path=path)
            actual = self._client(job.client).source.read(deadline).get("document")
            if (not printing_probe.valid_document(evidence) or evidence["pages"] != 1
                    or not printing_probe.same_json(actual, {key: evidence[key] for key in ("bytes", "sha256")})):
                raise RuntimeError("CUPS did not retain this GTK call's exact complete one-page PDF")
            encoded = self._guest.ssh("sudo head -c 2097153 " + path + " | base64 -w0").stdout
            data = base64.b64decode(encoded, validate=True)
            import hashlib
            if len(data) != evidence["bytes"] or hashlib.sha256(data).hexdigest() != evidence["sha256"]:
                raise RuntimeError("the retained GTK spool artifact changed after verification")
            atomic_file.write_bytes(self._guest.work / "printing-gtk.pdf", data)
            atomic_file.write_text(self._guest.work / "printing-gtk-document.json", json.dumps(evidence), encoding="utf-8")
            content = self._probe("fixture_pdf", deadline, privileged=True, path=path,
                                  expected=evidence, source=True)
            if not printing_probe.valid_fixture_proof(content, evidence, source=True):
                raise RuntimeError("GTK's exact document does not contain the single fixture drawing")
            self._gtk_documents[job] = evidence
            atomic_file.write_text(self._guest.work / "printing-gtk-content.json", json.dumps(content), encoding="utf-8")

    def assert_only_job(self, job, *, deadline):
        with operation_scope(deadline, guest=self._guest):
            self._job(job)
            if job not in self._completed:
                raise RuntimeError("exactly-once printing has no completed scheduler and receiver evidence")
            result = self._delivery(job, deadline)
            stable = ("job-id", "job-uri", "job-uuid", "job-printer-uri", "job-state",
                      "copies", "media", "media-col", "sides")
            if any(not printing_probe.same_json({key: result[side].get(key) for key in stable},
                   {key: self._completed[job][side].get(key) for key in stable})
                   for side in ("scheduler", "receiver")):
                raise RuntimeError("the final print identity, options or result changed after completed delivery")
            records = self._probe("documents", deadline)
            if len(records) != 1 or not printing_probe.same_json(records[0], self._completed[job]["document"]):
                raise RuntimeError("a receiver document was replaced or delivered again")

    def assert_painted(self, window, *, deadline):
        with operation_scope(deadline, guest=self._guest):
            self._window(window, deadline)
            frame = settle_frame(self._guest, "printing-printers-page", lambda image:
                ppm_color_count(image, PLAIN_BUTTON_FACE, tolerance=2) > 8000,
                interval=0.25, deadline_seconds=deadline.remaining)
            if ppm_color_count(frame, PLAIN_BUTTON_FACE, tolerance=2) <= 8000:
                raise RuntimeError("the Printers page's reported controls were not painted")

    def _await_child_wait(self, allocation, deadline):
        def completion():
            reply = self._guest.ssh("head -c 65537 -- "
                + shlex.quote(allocation.path + ".completion"), check=False)
            if reply.returncode != 0:
                return None
            if len(reply.stdout.encode()) > 65536:
                raise ValueError("the Printing child exit receipt exceeded its bound")
            receipt = json.loads(reply.stdout)
            owner = allocation.owner.process_owner
            if (owner is None or type(receipt) is not dict
                    or not printing_probe.same_json(
                        {key: receipt.get(key) for key in asdict(owner)}, asdict(owner))
                    or receipt.get("reaped") is not True
                    or type(receipt.get("status")) is not int or not 0 <= receipt["status"] <= 255):
                raise StaleObservation("the Printing exit receipt names another child or parent")
            return receipt
        return _printing_await(deadline, "the owning shell reaping its completed Printing caller", completion)

    def finish_callers(self, terminal, *, deadline):
        """A final public response does not imply that its real process exited."""
        with operation_scope(deadline, guest=self._guest):
            instance = self._window(terminal, deadline)
            if instance.application != "seedterm":
                raise TypeError("Printing callers belong to their allocated terminal")
            for client, allocation in self._clients.items():
                if client.terminal != terminal:
                    continue
                value = allocation.source.read(deadline)
                if value is None or not allocation.source.retired:
                    raise RuntimeError("the owned Printing caller has not published its final result")
                receipt = self._await_child_wait(allocation, deadline)
                if receipt["status"] != 0:
                    raise RuntimeError("the accepted Printing caller exited unsuccessfully: "
                                       + str(receipt["status"]))
                _printing_await(deadline, "the completed Printing caller actually exiting", lambda:
                    True if allocation.owner.exited(deadline) else None)
                if allocation.terminal_finish_attempted:
                    raise StaleObservation("the Printing caller already consumed its terminal result attempt")
                allocation.terminal_finish_attempted = True
                result = allocation.terminal_submission.finish(deadline=deadline)
                allocation.terminal_result = result
                if result.completion.status != 0:
                    raise RuntimeError("the Printing terminal command did not complete normally")
                allocation.owner.terminate(deadline)

    def _cached_diagnostics(self):
        records = {client.request.value: {
            "available": allocation.source.last is not None,
            "last_observed": allocation.source.last,
            "admitted_owner": (asdict(allocation.owner.process_owner)
                               if allocation.owner.process_owner is not None else None),
            "retired": allocation.owner.retired,
        } for client, allocation in self._clients.items()}
        try:
            atomic_file.write_text(self._guest.work / "printing-observed-requests.json",
                json.dumps(records, indent=2), encoding="utf-8")
            # The callback codec already bounded these fields. Retain the
            # exact predicate operands and original receiver identities only.
            receiver = self._sink_document
            evidence = {"available": receiver is not None}
            if receiver is not None:
                evidence["callback"] = {key: receiver[key] for key in
                    ("allocation", "job", "birth", "parent", "path", "document", "reaped")}
                evidence["callback"]["options"] = {key: receiver["options"].get(key)
                    for key in ("CONTENT_TYPE", "IPP_COPIES")}
            atomic_file.write_text(self._guest.work / "printing-observed-receiver.json",
                json.dumps(evidence, indent=2), encoding="utf-8")
            atomic_file.write_text(self._guest.work / "printing-observer-retirement.json", json.dumps([
                {"retired": owner.retired, "retirement": owner.retirement}
                for owner in self._probe_owners], indent=2), encoding="utf-8")
        except OSError:
            # This optional local copy cannot turn resource cleanup into failure.
            pass

    def capture_failure(self, error, *, deadline):
        self._cached_diagnostics()
        self._observer.observation.check()
        diagnostics = {"failure": {"type": type(error).__name__, "detail": str(error)[:4096]}}
        # What the desktop showed and reported at the failure, ahead of the
        # guest commands: a frame, then the shell's and providers' inventory
        # reduced to the facts a dialog or control oracle reads.
        for name, observe in (("frame", lambda: self._capture_frame(deadline)),
                              ("ui", lambda: self._capture_inventory(deadline))):
            if deadline.expired:
                diagnostics[name] = {"available": False, "reason": "failure-capture deadline exhausted"}
                continue
            try:
                diagnostics[name] = {"available": True, "file": observe()}
            except Exception as diagnostic_error:
                diagnostics[name] = {"available": False, "reason": str(diagnostic_error)[:4096]}
        commands = {name: dict(kind=name) for name in ("services", "queues", "sink-log", "sink")}
        if self._sink_document is not None and len(self._gtk_documents) == 1:
            # A rejected PDF must retain the filter chain too. The successful
            # delivery trace is reached only after the content oracle passes.
            job = next(iter(self._gtk_documents))
            commands = {"pipeline": dict(kind="pipeline", job=job.number), **commands}
        for client, allocation in self._clients.items():
            for suffix in ("", ".log"):
                commands[client.request.value + (".json" if not suffix else suffix)] = dict(
                    kind="client", path=allocation.path + suffix)
        # Optional observations share the original failure deadline and owned
        # process scope too; no timeout subprocess survives a lost SSH reply.
        commands["discovery"] = dict(kind="discovery")
        commands["devices"] = dict(kind="devices")
        try:
            for name, fields in commands.items():
                if deadline.expired:
                    diagnostics[name] = {"available": False, "reason": "failure-capture deadline exhausted"}
                    continue
                try:
                    with operation_scope(deadline, guest=self._guest):
                        result = self._probe("diagnostic", deadline, privileged=True, **fields)
                    diagnostics[name] = dict(available=True, **result)
                except Exception as diagnostic_error:
                    diagnostics[name] = {"available": False, "reason": str(diagnostic_error)[:4096]}
        finally:
            atomic_file.write_text(self._guest.work / "printing-diagnostics.json",
                json.dumps(diagnostics, indent=2), encoding="utf-8")

    def _capture_frame(self, deadline):
        settle_frame(self._guest, "printing-failure-before-cleanup", lambda _: True,
                     deadline_seconds=min(2.0, deadline.remaining))
        return "printing-failure-before-cleanup-0.ppm"

    def _capture_inventory(self, deadline):
        return capture_ui_inventory_summary(
            self._guest, "printing-failure-ui.json", deadline,
            node_fields=("role", "label", "parent", "control_id", "value", "interaction"),
            within_seconds=min(3.0, deadline.remaining),
        )

    def closed_window(self, window, *, deadline):
        self._close_owned_window(
            window, deadline,
            still_mapped_message="the owned Printing window is still mapped",
            check_window=lambda w, d: self._window(w, d, live=False),
        )

    @staticmethod
    def _retirement_failures(failures, stage):
        raise_cleanup_failures(
            failures,
            summary="Printing fixture " + stage + " encountered failures",
            note_format=lambda failure: str(failure) + ": " + "; ".join(getattr(failure, "__notes__", ())),
        )

    def _cleanup_shares(self, actions, deadline, failures, *, reserve=0):
        """A stalled scope cannot consume another owner's cancellation share."""
        run_cleanup_steps(
            actions, deadline, failures, reserve=reserve, guest=self._guest,
            label_note=lambda label, _err: label + " did not complete within its reserved cleanup share",
            check_label=True,
        )

    def _retire_client(self, allocation, deadline):
        pending = allocation.terminal_submission is not None and not allocation.terminal_finish_attempted
        if allocation.owner.retired is not True:
            bound = deadline.cap(deadline.remaining / 2, dilate=False) if pending else deadline
            allocation.owner.terminate(bound)
        if allocation.owner.retired is not True:
            raise RuntimeError("the original Printing child has no retirement proof")
        if pending:
            # A pidfd exit alone can still name a zombie. The existing exact
            # parent wait receipt proves the original child was actually reaped.
            self._await_child_wait(allocation, deadline)
            allocation.terminal_finish_attempted = True
            allocation.terminal_result = allocation.terminal_submission.retire(deadline=deadline)

    def retire_dependents(self, *, deadline):
        """Release held children before the runner retires their native parents."""
        if self._dependents_retired:
            return
        self._retired = True
        failures = []
        try:
            with operation_scope(deadline, guest=self._guest):
                actions = [("Printing observer retirement", lambda bound, owner=owner: owner.retire(deadline=bound))
                           for owner in self._probe_owners if owner.retired is not True]
                actions.extend(("Printing caller retirement", lambda bound, allocation=allocation:
                                self._retire_client(allocation, bound))
                               for allocation in self._clients.values() if allocation.owner.retired is not True
                               or allocation.terminal_submission is not None
                               and not allocation.terminal_finish_attempted)
                self._cleanup_shares(actions, deadline, failures)
        finally:
            self._dependents_retired = True
            self._cached_diagnostics()
        self._retirement_failures(failures, "dependent retirement")

    def _stop_sink(self, deadline):
        if self._sink_owner is None:
            return
        self._sink_owner.retire(deadline=deadline)
        if self._sink_owner.retired is not True or self._sink_owner.retirement is None:
            raise RuntimeError("the owned IPP process scope has no completed retirement")
        atomic_file.write_text(self._guest.work / "printing-sink-retired.json",
            json.dumps(self._sink_owner.retirement, indent=2), encoding="utf-8")

    def restore_resources(self, *, deadline):
        """
        Restore configuration after writers end and remove independent assets within the runner's
        30s cleanup budget (<=10s dependents, 10s native retirement, remainder here).
        No optional remote diagnosis may consume this mandatory cleanup budget.
        """
        if self._restoration_attempted:
            return
        self._retired = True
        failures = []
        try:
            with operation_scope(deadline, guest=self._guest):
                # Retained scope authority survives a stale desktop business
                # observation. Unscoped controller/configuration effects do not.
                actions = [("Printing observer retirement", lambda bound, owner=owner: owner.retire(deadline=bound))
                           for owner in self._probe_owners if owner.retired is not True]
                if self._sink_owner is not None:
                    actions.append(("Printing sink retirement", self._stop_sink))
                # Keep a share for configuration/rule restoration even when an
                # unresolved observer or sink consumes its entire own share.
                self._cleanup_shares(actions, deadline, failures, reserve=1 if self._prepared else 0)
                current_epoch = False
                try:
                    self._observer.observation.check()
                    current_epoch = True
                except Exception as error:
                    failures.append(error)
                # Includes a dispatched launch that failed before this backend
                # could retain its first mapped window or business observation.
                try:
                    self._bridge.require_native_retired()
                except Exception as error:
                    failures.append(error)
                for window in self._owned_windows:
                    try:
                        self._bridge.require_native_ended(window.instance)
                    except Exception as error:
                        failures.append(error)
                # An unproven writer may recreate queues or settings. Refuse
                # those writes, while still retiring independent fixture assets.
                if self._prepared and current_epoch:
                    commands = []
                    if not failures:
                        commands.extend(["sudo systemctl start " + shlex.join(self._recipe.printing.restore_services), REMOVE_QUEUE])
                    # These allocation-specific resources cannot be rewritten
                    # by the Printers page. Their cleanup is safe independently.
                    commands.append("sudo rm -f -- " + shlex.quote(self._policy))
                    self._cleanup_shares([
                        ("Printing configuration restoration", lambda _bound, command=command: self._guest.ssh(command))
                        for command in commands], deadline, failures)
        finally:
            self._restoration_attempted = True
            self._cached_diagnostics()
        self._retirement_failures(failures, "resource restoration")
