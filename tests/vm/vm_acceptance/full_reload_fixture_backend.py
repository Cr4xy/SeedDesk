"""Runner-only owner of reload-VT candidates, process IDs, and the retained screencast client
(closed on an independent bounded budget). Starts/stops no session (owned by the full-mode graph)
and bounds every wait by the caller's deadline, never a literal span.
"""
from __future__ import annotations

from . import account_locations as locations

from dataclasses import dataclass
import json
import re
import shlex
import uuid

from .application_operations import ProcessIdentity, new_journal_lines
from .configuration import HOST_DESKTOP_VT
from .core import require
from .fixture_backend import (
    GuestFixtureBackend, await_value, capture_failure_diagnostics, raise_cleanup_failures
)
from .full_reload_fixtures import RejectTarget, ReloadPhase, ReloadVtSession
from .journal import journal_record, journal_snapshot
from .launch import generation_application_arguments
from .operation import StaleObservation, operation_scope, suspend_operation
from .portal_stream import OwnedPortalClient, OwnedScreencast, StreamIdentity
from .portals import (
    arm_screencast_marker, await_screencast_marker, begin_approved_screencast,
    close_portal_session, process_bus_address, retain_media_diagnostics,
)
from .visual import settle_frame
from .ui_outcomes import WindowRef
from .configuration import copy_installed_executable
import atomic_file


ARTIFACT_DESKTOP = locations.resolve("DESKTOP_WORKER_PATH")
CANONICAL_ID = re.compile(r"[0-9a-f]{64}")


def fresh_events(before, after, names):
    """Read only complete producer records absent from the synchronized fence."""
    events = []
    for line in new_journal_lines(before, after).splitlines():
        if not any(name in line for name in names):
            continue
        record = journal_record(line)
        fields = record.get("fields") if record is not None else None
        if not isinstance(fields, dict) or not isinstance(fields.get("event"), str):
            raise RuntimeError("the reload-VT journal contains malformed outcome evidence")
        if fields["event"] in names:
            events.append(fields)
    return events


@dataclass(frozen=True)
class ReloadJournal:
    before: str
    candidate: str
    worker: ProcessIdentity
    phase: ReloadPhase

    def outcome(self, log):
        """Match the broker's completed canonical-reload transaction for the old worker and
        candidate, not keyboard transport chord-edge acknowledgment.
        """
        result = None
        for fields in fresh_events(self.before, log,
                                   {"desktop_generation_activated", "desktop_reload_failed"}):
            if fields.get("target") != "Canonical":
                continue
            if fields["event"] == "desktop_reload_failed":
                if type(fields.get("active_pid")) is int and fields["active_pid"] == self.worker.pid:
                    reason = fields.get("error")
                    if not isinstance(reason, str) or not reason:
                        raise RuntimeError("the failed reload has no completed failure reason")
                    return "rejected", reason[:240]
                continue
            if (fields.get("initial") is not False
                    or fields.get("candidate_id") != self.candidate
                    or type(fields.get("old_pid")) is not int
                    or fields.get("old_pid") != self.worker.pid):
                continue
            new_pid = fields.get("new_pid")
            token = fields.get("activation_token")
            if (type(new_pid) is not int or new_pid <= 0
                    or not isinstance(token, str)):
                raise RuntimeError("the activated reload has an incomplete worker or token")
            try:
                valid_token = str(uuid.UUID(token)) == token
            except ValueError:
                valid_token = False
            if not valid_token:
                raise RuntimeError("the activated reload has an invalid activation token")
            app_only = self.phase is ReloadPhase.APP
            if (fields.get("repository_only", False) is not app_only
                    or (new_pid == self.worker.pid) is not app_only):
                raise RuntimeError("the reload committed the wrong worker replacement policy")
            if result is not None:
                raise RuntimeError("the physical reload has multiple matching activations")
            result = ("activated", fields)
        return result


