"""
Runner-side composition of owned servers and the shared export fixture; deliberately implements no
second GVfs service, bus, or bridge.
The NetworkSharesProduct adapter must never manufacture completion/absence, and missing facts fail
before allocation rather than skipping.
"""
from __future__ import annotations

import json
from pathlib import Path
import shlex
import uuid

from .fixture_backend import (
    GuestFixtureBackend, complete_probe_terminal, raise_cleanup_failures, retire_receivers,
    run_cleanup_steps
)
from .guest_facts import discover_guest_executable
from .guest_probe_process import GuestProbeProcess
from .network_shares_guest import NetworkSharesGuestFacts
from .network_shares_fixtures import (
    NetworkSharesSession, ShareChallenge, ShareConnection, ShareDownload,
    ShareFile, ShareKind, ShareMount, ShareProbeApp, ShareResult,
)
from .network_shares_oracles import (
    complete_enumeration, exact_download, projected_bridge, same_value,
    terminal_result, unchanged_sources,
)
from .network_shares_servers import ACCOUNT, DOMAIN, PASSWORD
from .operation import StaleObservation, operation_scope
from .ui_outcomes import ReceiverObservation, ReceiverRef, WindowRef


RUN = r'''
import json, runpy, sys
request = json.loads(sys.argv[1])
sys.path.insert(0, request['root'])
api = runpy.run_path(request['root'] + '/network-shares-servers.py')
api['dispatch'](request, publish)
'''

ALLOCATE = r'''
import json, os, sys
root = sys.argv[1]
os.mkdir(root, 0o700)
info = os.lstat(root)
print(json.dumps([info.st_dev, info.st_ino]))
'''

DOWNLOAD_DIRECTORY = r'''
import json, os, sys
request = json.loads(sys.argv[1])
info = os.lstat(request['root'])
if [info.st_dev, info.st_ino] != request['root_identity']:
    raise RuntimeError('network download allocation has a replaced parent')
os.mkdir(request['destination'], 0o700)
info = os.lstat(request['destination'])
print(json.dumps([info.st_dev, info.st_ino]))
'''