@dataclass(frozen=True)
class VtJournal:
    before: str
    require_quiesced: bool

    def evidence(self, log):
        events = fresh_events(self.before, log,
                              {"session_paused", "session_activated",
                               "vt_switch_render_quiesced", "render_failed"})
        if any(event["event"] == "render_failed" for event in events):
            raise RuntimeError("the current VT round trip reported a fatal render failure")
        pause = next((i for i, event in enumerate(events)
                      if event["event"] == "session_paused"), None)
        resumed = pause is not None and any(
            event["event"] == "session_activated" and event.get("initial") is False
            for event in events[pause + 1:])
        quiesced = pause is not None and any(event["event"] == "vt_switch_render_quiesced"
                      and type(event.get("to")) is int and event["to"] == HOST_DESKTOP_VT
                      and type(event.get("epoch")) is int and event["epoch"] > 0
                      for event in events[:pause])
        return pause is not None, resumed, quiesced

    def paused(self, log):
        return self.evidence(log)[0]

    def resumed(self, log):
        paused, resumed, quiesced = self.evidence(log)
        return paused and resumed and (quiesced or not self.require_quiesced)

# Read the broker identity through the installed controller's verified host
# layout, which authenticates the exact account peer before sending the query.
BROKER_IDENTITY_QUERY = "/opt/seeddesk/seeddeskctl broker-identity"