class GuestNetworkSharesFixtures(GuestFixtureBackend):
    def __init__(self, guest, bridge, observations, executor, receivers, *, product, facts):
        if product is None or type(facts) is not NetworkSharesGuestFacts:
            raise ValueError("network shares require the common export adapter and guest recipe facts")
        if (set(facts.executable_candidates) != {"smbd", "smbpasswd", "openssl"}
                or not facts.trust_directory.startswith("/") or not facts.trust_refresh
                or not facts.masked_services or not facts.package_artifacts):
            raise ValueError("incomplete network-share guest recipe data")
        self._init_backend(guest, bridge, observations, executor, receivers)
        self._product, self._facts = product, facts
        self._session = None
        self._root_identity = None
        self._allocation = None
        self._root = None
        self._ca_sha256 = None
        self._programs = None
        self._processes = []
        self._references = []
        self._connections = []
        self._mounts = []
        self._apps = []
        self._windows = []
        self._challenges = []
        self._downloads = {}
        self._trust_attempted = False
        self._trust_installed = False
        self._product_started = False

    def _request(self, action, deadline, **fields):
        deadline.check("dispatching owned network fixture work")
        return {"action": action, "allocation": self._allocation, "root": self._root,
                "root_identity": self._root_identity, "programs": self._programs,
                "seconds": deadline.remaining, **fields}

    def _start(self, action, deadline, **fields):
        owner = GuestProbeProcess(self._guest, None, RUN,
                                  (json.dumps(self._request(action, deadline, **fields)),))
        # Keep even uncertain startup under custody before it can dispatch.
        self._processes.append(owner)
        owner.start(deadline=deadline)
        value = owner.read(deadline=deadline)
        if type(value) is not dict or value.get("allocation") != self._allocation:
            raise StaleObservation("network guest publication belongs to another fixture run")
        return owner, value

    def _one(self, action, deadline, **fields):
        owner, value = self._start(action, deadline, **fields)
        complete_probe_terminal(
            owner, deadline, "finite network fixture command omitted its terminal success",
            finish=False, retire=True,
        )
        return value

    def prepare(self, *, deadline):
        self._token.check()
        if self._allocation is not None or self._retired:
            raise RuntimeError("network servers are already allocated or retired")
        with operation_scope(deadline, guest=self._guest):
            for unit in self._facts.masked_services:
                result = self._guest.ssh(shlex.join(("systemctl", "is-enabled", unit)), check=False)
                if result.stdout.strip() != "masked":
                    raise RuntimeError("network fixture requires its declared Samba services masked before installation")
            from .guest_recipes import selected_guest_recipe
            queries = selected_guest_recipe().package_queries
            for package, artifacts in self._facts.package_artifacts.items():
                installed = self._guest.ssh(queries.installed(package), check=False)
                listed = self._guest.ssh(queries.files(package), check=False)
                if installed.returncode != 0 or listed.returncode != 0 or not set(artifacts).issubset(listed.stdout.splitlines()):
                    raise RuntimeError("the network fixture's declared package artifacts are unavailable")
        self._allocation = uuid.uuid4().hex
        from .guest_recipes import selected_guest_recipe
        self._root = selected_guest_recipe().home + "/seeddesk-network-" + self._allocation
        with operation_scope(deadline, guest=self._guest) as bound:
            answer = self._guest.ssh(shlex.join(("python3", "-c", ALLOCATE, self._root)))
            self._root_identity = json.loads(answer.stdout)
            from .configuration import ROOT
            atomic_source = (ROOT / "scripts/atomic_file.py").read_text()
            self._guest.ssh("printf %s " + shlex.quote(atomic_source) + " > "
                            + shlex.quote(self._root + "/atomic_file.py"))  # atomic-write: exempt no fixture reader starts until both uploads complete
            source = Path(__file__).with_name("network_shares_servers.py").read_text()
            self._guest.ssh("printf %s " + shlex.quote(source) + " > "
                            + shlex.quote(self._root + "/network-shares-servers.py"))  # atomic-write: exempt fixture readers start only after the completed upload
            self._programs = {name: discover_guest_executable(self._guest, candidates)
                              for name, candidates in self._facts.executable_candidates.items()}
            prepared = self._one("prepare", bound)
            if not same_value(prepared.get("root_identity"), self._root_identity):
                raise StaleObservation("network provisioning replaced its root")
            unchanged_sources(prepared, self._allocation)
            self._ca_sha256 = prepared.get("ca_sha256")
            if (type(self._ca_sha256) is not str or len(self._ca_sha256) != 64
                    or any(c not in "0123456789abcdef" for c in self._ca_sha256)):
                raise RuntimeError("fixture provisioning omitted its exact CA digest")
            ports = {}
            for protocol in ("samba", "dav"):
                owner, value = self._start(protocol, bound)
                expected_protocol = "smb" if protocol == "samba" else "dav"
                if (value.get("protocol") != expected_protocol or type(value.get("port")) is not int
                        or not 0 < value["port"] < 65536 or type(value.get("pid")) is not int
                        or value["pid"] <= 1 or type(value.get("birth")) is not int
                        or value["birth"] < 0 or protocol == "samba" and value["port"] != 445):
                    raise RuntimeError("owned network server omitted its exact listening birth/endpoint")
                ports[protocol] = value["port"]
                owner.acknowledge(deadline=bound)
            ready = self._one("tls-baseline", bound, port=ports["dav"])
            if (ready.get("default_refused") is not True or ready.get("trusted_verified") is not True
                    or ready.get("port") != ports["dav"]):
                raise RuntimeError("the DAV fixture has no distinct untrusted/trusted TLS baseline")
            session = NetworkSharesSession(self._allocation, self._root,
                "smb://127.0.0.1/protected", "https://127.0.0.1:%d/dav/" % ports["dav"])
            self._session = session
            self._product_started = True
            self._product.prepare(session, deadline=bound)
            self._token = self._guest.observation_authority.capture()
        return session

    def require_session(self, session):
        self._require_session_of(
            session, NetworkSharesSession, "network scenario does not own this session allocation"
        )

    def _live(self):
        self.require_session(self._session)

    def owned_window(self, window, deadline):
        self._live()
        if type(window) is not WindowRef or window not in self._windows:
            raise StaleObservation("network fixture did not launch this window")
        return self._product.owned_window(window, deadline=deadline)

    def launch_explorer(self, session, *, deadline):
        self.require_session(session)
        window = self._product.launch_explorer(deadline=deadline)
        if type(window) is not WindowRef or window in self._windows:
            raise StaleObservation("the common fixture did not return a new Explorer window")
        self._windows.append(window)
        return window

    def launch_probe_app(self, session, *, deadline):
        self.require_session(session)
        app = self._product.launch_probe_app(session.allocation, deadline=deadline)
        if (type(app) is not ShareProbeApp or app.allocation != session.allocation
                or type(app.identity) is not str or not app.identity or app in self._apps):
            raise StaleObservation("namespace probe app has no new retained launch identity")
        self._apps.append(app)
        return app

    def focus_target(self, session, target, *, deadline):
        self.require_session(session)
        if type(target) is ShareProbeApp:
            if target not in self._apps:
                raise StaleObservation("the namespace client belongs to another allocation")
            return self._product.probe_instance(target, deadline=deadline)
        return self.owned_window(target, deadline)

    def require_unsaved(self, session, name, uri, deadline):
        self.require_session(session)
        self._product.require_unsaved(name, uri, deadline=deadline)

    def await_saved(self, session, name, uri, deadline):
        self.require_session(session)
        connection = self._product.await_saved(session.allocation, name, uri, deadline=deadline)
        if (type(connection) is not ShareConnection or connection.allocation != session.allocation
                or connection.name != name or connection.uri != uri
                or type(connection.attempt) is not str or not connection.attempt
                or type(connection.owner) is not str or not connection.owner
                or type(connection.location_id) is not str or len(connection.location_id) != 32
                or any(c not in "0123456789abcdef" for c in connection.location_id)
                or any(c.location_id == connection.location_id for c in self._connections)):
            raise StaleObservation("saved network location has no exact new bookmark/attempt identity")
        self._connections.append(connection)
        return connection

    def _connection(self, connection):
        self._live()
        if type(connection) is not ShareConnection or connection not in self._connections:
            raise StaleObservation("network fixture did not retain this connection attempt")

    def _mount(self, mount):
        if type(mount) is not ShareMount or mount not in self._mounts:
            raise StaleObservation("network fixture did not retain this mount epoch")
        self._connection(mount.connection)

    def _scope(self, connection, *, mount=None, app=None, request=None):
        self._connection(connection)
        return {"allocation": self._allocation, "session": self._product.session_identity(),
                "location": connection.location_id, "attempt": connection.attempt, "uri": connection.uri,
                "owner": connection.owner if mount is None else mount.owner,
                "epoch": None if mount is None else mount.epoch,
                "bridge": None if mount is None else mount.bridge, "path": None if mount is None else mount.path,
                "app": None if app is None else app.identity, "request": request or uuid.uuid4().hex}

    def _receiver(self, scope, sample, check):
        reference = ReceiverRef("network-shares", self._allocation + ":" + scope["request"],
                                scope["request"], "network-shares-v1", self._token)

        def read(deadline):
            self._live()
            value = sample(deadline)
            if value is None:
                return None
            return ReceiverObservation(reference, 0, {"matches": check(value)})

        self._receivers.register(reference, read)
        self._references.append(reference)
        return reference

    def challenge(self, connection, window, *, certificate_refusal=False, deadline):
        self._connection(connection)
        self.owned_window(window, deadline)
        question = self._product.challenge(connection, window, certificate_refusal=certificate_refusal, deadline=deadline)
        if question is None and certificate_refusal:
            return None
        if (type(question) is not ShareChallenge or question.connection != connection
                or question.attempt != connection.attempt or type(question.identity) is not str
                or not question.identity or question.owner != connection.owner
                or question.cancel.selector.window != window.instance.window
                or question.cancel.selector.application != window.instance.application
                or question.receiver.owner != window):
            raise StaleObservation("native challenge has no exact attempt/window/control ownership")
        question.receiver.token.check()
        self._challenges.append(question)
        return question

    def answer_authentication(self, parameters, deadline):
        self.require_session(parameters.session)
        self.owned_window(parameters.window, deadline)
        self._connection(parameters.challenge.connection)
        if parameters.challenge not in self._challenges:
            raise StaleObservation("the named challenge was never observed by this fixture")
        if parameters.challenge.connection.uri != parameters.session.uri(parameters.kind):
            raise StaleObservation("fixture credentials were requested for another endpoint")
        # Adapter must reobserve this exact challenge right before typing, submit once via the
        # protected input route, and never return/log/debug leased values.
        # Completion belongs to the separately allocated terminal result receiver.
        self._product.answer_authentication(parameters.window, parameters.challenge,
            username=ACCOUNT, domain=DOMAIN, password=PASSWORD,
            anonymous=False, deadline=deadline)

    def terminal_result(self, connection, result, *, deadline):
        if type(result) is not ShareResult:
            raise TypeError("network terminal outcomes use the declared result enum")
        scope = self._scope(connection)
        # For disconnect/cancel the adapter arms an exact operation watch before
        # the ordinary body dispatches input. Historical absence is insufficient.
        self._product.arm_result(connection, result, scope, deadline=deadline)
        return self._receiver(scope,
            lambda bound: self._product.observe_result(connection, result, scope, deadline=bound),
            lambda value: terminal_result(value, scope, result.value))

    def mount(self, connection, *, deadline):
        self._connection(connection)
        mount = self._product.mount(connection, deadline=deadline)
        if (type(mount) is not ShareMount or mount.connection != connection
                or mount.owner != connection.owner or type(mount.epoch) is not str or not mount.epoch
                or type(mount.bridge) is not str or not mount.bridge
                or type(mount.path) is not str or not mount.path.startswith("/")):
            raise StaleObservation("native mount omitted its actual URI-to-broker path and epoch")
        if mount not in self._mounts:
            self._mounts.append(mount)
        return mount

    def _kind(self, connection):
        for kind in ShareKind:
            if connection.uri == self._session.uri(kind):
                return kind.value
        raise StaleObservation("connection names no owned dataset endpoint")

    def enumeration(self, mount, *, deadline):
        self._mount(mount)
        scope = self._scope(mount.connection, mount=mount)
        self._product.arm_enumeration(mount, scope, deadline=deadline)
        return self._receiver(scope,
            lambda bound: self._product.observe_enumeration(mount, scope, deadline=bound),
            lambda value: complete_enumeration(value, scope, self._allocation, self._kind(mount.connection)))

    def projected_bridge(self, app, mount, *, deadline):
        self._mount(mount)
        if type(app) is not ShareProbeApp or app not in self._apps:
            raise StaleObservation("the app namespace was not retained by this fixture")
        scope = self._scope(mount.connection, mount=mount, app=app)
        self._product.arm_projection(app, mount, scope, deadline=deadline)
        return self._receiver(scope,
            lambda bound: self._product.observe_projection(app, mount, scope, deadline=bound),
            lambda value: projected_bridge(value, scope, self._allocation, self._kind(mount.connection)))

    def allocate_download(self, mount, window, selected, *, deadline):
        self._mount(mount)
        self.owned_window(window, deadline)
        if type(selected) is not ShareFile:
            raise TypeError("native pulls select a finite fixture file")
        nonce = uuid.uuid4().hex
        destination = self._root + "/download-" + nonce
        with operation_scope(deadline, guest=self._guest):
            request = {"root": self._root, "root_identity": self._root_identity, "destination": destination}
            identity = json.loads(self._guest.ssh(shlex.join(("python3", "-c", DOWNLOAD_DIRECTORY,
                                                           json.dumps(request)))).stdout)
        scope = self._scope(mount.connection, mount=mount, request=nonce)
        scope["object"] = selected.value
        self._product.arm_download(mount, window, selected.value, destination, identity, scope, deadline=deadline)
        reference = self._receiver(scope,
            lambda bound: self._product.observe_download(destination, identity, scope, deadline=bound),
            lambda value: exact_download(value, scope, self._allocation, self._kind(mount.connection), selected))
        download = ShareDownload(self._allocation, mount.connection, nonce, destination, selected, reference)
        self._downloads[nonce] = download
        return download

    def native_import(self, download, *, deadline):
        self.completed_download(download, deadline=deadline)
        self._product.native_import(download.identity, deadline=deadline)

    def completed_download(self, download, *, deadline):
        self._live()
        if (type(download) is not ShareDownload or self._downloads.get(download.identity) != download
                or download.allocation != self._allocation):
            raise StaleObservation("download has no owned empty-destination allocation")
        self._connection(download.connection)
        return download.receiver

    def import_field(self, download, *, deadline):
        self.completed_download(download, deadline=deadline)
        return self._product.import_field(download.identity, deadline=deadline)

    def source_unchanged(self, session, *, deadline):
        self.require_session(session)
        scope = {"request": uuid.uuid4().hex}
        return self._receiver(scope, lambda bound: self._one("snapshot", bound),
                              lambda value: unchanged_sources(value, self._allocation))

    def trust_fixture_ca(self, session, *, deadline):
        self.require_session(session)
        if self._trust_attempted:
            raise RuntimeError("trust installation may not be replayed")
        self._trust_attempted = True
        value = self._one("install-ca", deadline, ca_sha256=self._ca_sha256,
            trust_directory=self._facts.trust_directory, trust_refresh=self._facts.trust_refresh)
        if value.get("installed") is not True or value.get("ca_sha256") != self._ca_sha256:
            raise RuntimeError("the exact run CA was not installed")
        self._trust_installed = True

    def restart_session(self, session, *, deadline):
        self.require_session(session)
        if not self._trust_installed or self._connections:
            raise RuntimeError("trusted session restart requires completed CA installation and no owned bookmarks")
        for reference in self._references:
            self._receivers.retire(reference)
        self._references.clear()
        self._product.restart_session(session, deadline=deadline)
        self._token = self._guest.observation_authority.capture()
        self._windows.clear()
        self._apps.clear()
        self._mounts.clear()
        self._challenges.clear()

    def forget(self, connection, *, deadline):
        self._connection(connection)
        self._product.forget(connection, deadline=deadline)
        self._connections.remove(connection)

    def closed_window(self, window, *, deadline):
        self._live()
        if type(window) is not WindowRef or window not in self._windows:
            raise StaleObservation("network fixture did not launch this closed window")
        self._product.closed_window(window, deadline=deadline)
        self._windows.remove(window)

    def display(self, session, *, deadline):
        self.require_session(session)
        self._product.display(session, deadline=deadline)

    def leave_panel(self, session, window, *, deadline):
        self.require_session(session)
        self.owned_window(window, deadline)
        self._product.leave_panel(window, deadline=deadline)

    def capture_failure(self, error, *, deadline):
        self._product.capture_failure(error, deadline=deadline)

    def retire_dependents(self, *, deadline):
        if self._product_started:
            self._product.retire_dependents(deadline=deadline)

    def restore_resources(self, *, deadline):
        if self._retired:
            return
        failures = []
        # Reserve every cleanup stage before lending any one of them time.
        steps = []
        if self._product_started:
            steps.append(lambda allowance: self._product.restore_resources(deadline=allowance))
        # All uncertain/ended/standing guest subprocesses get independent
        # retirement. No owner failure prevents another owner's cleanup.
        steps.extend(
            lambda allowance, owner=owner: owner.retire(deadline=allowance, force=True)
            for owner in tuple(self._processes)
        )
        if self._trust_attempted:
            steps.append(lambda allowance: self._one("remove-ca", allowance, ca_sha256=self._ca_sha256,
                trust_directory=self._facts.trust_directory, trust_refresh=self._facts.trust_refresh))
        # File deletion requires all possible writers and trust owners ended.
        # The disposable guest retains uncertainty instead of broad rm -rf.
        run_cleanup_steps(steps, deadline, failures, reserve=1)
        if self._root_identity is not None and not failures:
            run_cleanup_steps((lambda allowance: self._one("remove-root", allowance),), deadline, failures)
        retire_receivers(self._receivers, self._references, failures, clear=False)
        raise_cleanup_failures(failures, note_prefix="independent network fixture cleanup failed: ")
        self._retired = True