class GuestReloadVtFixtures(GuestFixtureBackend):

    def __init__(self, guest, bridge, observations):
        self._init_backend(guest, bridge, observations)
        self._session = None
        # Captured before the first reload.
        self._broker_pid = None
        self._desktop_pid = None      # the current generation worker
        self._terminal_pid = None
        self._broker = self._desktop = self._terminal = None
        self._terminal_window = self._terminal_shell = None
        self._artifact_worker = None
        self._canonical_candidate_id = None
        self._preview_candidate_id = None
        self._preview_token = None
        self._preview_build_id = None
        self._remote_client = None
        self._remote_owner = None
        self._portal_client = None
        self._stream_owner = None
        self._stream_identity = None
        self._stream_marker = None
        self._stream_marker_printed = False
        # The drawn pointer hotspot and its search area, checked again after resume.
        self._active_pointer = None
        self._vt_journal = None
        self._vt_completion = None
        self._vt_incomplete = False
        self._login_scope = self._login_session = None
        self._input_identity = None


    def prepare(self, terminal, *, deadline):
        self._token.check()
        if self._session is not None or self._retired:
            raise RuntimeError("the reload-VT fixture is already allocated or retired")
        allocation = uuid.uuid4().hex
        with operation_scope(deadline, guest=self._guest):
            if type(terminal) is not WindowRef or terminal.instance.application != "seedterm":
                raise TypeError("reload continuity requires the original full-chain SeedTerm window")
            terminal.instance.check(self._guest)
            self._terminal_window = terminal
            self._terminal = terminal.instance.client_process
            if self._terminal is None or terminal.instance.process is None:
                raise RuntimeError("the borrowed terminal has no exact launch/client process births")
            self._terminal_shell = self._bridge.terminal_custody_record(terminal).receipt.shell
            self.require_terminal()
            broker_pid = int(self._guest.ssh(
                "/opt/seeddesk/account-session show -p MainPID --value").stdout.strip())
            self._broker_pid = broker_pid
            self._broker = self._process(broker_pid)
            self._artifact_worker = self._worker_command(ARTIFACT_DESKTOP, exact=True)
            self._desktop = self._worker_process(self._artifact_worker)
            if self._desktop is None:
                raise RuntimeError("the original installed desktop worker is absent")
            self._desktop_pid = self._desktop.pid
            self._terminal_pid = self._terminal.pid
            self._login_scope = self._guest.ssh(locations.expand("sudo cat @LOGIN_SESSION_PATH@")).stdout.strip()
            match = re.fullmatch(r"session-([A-Za-z0-9_-]+)\.scope", self._login_scope.rsplit("/", 1)[-1])
            if match is None:
                raise RuntimeError("the original broker has no exact logind session scope")
            self._login_session = match[1]
            self.require_original_broker()
            self._input_identity = self._guest.input_state_follower.relative_identity()
            self.input_identity()
        self._session = ReloadVtSession(allocation)
        return self._session

    def require_session(self, session):
        self._require_session_of(
            session, ReloadVtSession, "this reload-VT session is not the live fixture allocation"
        )

    def _worker_command(self, exe, *, exact):
        match = ('test "$(sudo readlink /proc/$pid/exe)" = ' + exe + " && echo $pid; "
                 if exact else
                 'exe=$(sudo readlink /proc/$pid/exe); '
                 'case "$exe" in ' + exe + ") echo $pid;; esac; ")
        broker = self._broker_pid
        return (f"for pid in $(cat /proc/{broker}/task/{broker}/children); do "
                + match + "done; true")

    def _process(self, pid):
        program = ("from pathlib import Path; "
                   f"fields=Path('/proc/{pid}/stat').read_text().rsplit(')',1)[1].split(); "
                   "assert fields[0] not in ('Z','X','x'); print(fields[19])")
        birth = self._guest.ssh("python3 -c " + shlex.quote(program)).stdout.strip()
        process = ProcessIdentity(pid, int(birth))
        process.require_current(self._guest)
        return process

    def _worker_process(self, command):
        pids = self._guest.ssh(command).stdout.split()
        if not pids:
            return None
        if len(pids) != 1 or not pids[0].isdecimal():
            raise RuntimeError("the requested candidate has ambiguous worker ownership")
        process = self._process(int(pids[0]))
        with process.checked(self._guest):
            if self._guest.ssh(command).stdout.split() != pids:
                raise RuntimeError("the worker left its exact broker child/executable identity")
        return process

    def require_original_broker(self):
        self._token.check()
        if self._broker is None:
            raise RuntimeError("the reload fixture has no original broker birth")
        with self._broker.checked(self._guest):
            current = self._guest.ssh(
                "/opt/seeddesk/account-session show -p MainPID --value").stdout.strip()
            require(current == str(self._broker.pid),
                    "the original compositor did not survive this reload or VT transition",
                    "preserve the installed broker and its exact process birth",
                    "systemctl status seeddesk-login@seedtest.service")
            require(self._guest.ssh("/opt/seeddesk/account-session active",
                                    check=False).returncode == 0,
                    "the original compositor service is no longer active",
                    "keep the stable service active throughout reload and VT recovery",
                    "systemctl status seeddesk-login@seedtest.service")
            if self._login_scope is not None and self._guest.ssh(
                    locations.expand("sudo cat @LOGIN_SESSION_PATH@")).stdout.strip() != self._login_scope:
                raise RuntimeError("the original broker's logind session scope changed")

    def require_terminal(self):
        terminal = self._terminal_window
        if terminal is None or self._terminal_shell is None:
            raise RuntimeError("reload continuity has no retained full-chain terminal")
        terminal.instance.check(self._guest)
        terminal.instance.process.require_current(self._guest)
        terminal.instance.client_process.require_current(self._guest)
        record = self._bridge.terminal_custody_record(terminal)
        if record.receipt.shell != self._terminal_shell:
            raise RuntimeError("the original terminal's interactive shell was replaced")
        ProcessIdentity(self._terminal_shell.pid, self._terminal_shell.start_ticks).require_current(self._guest)

    def submit_terminal_marker(self, *, deadline):
        self.require_terminal()
        path = "/home/seedtest/.reload-marker-" + uuid.uuid4().hex
        command = ": > " + shlex.quote(path)
        if self._portal_client is not None:
            if self._stream_marker is not None:
                raise RuntimeError("the previous capture marker has not completed")
            marker = arm_screencast_marker(self._guest, self._portal_client, deadline=deadline)
            if marker.identity != self._stream_identity:
                raise RuntimeError("the capture marker belongs to a replacement stream")
            command = marker.terminal_command() + " && " + command
            # Preserve this exact arm on an uncertain terminal submission; a
            # retry must never print a second marker to hide the first result.
            self._stream_marker = marker
        self._bridge.submit_terminal(self._terminal_window, command, path, deadline=deadline)
        self.require_terminal()
        self._stream_marker_printed = self._stream_marker is not None

    def terminal_bus(self):
        self.require_terminal()
        with self._terminal.checked(self._guest):
            address = process_bus_address(self._guest, self._terminal.pid)
        self.require_terminal()
        return address

    def begin_reload(self, phase):
        self.require_original_broker()
        self._desktop.require_current(self._guest)
        self.require_terminal()
        selected = self._guest.ssh(locations.expand("cat @CANONICAL_GENERATION_PATH@")).stdout.strip()
        if selected != self._canonical_candidate_id:
            raise RuntimeError("the physical reload no longer names the staged canonical candidate")
        before = journal_snapshot(self._guest)
        self.require_original_broker()
        return ReloadJournal(before, selected, self._desktop, phase)

    def begin_vt(self, *, require_quiesced):
        self.require_original_broker()
        self.require_terminal()
        self.input_identity()
        journal = VtJournal(journal_snapshot(self._guest), require_quiesced)
        self._vt_journal = journal
        self._vt_completion = None
        self._vt_incomplete = True
        return journal

    def input_identity(self):
        if self._input_identity is None:
            raise RuntimeError("the reload fixture has no original evdev observer identity")
        self._guest.input_state_follower.require_relative_identity(self._input_identity)
        ProcessIdentity(self._input_identity.pid, self._input_identity.start_ticks).require_current(self._guest)
        return self._input_identity

    def logind_session(self):
        self.require_original_broker()
        if self._login_session is None:
            raise RuntimeError("the original logind session was not retained")
        return self._login_session

    def complete_vt(self, journal):
        if journal is not self._vt_journal:
            raise StaleObservation("the VT outcome belongs to another departure")
        self.require_original_broker()
        self.require_terminal()
        self.input_identity()
        # Fence after the actual resumed cursor outcome too. Historical render
        # errors cannot fail this trip, and a new error cannot be overwritten
        # by a later successful activation record.
        log = journal_snapshot(self._guest)
        if not journal.resumed(log):
            raise RuntimeError("the current VT round trip has no completed lifecycle")
        self._vt_completion = log
        self._vt_incomplete = False

    def _await(self, deadline, label, sample):
        """Read again on a deadline; this loop never dispatches a physical action."""
        return await_value(deadline, label, sample, interval=0.25, cap_interval=True)


    def stage_app_candidate(self, session, *, deadline):
        self.require_session(session)
        with operation_scope(deadline, guest=self._guest):
            # An app-only candidate has genuinely different app bytes while every
            # shell/core artifact stays exact. Appending data keeps this ELF
            # runnable, and the identity stamped inside it still names its build.
            self._guest.ssh(
                copy_installed_executable("/opt/seeddesk/seeddesk-app-calculator",
                                          "/var/tmp/seeddesk-app-calculator-update") + "; "
                "printf seeddesk-app-update >> /var/tmp/seeddesk-app-calculator-update")  # atomic-write: exempt staged by a later ssh command, after this one returned
            updated = generation_application_arguments(
                "/opt/seeddesk/seeddesk-desktop", self._guest.application_ids,
                {"app-calculator": "/var/tmp/seeddesk-app-calculator-update"})
            self._guest.ssh(
                "/opt/seeddesk/seeddeskctl stage --desktop /opt/seeddesk/seeddesk-desktop "
                "--renderer /opt/seeddesk/seeddesk-renderer " + updated)
            candidate = self._guest.ssh(locations.expand("cat @CANONICAL_GENERATION_PATH@")).stdout.strip()
            require(
                CANONICAL_ID.fullmatch(candidate) is not None,
                "canonical staging did not publish an exact content-addressed candidate ID",
                "inspect the immutable generation catalog publication",
                locations.expand("cat @CANONICAL_GENERATION_PATH@"))
            self._canonical_candidate_id = candidate

    def require_app_only_reload(self, session, *, deadline):
        self.require_session(session)
        with operation_scope(deadline, guest=self._guest):
            self.require_original_broker()
            self._desktop.require_current(self._guest)
            new_desktop = int(self._guest.ssh(self._artifact_worker).stdout.strip())
            require(
                new_desktop == self._desktop_pid,
                "an app-only activation replaced the desktop generation process",
                "swap the repository app registry and catalog through the standing desktop worker",
                f"cat /proc/{self._broker_pid}/task/{self._broker_pid}/children")
            self.require_terminal()


    def begin_remote_input(self, uid, bus, *, lifetime_seconds, deadline):
        self._token.check()
        if self._remote_owner is not None:
            raise RuntimeError("the VT probe already owns a remote input client")
        self._remote_owner = OwnedPortalClient(self._guest, self._terminal_window, uid)
        self._remote_client = self._remote_owner.start(self._bridge, bus,
            ("remote-input", "--seconds", str(lifetime_seconds)), deadline=deadline)
        self._remote_until(deadline, lambda state: state.get("phase") == "picker",
                           "the fresh remote consent surface")

    def _remote_until(self, deadline, accepts, description):
        def sample():
            publication = self._remote_owner.owner.read_publication(self._remote_client["state"], deadline)
            value = next((record for record in reversed(publication.records) if record is not None), {})
            if value.get("phase") == "failed":
                raise RuntimeError("the original remote input client failed: " + str(value.get("error", "")))
            if accepts(value):
                return value
            if publication.ended:
                raise RuntimeError("the original remote input client ended before " + description)
            return None
        return self._await(deadline, description, sample)

    def remote_input_authorized(self, *, deadline):
        self._token.check()
        value = self._remote_until(deadline, lambda state: state.get("phase") == "authorized",
                                   "the consented EIS endpoint")
        self._remote_session = value["session"]

    def remote_input_closed(self, *, after_return, deadline):
        self._token.check()
        client = self._remote_client
        if client is None:
            raise RuntimeError("the VT probe has no original remote endpoint")
        if after_return:
            self._guest.ssh("touch " + shlex.quote(client["state"] + ".verify"))
        self._remote_until(deadline,
            lambda state: state.get("phase") == "closed"
                and state.get("session") == self._remote_session
                and state.get("endpoint_closed") is True
                and (not after_return or state.get("verified_after_return") is True),
            "EIS EOF and matching Session.Closed" if not after_return else "the revoked endpoint staying closed after return")
        if after_return:
            self._guest.ssh("touch " + shlex.quote(client["state"] + ".close"))
            self._remote_owner.normal_exit(self._bridge, deadline=deadline)

    def begin_screencast(self, uid, bus):
        """Own the original client before the declared experiment dispatches it."""
        self._token.check()
        self.require_terminal()
        if self._stream_owner is not None:
            raise RuntimeError("an approved screencast is already open")
        self._stream_owner = OwnedScreencast(self._guest, self._terminal_window, uid)
        self._portal_client = self._stream_owner.client
        client, stream = begin_approved_screencast(
            self._guest, uid, bus, source_types=1, name="screencast-hot-reload",
            owner=self._stream_owner, bridge=self._bridge)
        if client is not self._portal_client:
            raise RuntimeError("ScreenCast startup returned a different owned client")
        self._stream_identity = StreamIdentity.parse(stream)
        self.require_terminal()

    def stream_continued(self, session, *, require_no_portal_ui=False, deadline):
        self.require_session(session)
        if (self._portal_client is None or self._stream_marker is None
                or not self._stream_marker_printed):
            raise RuntimeError("capture continuity requires a completed post-outcome marker command")
        with operation_scope(deadline, guest=self._guest) as bound:
            self.require_original_broker()
            self.require_terminal()
            observed = await_screencast_marker(
                self._guest, self._portal_client, self._stream_marker, deadline=bound)
            require(
                StreamIdentity.parse(observed) == self._stream_identity,
                "hot reload replaced or broadened an approved application's stream identity",
                "migrate the exact capture source, consent owner, node, and logical geometry transactionally",
                f"cat {self._portal_client['state']}; journalctl -t seeddesk -o cat")
            if require_no_portal_ui:
                sample = observed["marker_match"]
                require(
                    all(type(observed.get(key)) is int and observed[key] == 0
                        for key in ("max_indicator_pixels", "max_picker_pixels"))
                    and sample["indicator_pixels"] == 0 and sample["picker_pixels"] == 0,
                    "a rejected generation disturbed or exposed portal UI in the active stream",
                    "leave canonical capture resources untouched until a candidate commits successfully",
                    f"cat {self._portal_client['state']}; journalctl -t seeddesk -o cat")
            self.require_original_broker()
            self.require_terminal()
            self._stream_marker = None
            self._stream_marker_printed = False

    def close_screencast(self, session, *, deadline):
        self.require_session(session)
        with operation_scope(deadline, guest=self._guest):
            if self._portal_client is not None:
                close_portal_session(self._guest, self._portal_client)
                self._stream_owner.normal_exit(self._bridge, deadline=deadline)
                self._portal_client = None
                self._stream_owner = None


    def publish_preview(self, session, normal_applications, normal_catalog, *, deadline):
        self.require_session(session)
        with operation_scope(deadline, guest=self._guest):
            # ELF loaders ignore bytes past the final segment; appending a marker preserves build
            # identity while giving this desktop a distinct content address to prove
            # preview/canonical selection.
            self._guest.ssh(copy_installed_executable(
                "/opt/seeddesk/seeddesk-desktop", "/tmp/seeddesk-preview-desktop"))
            self._guest.ssh("printf seeddesk-preview >> /tmp/seeddesk-preview-desktop")  # atomic-write: exempt read by the later publish-preview, after this command returned
            publication = self._guest.ssh(
                "/opt/seeddesk/seeddeskctl publish-preview "
                "--desktop /tmp/seeddesk-preview-desktop "
                "--renderer /opt/seeddesk/seeddesk-renderer "
                + normal_applications + " "
                + "--expected-build-id \"$(" + normal_catalog + " --seeddesk-build-id)\"")
            preview = json.loads(publication.stdout)["candidate_id"]
            require(
                preview != self._canonical_candidate_id
                and CANONICAL_ID.fullmatch(preview) is not None,
                "preview publication did not create a distinct content-addressed candidate ID",
                "publish previews as immutable catalog entries",
                "/opt/seeddesk/seeddeskctl publish-preview --help")
            require(
                self._guest.ssh(locations.expand("cat @CANONICAL_GENERATION_PATH@")).stdout.strip()
                == self._canonical_candidate_id,
                "preview publication changed the generation selected by Super+W",
                "keep preview publication separate from the canonical reference",
                locations.expand("cat @CANONICAL_GENERATION_PATH@"))
            self._preview_candidate_id = preview

    def activate_preview(self, session, normal_catalog, *, deadline):
        self.require_session(session)
        with operation_scope(deadline, guest=self._guest):
            self.require_original_broker()
            activation = json.loads(self._guest.ssh(
                "/opt/seeddesk/seeddeskctl activate-bundle "
                "--candidate-id " + self._preview_candidate_id).stdout)
            token = activation.get("activation_token")
            build_id = self._guest.ssh(normal_catalog + " --seeddesk-build-id").stdout.strip()
            require(
                activation.get("status") == "activated"
                and type(activation.get("version")) is int
                and activation.get("version") == 7
                and activation.get("candidate_id") == self._preview_candidate_id
                and activation.get("build_id") == build_id
                and isinstance(token, str)
                and str(uuid.UUID(token)) == token,
                "the typed preview activation response did not identify the exact candidate",
                "return the broker's committed activation result over generation control",
                "/opt/seeddesk/seeddeskctl activate-bundle "
                "--candidate-id " + self._preview_candidate_id)
            self.require_original_broker()
            self.require_terminal()
            self._preview_token = token
            self._preview_build_id = build_id

    def confirm_preview(self, session, normal_catalog, *, deadline):
        self.require_session(session)
        with operation_scope(deadline, guest=self._guest):
            confirmed = json.loads(self._guest.ssh(
                "/opt/seeddesk/seeddeskctl confirm-active "
                "--candidate-id " + self._preview_candidate_id + " "
                "--activation-token " + self._preview_token).stdout)
            require(
                confirmed.get("status") == "confirmed"
                and type(confirmed.get("version")) is int
                and confirmed.get("version") == 7
                and confirmed.get("candidate_id") == self._preview_candidate_id
                and confirmed.get("build_id") == self._preview_build_id
                and confirmed.get("activation_token") == self._preview_token,
                "the broker did not confirm the exact active preview token",
                "bind approval eligibility to the broker's active activation instance",
                "/opt/seeddesk/seeddeskctl confirm-active --help")
            identity = json.loads(self._guest.ssh(BROKER_IDENTITY_QUERY).stdout)
            broker_build_id = self._guest.ssh(
                "/opt/seeddesk/seeddesk --seeddesk-build-id").stdout.strip()
            require(
                identity.get("status") == "identity"
                and type(identity.get("version")) is int
                and identity.get("version") == 7
                and identity.get("build_id") == broker_build_id,
                "the generation-control socket did not report the running broker's exact build identity",
                "answer the read-only broker_identity query with the broker's compiled-in build id",
                "/opt/seeddesk/seeddesk --seeddesk-build-id")

    def require_preview_worker(self, session, *, deadline):
        self.require_session(session)
        with operation_scope(deadline, guest=self._guest):
            self._await_worker(self._preview_candidate_id, deadline)

    def require_canonical_worker(self, session, *, deadline):
        self.require_session(session)
        with operation_scope(deadline, guest=self._guest):
            self._await_worker(self._canonical_candidate_id, deadline)

    def _await_worker(self, candidate, deadline):
        previous = self._desktop
        replacement = None
        command = self._worker_command(
            locations.expand("@GENERATION_SNAPSHOTS_DIRECTORY@/")
            + candidate + "-*/seeddesk-desktop", exact=False)
        # A zombie is not reaped. A reused numeric PID proves the previous
        # birth retired, but never becomes the replacement worker's identity.
        retired = ("from pathlib import Path\n"
                   "try:\n"
                   f" fields=Path('/proc/{previous.pid}/stat').read_text().rsplit(')',1)[1].split()\n"
                   f" print(int(fields[19]) != {previous.start_ticks})\n"
                   "except (FileNotFoundError, ProcessLookupError):\n print(True)\n")

        def sample():
            nonlocal replacement
            self.require_original_broker()
            self.require_terminal()
            current = self._worker_process(command)
            if current is None:
                return None
            if current == previous:
                raise RuntimeError("generation activation retained the previous worker birth")
            if replacement is not None and current != replacement:
                raise RuntimeError("the activated worker changed before old-worker retirement")
            replacement = current
            reaped = self._guest.ssh("python3 -c " + shlex.quote(retired)).stdout.strip()
            if reaped not in {"True", "False"}:
                raise RuntimeError("the old worker's retirement evidence is unavailable")
            return replacement if reaped == "True" else None

        self._desktop = self._await(deadline, "the exact new worker and old worker reaping", sample)
        self._desktop_pid = self._desktop.pid


    def tamper_bundle(self, session, target, normal_applications, *, deadline):
        self.require_session(session)
        if type(target) is not RejectTarget:
            raise TypeError("a rejected reload names its declared tampered artifact")
        with operation_scope(deadline, guest=self._guest):
            path = (locations.expand("@GENERATION_CATALOG_DIRECTORY@/")
                    + self._canonical_candidate_id + "/applications/mutator")
            self._guest.ssh("chmod u+w " + path)
            self._guest.ssh("dd if=/bin/false of=" + path + " status=none")

    def require_reject_survived(self, session, target, *, deadline):
        self.require_session(session)
        if type(target) is not RejectTarget:
            raise TypeError("a rejected reload names its declared tampered artifact")
        with operation_scope(deadline, guest=self._guest):
            self.require_original_broker()
            self._desktop.require_current(self._guest)
            self.require_terminal()


    def record_active_pointer(self, tip, area):
        self._token.check()
        self._active_pointer = (tip, area)

    def active_pointer(self):
        self._token.check()
        if self._active_pointer is None:
            raise RuntimeError("no pointer position was recorded before the VT round trip")
        return self._active_pointer

    def require_vt_lifecycle_logged(self, session, *, deadline):
        self.require_session(session)
        with operation_scope(deadline, guest=self._guest):
            self.require_original_broker()
            if (self._vt_journal is None or self._vt_completion is None
                    or not self._vt_journal.require_quiesced
                    or not self._vt_journal.resumed(self._vt_completion)):
                raise RuntimeError("the physical VT experiment has no fresh completed lifecycle")


    def capture_failure(self, error, *, deadline):
        self._token.check()
        def capture_state(diagnostics):
            # The ScreenCast consumer's own publication and log are the
            # only record of how far it got; neither outlives the guest.
            client = self._portal_client
            portal = "" if client is None else "".join(
                f"; echo '--- {label}'; sudo tail -c 65536 {shlex.quote(client[key])}"
                for label, key in (("portal client state", "state"), ("portal client log", "log")))
            evidence = self._guest.ssh(
                "systemctl status seeddesk-login@seedtest.service; "
                "sudo journalctl -t seeddesk --no-pager -o cat | tail -c 32768" + portal, check=False)
            atomic_file.write_text(self._guest.work / "reload-vt-fixture-state.txt",
                evidence.stdout + evidence.stderr)
            diagnostics["state"] = "reload-vt-fixture-state.txt"
            diagnostics["media"] = retain_media_diagnostics(
                self._guest, "reload-vt-failure-media.txt", threads=True)
        capture_failure_diagnostics(
            self._guest, error, deadline,
            diagnostics_file="reload-vt-diagnostics.json",
            frame_prefix="reload-vt-failure-before-cleanup",
            capture_frame=settle_frame,
            extra_steps=(("reload-vt fixture state unavailable", capture_state),),
        )

    def retire_dependents(self, *, deadline):
        self._token.check()
        deadline.check("retiring reload-VT dependent resources")
        # This fixture starts no owned window or native launch of its own; the
        # surrounding full-mode graph owns the disposable session's broker.

    def restore_resources(self, *, deadline):
        self._check_not_retired("the reload-VT fixture was already retired")
        self._token.check()
        failures = []
        with suspend_operation(), operation_scope(deadline, guest=self._guest):
            try:
                if self._vt_incomplete:
                    resources = 1 + int(self._stream_owner is not None)
                    bound = deadline.cap(deadline.remaining / resources, dilate=False)
                    with operation_scope(bound, guest=self._guest):
                        self._restore_vt(bound)
            except Exception as error:
                failures.append(error)
            try:
                if self._remote_owner is not None:
                    self._remote_owner.retire(deadline=deadline)
                    self._remote_owner = None
                    self._remote_client = None
                if self._stream_owner is not None:
                    self._stream_owner.retire(deadline=deadline)
                    self._portal_client = None
                    self._stream_owner = None
            except Exception as error:
                failures.append(error)
        raise_cleanup_failures(failures, note_prefix="another reload-VT retirement failed: ")
        self._retired = True

    def _restore_vt(self, deadline):
        """Restore the borrowed session after failure, on cleanup's own clock."""
        session = self.logind_session()
        self._guest.ssh("sudo loginctl activate -- " + shlex.quote(session))

        def active():
            self.require_original_broker()
            if (self._guest.ssh("cat /sys/class/tty/tty0/active").stdout.strip() == "tty9"
                    and self._guest.ssh("loginctl show-session " + shlex.quote(session)
                                        + " -p Active --value").stdout.strip() == "yes"):
                return True
            return None

        self._await(deadline, "the retained logind session's cleanup reactivation", active)
        self._vt_incomplete = False
