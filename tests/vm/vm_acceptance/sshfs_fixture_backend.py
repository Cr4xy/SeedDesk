"""
Runner-only owner of disposable SSH servers, agent, mounts, and config; persistent ~/.ssh/config and
SSH_AUTH_SOCK are restored from retained original bytes only after the session and every writer end.
Lost setup replies leave explicit custody, and replaced fixture roots or foreign listeners are
refused rather than adopted or deleted.
"""
from __future__ import annotations
from .sshfs_recovery_fixture_methods import SshfsRecoveryFixtureMethods

from . import account_locations as locations

import json
from pathlib import Path
import shlex
import uuid

from .fixture_backend import (
    GuestFixtureBackend, await_value, capture_failure_diagnostics, raise_cleanup_failures, retire_owners,
    retire_receivers, run_probe_once
)
from .interactive import inventory_controls, semantic_ui_inventory
from .launch import generation_application_arguments, launch_command
from .operation import StaleObservation, operation_scope
from .parallel_login import await_parallel_login_active
from .portal_source import PortalCodec, PortalSource
from .sshfs_fixtures import ATTENTION_TITLE, JUMP_PORT, PRIMARY_PORT, SshfsChooser, SshfsConnection, SshfsConnectionState, SshfsEffect, SshfsNamespaceCheck, SshfsNotice, SshfsQuestion, SshfsRefusal, SshfsReload, SshfsSession
from .sshfs_source import SshfsSource, connection_of, parse_state
from .sshfs_sftp import same_receipt
from .ui_outcomes import NewApplication, ReceiverObservation, ReceiverRef, WindowRef
from .visual import await_window_drawn_unshaded, settle_frame
from .visual_constants import TRUSTED_CONTROLLER_PATH
from .configuration import copy_installed_executable
from .guest_recipes import selected_guest_recipe
from .guest_facts import discover_guest_executable
import atomic_file


#: The passphrase the fixture puts on its encrypted key. Only the masked
#: credential wire (the parent's cut) may ever carry it towards the panel; no
#: ordinary code, parameter, log or observation does.
KEY_PASSPHRASE = "fixture-key-passphrase"

#: The bookmark identity the foreign-mount check saves; its canonical UUID
#: target is occupied by this fixture in the verified source namespace.
FOREIGN_LOCATION = "f" * 32


# Runs once as the desktop account after process owners retire and the session stops; refuses a
# replaced fixture root and restores ~/.ssh/config from retained original bytes.
RETIRE = r'''
import base64, json, os, stat, sys
request = json.loads(sys.argv[1])
root = request['root']
failures = []
def attempt(label, work):
    try:
        work()
    except Exception as error:
        failures.append(label + ': ' + type(error).__name__ + ': ' + str(error))
value = os.lstat(root)
if not stat.S_ISDIR(value.st_mode) or [value.st_dev, value.st_ino] != request['identity']:
    raise RuntimeError('refusing to retire a replaced SSHFS fixture root')
def restore_config():
    if request['config'] is None:
        return
    original = base64.b64decode(request['config'])
    temporary = request['config_path'] + '.sshfs-restore'
    with open(temporary, 'wb') as stream:
        stream.write(original)
    os.replace(temporary, request['config_path'])
attempt('config', restore_config)
answer = {'retired': root, 'failures': failures}
print(json.dumps(answer, separators=(',', ':')))
'''


# Run one finite command under admitted unit custody, in the retained
# terminal's namespace. A failed FUSE request stays owned through cleanup.
NAMESPACE_RUN = r'''
import json, os, pwd, runpy, subprocess, sys
request = json.loads(sys.argv[1])
api = runpy.run_path(request['relay'])
api['enter_namespace'](request['terminal'])
account = pwd.getpwnam('seedtest')
os.initgroups(account.pw_name, account.pw_gid)
os.setgid(account.pw_gid)
os.setuid(account.pw_uid)
result = subprocess.run(['sh', '-c', request['command']], capture_output=True, text=True)
publish({'terminal': request['terminal'], 'status': result.returncode,
         'stdout': result.stdout[-4096:], 'stderr': result.stderr[-4096:]})
'''


# The one process birth of a PID, read once so a later reuse is refused.
PROCESS_BIRTH = r'''
import json, sys
pid = int(open(sys.argv[1]).read().strip())
with open('/proc/%d/stat' % pid) as stream:
    fields = stream.read().rsplit(')', 1)[1].split()
print(json.dumps({'pid': pid, 'birth': int(fields[19])}))
'''


RETIRED_BIRTH = r'''
import errno, json, pathlib, sys
identity = json.loads(sys.argv[1])
try:
    fields = pathlib.Path('/proc/%d/stat' % identity['pid']).read_text().rsplit(')', 1)[1].split()
    retired = int(fields[19]) != identity['birth']
except OSError as error:
    if error.errno not in (errno.ENOENT, errno.ESRCH):
        raise
    retired = True
print(json.dumps({'retired': retired}))
'''


# The broker's session-filesystems worker mounts through fusermount3 in the
# session view the broker and every launch share; a foreign mount planted in
# that namespace stands where every launch sees it.
SOURCE_NAMESPACE = locations.expand(r'''
import json, pathlib, sys
request = json.loads(sys.argv[1])
tasks = pathlib.Path('/proc/%d/task' % request['broker'])
workers = [p for p in tasks.iterdir() if (p / 'comm').read_text().strip() == 'session-filesystems'[:15]]
assert len(workers) == 1, workers
worker = workers[0]
lines = (worker / 'mountinfo').read_text().splitlines()
root = '@SESSION_FILESYSTEMS_DIRECTORY@/%d' % request['uid']
roots = [line for line in lines if line.split()[4] == root]
assert len(roots) == 1, roots
assert any(line.split()[0] == str(request['identity']) and line.split()[4] == request['path']
           for line in lines), lines
print(json.dumps({'namespace': str(worker / 'ns/mnt'), 'mountinfo': lines}))
''')


# The helper marker is combined with a retained birth and pidfd. A kill is
# admitted only when exactly one match was pinned before any signal.
HELPER_SCAN = r'''
import json, runpy, sys
request = json.loads(sys.argv[1])
api = runpy.run_path(request['relay'])
print(json.dumps(api['helper_processes'](request['location'], kill=request['kill'])))
'''


DEAD_READ = r'''
import errno, sys
try:
    open(sys.argv[1], 'rb').read()
except OSError as error:
    assert error.errno == errno.ENOTCONN, error
else:
    raise SystemExit('the dead FUSE connection still served a read')
'''


# Each source starts only after GuestProbeProcess admitted its held main birth
# and entire unit. Readiness is a separate payload, acknowledged by this fixture.
LISTENER = r'''
import json, os, pathlib, runpy, sys
root, port, seconds = pathlib.Path(sys.argv[1]), int(sys.argv[2]), float(sys.argv[3])
api = runpy.run_path(str(root / 'sftp-relay.py'))
unit = 'seeddesk-vm-probe-' + os.environ['SEEDDESK_VM_PROBE_ALLOCATION'] + '.service'
scope = {'unit': unit, 'invocation': os.environ['INVOCATION_ID'], 'cgroup': '/system.slice/' + unit}
programs = json.loads((root / 'ssh-programs.json').read_text())
api['serve_listener'](root, port, scope, seconds, publish, **programs)
'''


AGENT = r'''
import os, pathlib, pwd, runpy, subprocess, sys, time
root, seconds = pathlib.Path(sys.argv[1]), float(sys.argv[2])
api = runpy.run_path(str(root / 'sftp-relay.py'))
account = pwd.getpwnam('seedtest')
socket = str(root / 'agent.sock')
# The agent disables tracing, so even its same-UID parent cannot inspect its
# socket descriptors. Keep the already-root observer; only the child is the
# desktop account. The original unit still owns both processes before launch.
with (root / 'agent.log').open('ab') as log:
    child = subprocess.Popen(['/usr/bin/ssh-agent', '-D', '-a', socket],
                             stdin=subprocess.DEVNULL, stdout=log, stderr=log,
                             user=account.pw_uid, group=account.pw_gid,
                             extra_groups=os.getgrouplist(account.pw_name, account.pw_gid))
try:
    identity = api['birth'](child.pid)
    expires = time.monotonic() + seconds
    while not api['unix_listener_ready'](identity, socket):
        if child.poll() is not None:
            raise RuntimeError('the owned SSH agent ended before readiness')
        if time.monotonic() >= expires:
            raise TimeoutError('the owned SSH agent did not listen')
        time.sleep(.01)
    publish({'agent': identity, 'socket': socket})
    raise RuntimeError('the owned SSH agent ended: ' + str(child.wait()))
finally:
    if child.poll() is None:
        child.kill()
    child.wait()
'''




class GuestSshfsFixtures(SshfsRecoveryFixtureMethods, GuestFixtureBackend):
    """Runner-only backend implementing the finite SshfsFixtures Protocol; owns setup, the
    disposable session, owned windows, non-UI service ops, and bounded retirement.
    """

    def __init__(self, guest, bridge, observations, executor, receivers, *, recipe=None):
        self._recipe = recipe
        self._init_backend(guest, bridge, observations, executor, receivers, with_observer=True)
        self._session = None
        self._source = None
        self._uid = None
        self._root_identity = None
        self._config_original = None
        self._config_path = "/home/seedtest/.ssh/config"
        self._prior_agent = None
        self._session_started = False
        self._display_ready = False
        self._foreign = None
        self._foreign_created = False
        self._early = None
        self._mounts = {}
        self._killed_helpers = {}
        self._servers = {}
        self._processes = []
        self._process_births = []
        self._transfer = None
        self._handle = None
        self._reloads = set()
        self._references = []
        self._windows = []


    def prepare(self, *, deadline):
        self._token.check()
        if self._session is not None or self._retired:
            raise RuntimeError("the SSHFS fixture is already allocated or retired")
        allocation = uuid.uuid4().hex
        root = "/home/seedtest/seeddesk-sshfs-" + allocation
        with operation_scope(deadline, guest=self._guest) as bound:
            uid = int(self._guest.ssh("id -u").stdout.strip())
            if uid <= 0:
                raise RuntimeError("the SSHFS fixture requires an ordinary desktop account")
            self._uid = uid
            session = SshfsSession(allocation, root, uid, root + "/projects", root + "/logs",
                                   root + "/full", root + "/denied", root + "/copy-source",
                                   root + "/move-target", root + "/large-source")
            # Retain the allocation before setup starts any process. A failed
            # listener/agent setup must still have independent cleanup custody.
            self._guest.ssh("mkdir -m 700 " + shlex.quote(root))
            identity = self._guest.ssh(
                "python3 -c " + shlex.quote(
                    "import json,os,sys;v=os.lstat(sys.argv[1]);"
                    "print(json.dumps([v.st_dev,v.st_ino]))") + " " + shlex.quote(root))
            self._root_identity = json.loads(identity.stdout)
            self._session = session
            self._source = SshfsSource(self._guest, session)
            self._config_original = self._guest.ssh(
                "cat /home/seedtest/.ssh/config 2>/dev/null | base64 -w0 || true").stdout.strip()
            self._prior_agent = self._guest.ssh(
                "systemctl --user show-environment | sed -n 's/^SSH_AUTH_SOCK=//p'",
                check=False).stdout.strip()
            wrong = self._write_setup(session, bound)
            self._session_started = True
            self._guest.ssh(launch_command(
                "/opt/seeddesk/seeddeskctl", "/opt/seeddesk/seeddesk",
                "/opt/seeddesk/seeddesk-desktop", self._guest.application_ids))
            self._bridge.session_restarted()
        self._source.wrong_host_key = wrong
        return session

    def _put(self, path, text):
        self._guest.ssh(f"printf %s {shlex.quote(text)} > {shlex.quote(path)}")  # atomic-write: exempt every caller reads it only after this ssh returned

    def _write_setup(self, session, deadline):
        root = session.root
        uid = session.uid
        put = self._put
        put(root + "/sftp-relay.py", Path(__file__).with_name("sshfs_sftp.py").read_text())
        self._guest.ssh(
            f"mkdir -p {root}/projects {root}/logs {root}/full {root}/denied /home/seedtest/.ssh; "
            f"chmod 700 {root}; chmod 500 {root}/denied; test ! -e {root}/key; "
            f"sudo mount -t tmpfs -o size=2m,uid={uid},mode=0700 sshfs-fixture-full {root}/full")
        self._guest.ssh(
            f"ssh-keygen -q -t ed25519 -N '' -f {root}/key; "
            f"ssh-keygen -q -t ed25519 -N '' -f {root}/host; "
            f"cp {root}/key.pub {root}/authorized_keys; "
            f"printf original > {root}/projects/note; printf logs > {root}/logs/log")  # atomic-write: exempt setup read over SSHFS only after this ssh returned
        host = self._guest.ssh(f"cut -d ' ' -f 1,2 {root}/host.pub").stdout.strip()
        put(f"{root}/known_hosts",
            f"[127.0.0.1]:{PRIMARY_PORT} {host}\n[127.0.0.1]:{JUMP_PORT} {host}\n")
        server = (
            "ListenAddress 127.0.0.1\n"
            f"HostKey {root}/host\nAuthorizedKeysFile {root}/authorized_keys\n"
            "StrictModes yes\nPasswordAuthentication yes\nKbdInteractiveAuthentication no\n"
            "UsePAM no\nAllowUsers seedtest\nAllowTcpForwarding yes\n"
            "LogLevel VERBOSE\n")
        recipe = self._recipe if self._recipe is not None else selected_guest_recipe()
        programs = {
            "sshd": discover_guest_executable(self._guest, recipe.executable_candidates["sshd"]),
            "sftp_server": discover_guest_executable(self._guest, recipe.executable_candidates["sftp-server"]),
        }
        put(root + "/ssh-programs.json", json.dumps(programs))
        for port in (PRIMARY_PORT, JUMP_PORT):
            put(f"{root}/sshd-{port}.template", server + f"Port {port}\nPidFile {root}/sshd-{port}.pid\n")
            self._start_server(root, port, deadline)
        put(f"{root}/hosts.conf", (
            "Host seeddesk-fixture seeddesk-second seeddesk-jump 127.0.0.*\n"
            " HostName 127.0.0.1\n User seedtest\n"
            f" Port {PRIMARY_PORT}\n IdentityFile {root}/key\n IdentityAgent none\n"
            " IdentitiesOnly yes\n StrictHostKeyChecking yes\n"
            f" UserKnownHostsFile {root}/known_hosts\n"
            "Host seeddesk-via-jump\n HostName 127.0.0.1\n User seedtest\n"
            f" Port {JUMP_PORT}\n ProxyJump seeddesk-jump\n IdentityFile {root}/key\n"
            " IdentityAgent none\n IdentitiesOnly yes\n StrictHostKeyChecking yes\n"
            f" UserKnownHostsFile {root}/known_hosts\nHost *\n"
            f'Match exec "touch {root}/match-executed; false"\n'))
        self._guest.ssh(
            f"ssh-keygen -q -t ed25519 -N {shlex.quote(KEY_PASSPHRASE)} -f {root}/encrypted-key; "
            f"cat {root}/encrypted-key.pub >> {root}/authorized_keys; "  # atomic-write: exempt sshd reads it only at a later connection; none during setup
            f"ssh-keygen -q -t ed25519 -N '' -f {root}/wrong-host")
        wrong = self._guest.ssh(f"cut -d ' ' -f 1,2 {root}/wrong-host.pub").stdout.strip()
        put(f"{root}/wrong-known-hosts", f"[127.0.0.1]:{PRIMARY_PORT} {wrong}\n")
        put(f"{root}/unknown-hosts", "")
        # First obtained values win in OpenSSH; host-key exceptions precede the
        # common block, just as real configurations must do.
        authentication = (
            f"Host seeddesk-new-host\n StrictHostKeyChecking ask\n UserKnownHostsFile {root}/unknown-hosts\n"
            f"Host seeddesk-changed-host\n UserKnownHostsFile {root}/wrong-known-hosts\n"
            "Host seeddesk-password seeddesk-encrypted seeddesk-new-host seeddesk-changed-host seeddesk-agent\n"
            f" HostName 127.0.0.1\n User seedtest\n Port {PRIMARY_PORT}\n"
            f" UserKnownHostsFile {root}/known_hosts\n"
            "Host seeddesk-password\n PubkeyAuthentication no\n PreferredAuthentications password\n"
            " StrictHostKeyChecking yes\n"
            f"Host seeddesk-encrypted\n IdentityFile {root}/encrypted-key\n IdentityAgent none\n"
            " IdentitiesOnly yes\n StrictHostKeyChecking yes\n"
            f"Host seeddesk-new-host\n IdentityFile {root}/key\n IdentityAgent none\n IdentitiesOnly yes\n"
            f"Host seeddesk-changed-host\n IdentityFile {root}/key\n IdentityAgent none\n"
            " IdentitiesOnly yes\n StrictHostKeyChecking yes\n"
            "Host seeddesk-agent\n IdentityFile none\n PreferredAuthentications publickey\n"
            " StrictHostKeyChecking yes\nHost *\n")
        put(f"{root}/authentication.conf", authentication)
        put("/home/seedtest/.ssh/config", f"Include {root}/authentication.conf {root}/hosts.conf\n")
        # The login agent lives outside every application's private /tmp, and
        # the service reads it at each actual connection creation.
        agent_socket = f"{root}/agent.sock"
        agent = self._new_process(AGENT, (root, str(deadline.remaining)))
        self._processes.append(agent)
        agent.start(deadline=deadline)
        reply = agent.read(deadline=deadline)
        if (type(reply) is not dict or set(reply) != {"agent", "socket"}
                or reply["socket"] != agent_socket or not self._birth_record(reply["agent"])):
            raise RuntimeError("the SSH agent did not publish its exact listening socket")
        self._process_births.append(reply["agent"])
        agent.acknowledge(deadline=deadline)
        self._guest.ssh(
            f"SSH_AUTH_SOCK={agent_socket} ssh-add {root}/key; "
            f"systemctl --user set-environment SSH_AUTH_SOCK={agent_socket}")
        return wrong

    def _new_process(self, source, argv):
        from .guest_probe_process import GuestProbeProcess
        return GuestProbeProcess(self._guest, None, source, argv)

    @staticmethod
    def _birth_record(value):
        return (type(value) is dict and set(value) == {"pid", "birth"}
                and type(value["pid"]) is int and value["pid"] > 1
                and type(value["birth"]) is int and value["birth"] >= 0)

    @staticmethod
    def _unsigned(value):
        return type(value) is int and value >= 0

    @staticmethod
    def _hex(value, length=None):
        return (type(value) is str and bool(value) and len(value) % 2 == 0
                and (length is None or len(value) == length)
                and all(character in "0123456789abcdef" for character in value))

    @classmethod
    def _write_record(cls, value):
        return (type(value) is dict and set(value) == {"request", "offset", "length", "sha256"}
                and cls._unsigned(value["request"]) and value["request"] <= 0xffffffff
                and cls._unsigned(value["offset"]) and value["offset"] <= 0xffffffffffffffff
                and type(value["length"]) is int and value["length"] > 0
                and cls._hex(value["sha256"], 64))

    @classmethod
    def _transfer_record(cls, value):
        if (type(value) is not dict or set(value) != {
                "allocation", "owner", "server", "scope", "open_request", "path", "handle", "held",
                "server_stopped", "last_write", "forwarded_writes", "completed_writes",
                "completed_bytes", "closed", "close_request"}):
            return False
        scope = value["scope"]
        return (cls._hex(value["allocation"], 32)
                and cls._birth_record(value["owner"]) and cls._birth_record(value["server"])
                and type(scope) is dict and set(scope) == {"unit", "invocation", "cgroup"}
                and all(type(item) is str and bool(item) for item in scope.values())
                and cls._unsigned(value["open_request"]) and value["open_request"] <= 0xffffffff
                and type(value["path"]) is str and bool(value["path"])
                and cls._hex(value["handle"])
                and (value["held"] is None or cls._write_record(value["held"]))
                and (value["last_write"] is None or cls._write_record(value["last_write"]))
                and type(value["server_stopped"]) is bool and type(value["closed"]) is bool
                and all(cls._unsigned(value[key]) for key in (
                    "forwarded_writes", "completed_writes", "completed_bytes"))
                and (value["close_request"] is None or cls._unsigned(value["close_request"])
                     and value["close_request"] <= 0xffffffff))

    @classmethod
    def _digest_record(cls, value):
        return (type(value) is dict and set(value) == {"size", "sha256"}
                and cls._unsigned(value["size"]) and cls._hex(value["sha256"], 64))

    def _start_server(self, root, port, deadline):
        self._guest.ssh("sudo mkdir -p " + shlex.quote((self._recipe if self._recipe is not None else selected_guest_recipe()).ssh_runtime_directory))
        owner = self._new_process(LISTENER, (root, str(port), str(deadline.remaining)))
        self._processes.append(owner)
        self._servers[port] = {"process": owner}
        owner.start(deadline=deadline)
        reply = owner.read(deadline=deadline)
        scope = {"unit": owner.unit, "invocation": owner.identity["invocation"],
                 "cgroup": "/system.slice/" + owner.unit}
        if (type(reply) is not dict or set(reply) != {"listener", "port", "scope"}
                or not same_receipt(reply["scope"], scope) or not same_receipt(reply["port"], port)
                or not self._birth_record(reply["listener"])):
            raise RuntimeError("the SSH listener did not publish its exact owned socket")
        self._servers[port].update(reply)
        self._process_births.append(reply["listener"])
        owner.acknowledge(deadline=deadline)

    def require_session(self, session):
        self._require_session_of(
            session, SshfsSession, "this SSHFS session is not the live fixture allocation",
            extra_missing=self._source is None,
        )
        return self._source

    def _live(self):
        self._token.check()
        if self._session is None or self._source is None or self._retired:
            raise StaleObservation("the SSHFS fixture is not an active allocation")
        return self._source

    def _await(self, deadline, label, sample):
        """Only read again: this loop never dispatches a physical action."""
        return await_value(deadline, label, sample, interval=0.2, cap_interval=True)

    def await_service(self, session, *, deadline):
        source = self.require_session(session)
        with operation_scope(deadline, guest=self._guest) as bound:
            def listing():
                try:
                    source.call("list", bound)
                except RuntimeError:
                    return None
                return True
            self._await(bound, "the fresh session's network-locations service", listing)

    def display_observed(self, session):
        """Private experiment completion, not a public fixture capability."""
        self.require_session(session)
        if not self._session_started or self._display_ready:
            raise RuntimeError("the SSHFS VT observation is not a fresh setup transition")
        self._display_ready = True

    def restart_session(self, session, *, deadline):
        self.require_session(session)
        with operation_scope(deadline, guest=self._guest):
            self._guest.ssh("sudo " + TRUSTED_CONTROLLER_PATH + " stop")
            self._session_started = False
            self._display_ready = False
            self._windows.clear()
            self._early = None
            await_parallel_login_active(self._guest, deadline)
            self._guest.ssh(launch_command(
                "/opt/seeddesk/seeddeskctl", "/opt/seeddesk/seeddesk",
                "/opt/seeddesk/seeddesk-desktop", self._guest.application_ids))
            self._session_started = True
            self._bridge.session_restarted()
            # The runner forgot every receiver with the session it belonged to;
            # what this fixture registered before is gone with it, and a
            # retirement that named it later would be retiring nothing.
            self._references.clear()


    def _window(self, window, deadline, *, live=True):
        self._live()
        return self._require_owned_window(
            window, deadline, live=live,
            not_owned_message="SSHFS did not allocate this native window",
            closed_message="the allocated SSHFS window has closed",
        )

    def owned_window(self, window, deadline):
        return self._window(window, deadline)

    def retain_window(self, window, *, deadline):
        self._live()
        if type(window) is not WindowRef or window in self._windows:
            raise StaleObservation("SSHFS requires a newly acquired native window")
        window.instance.check(self._guest)
        self._bridge.require_native(window.instance, deadline=deadline)
        if window.instance.window is None or window.instance.client_process is None:
            raise RuntimeError("an SSHFS launch has no mapped window and native client birth")
        # These references restrict this fixture's operations; process signal
        # authority and births remain solely in the shared native tracker.
        self._windows.append(window)

    def _require_display(self):
        if not self._display_ready:
            raise RuntimeError("an SSHFS launch requires its completed physical VT fence")

    def launch_early_terminal(self, session, *, deadline):
        self.require_session(session)
        self._require_display()
        if self._early is not None:
            raise RuntimeError("the pre-existing terminal was already launched for this session")
        root = session.root
        with operation_scope(deadline, guest=self._guest) as bound:
            terminal = self._bridge.new_terminal(bound)
            self.retain_window(terminal, deadline=bound)
            pidfile = root + "/early-terminal.pid"
            self._bridge.submit_terminal(terminal, "echo $$ > " + shlex.quote(pidfile), pidfile, deadline=bound)
            birth = json.loads(self._guest.ssh(
                "python3 -c " + shlex.quote(PROCESS_BIRTH) + " " + shlex.quote(pidfile)).stdout)
            self._early = (int(birth["pid"]), int(birth["birth"]))
        return terminal

    def _menu_launch(self, session, label, application, deadline):
        self.require_session(session)
        self._require_display()
        with operation_scope(deadline, guest=self._guest) as bound:
            instance = self._bridge.menu_entry(label, application, True, deadline=bound)
            window = WindowRef(instance)
            self.retain_window(window, deadline=bound)
            return window

    def launch_explorer(self, session, *, deadline):
        return self._menu_launch(session, "file explorer", "file-explorer", deadline)

    def launch_notepad(self, session, *, deadline):
        return self._menu_launch(session, "notepad", "notepad", deadline)

    def closed_window(self, window, *, deadline):
        self._close_owned_window(
            window, deadline,
            still_mapped_message="the owned SSHFS window is still mapped",
            check_window=lambda w, d: self._window(w, d, live=False),
        )



    def start_directory_chooser(self, terminal, connection, *, deadline):
        """
        Starts the FileChooser client inside the terminal's launch so it inherits the broker-tracked
        process tree, D-Bus address, and mount namespace.
        The resulting File Explorer window is acquired by the same submission.
        """
        self._live()
        instance = self._window(terminal, deadline)
        if instance.application != "seedterm":
            raise TypeError("the chooser client runs inside an owned terminal")
        if type(connection) is not SshfsConnection or connection.local_path is None:
            raise TypeError("the chooser needs a mounted saved location to open in")
        nonce = uuid.uuid4().hex
        state = f"/run/user/{self._uid}/seeddesk-portal-vm-{nonce}.json"
        log, marker = state + ".log", state + ".launched"
        script = f"/home/seedtest/seeddesk-portal-client-{nonce}.sh"
        with operation_scope(deadline, guest=self._guest) as bound:
            invoked = ('/opt/seeddesk/portal-client --address "$DBUS_SESSION_BUS_ADDRESS" --state '
                       + shlex.quote(state) + " file-chooser --directory --current-folder "
                       + shlex.quote(connection.local_path))
            self._put(script, invoked + " > " + shlex.quote(log) + " 2>&1 &\nprintf started > "
                      + shlex.quote(marker + ".new") + "\nmv -- " + shlex.quote(marker + ".new")
                      + " " + shlex.quote(marker) + "\n")
            result = self._bridge.submit_terminal(
                terminal, ". " + shlex.quote(script), marker, deadline=bound,
                launch=NewApplication("file-explorer"))
            if len(result.evidence.windows) != 1:
                raise RuntimeError("the chooser question did not retain its one canonical window")
            window = result.evidence.windows[0]
            self.retain_window(window, deadline=bound)
            portal = PortalSource(self._guest, state, log, instance, codec=PortalCodec.FILE_CHOOSER)
            reference = ReceiverRef("sshfs-chooser", nonce, nonce, "file-chooser-v1", self._token, terminal)

            def read(budget):
                value = portal.read(budget)
                return None if value is None else ReceiverObservation(reference, 0, value)

            self._receivers.register(reference, read)
            self._references.append(reference)
            return SshfsChooser(reference, window)

    def await_chooser_settled(self, chooser, *, deadline):
        """Sample frames until the chooser is drawn without the shade it
        settles under: no published observation carries the settle."""
        self._live()
        if type(chooser) is not SshfsChooser or chooser.window.instance.window is None:
            raise TypeError("only a started directory chooser settles here")
        await_window_drawn_unshaded(self._guest, chooser.window.instance.window,
                                    "sshfs-chooser-settled", deadline_seconds=deadline.remaining)


    def hosts(self, session, *, deadline):
        return self.require_session(session).hosts(deadline)

    def assert_passive(self, session, *, deadline):
        self.require_session(session)
        root = session.root
        with operation_scope(deadline, guest=self._guest):
            quiet = self._guest.ssh(
                f"test ! -e {root}/match-executed && ! sudo grep -Eq 'Connection from|Accepted ' "
                f"{root}/sshd-*.log", check=False)
            if quiet.returncode != 0:
                raise RuntimeError("passive discovery executed SSH configuration or contacted a server")

    def save(self, connection, server, folder, *, connect, read_only=False,
             on_session_start=False, deadline):
        source = self._live()
        if type(connection) is not SshfsConnection:
            raise TypeError("a saved location requires its finite connection identity")
        location = {"id": connection.location_id, "name": connection.name, "server": server,
                    "folder": folder, "read_only": read_only, "on_session_start": on_session_start}
        reply = source.call("save", deadline, location=location, connect=connect)
        if reply.get("error") is not None:
            raise RuntimeError("the owned save was refused: " + str(reply["error"]))

    def service_connect(self, location_id, *, deadline):
        reply = self._live().call("connect", deadline, id=location_id)
        if reply.get("error") is not None:
            raise RuntimeError("the owned connect was refused: " + str(reply["error"]))

    def service_disconnect(self, location_id, *, deadline):
        self._live().call("disconnect", deadline, id=location_id)

    def forget(self, location_id, *, expect_refused=False, deadline):
        reply = self._live().call("forget", deadline, id=location_id)
        refused = reply.get("error") is not None
        if refused != expect_refused:
            raise RuntimeError(
                f"forget refusal was {refused}, expected {expect_refused}: {reply.get('error')!r}")

    def await_state(self, location_id, state, *, deadline):
        source = self._live()
        if type(state) is not SshfsConnectionState:
            raise TypeError("connection state must use the declared enum")
        with operation_scope(deadline, guest=self._guest) as bound:
            def reached():
                view = source.view(location_id, bound)
                if (location_id == FOREIGN_LOCATION and self._foreign is not None
                        and state is SshfsConnectionState.UNAVAILABLE and view is not None):
                    actual = parse_state(view["state"])
                    if actual is SshfsConnectionState.CONNECTED:
                        raise RuntimeError("the occupied UUID target was not refused: occupied path "
                                           + self._foreign[1] + ", returned path " + str(view["local_path"]))
                    if (actual is SshfsConnectionState.UNAVAILABLE
                            and "Another filesystem occupies this folder. It has been left alone." not in view["detail"]):
                        raise RuntimeError("the foreign target did not cause the expected collision refusal: " + view["detail"])
                if view is not None and parse_state(view["state"]) is state:
                    return connection_of(view)
                return None
            return self._await(bound, "the connection state " + state.value, reached)

    def await_question(self, location_id, *, deadline):
        source = self._live()
        with operation_scope(deadline, guest=self._guest) as bound:
            def asked():
                view = source.view(location_id, bound)
                question = None if view is None else view.get("question")
                if question is None:
                    return None
                if (type(question) is not dict or type(question.get("serial")) is not int
                        or type(question.get("confirmation")) is not bool
                        or type(question.get("text")) is not str):
                    raise RuntimeError("the service published an invalid authentication question")
                # The text is OpenSSH's own prompt; only its public shape is retained.
                return SshfsQuestion(location_id, question["serial"], question["confirmation"],
                                     "SHA256:" in question["text"])
            return self._await(bound, "an authentication question", asked)

    def assert_no_question(self, location_id, *, deadline):
        view = self._live().view(location_id, deadline)
        if view is None:
            raise RuntimeError("the location is not saved")
        if view.get("question") is not None:
            raise RuntimeError("the connection unexpectedly asks an authentication question")

    def refusal(self, location_id, refusal, *, deadline):
        source = self._live()
        if type(refusal) is not SshfsRefusal:
            raise TypeError("SSHFS refusals use the declared finite refusal type")
        nonce = uuid.uuid4().hex
        reference = ReceiverRef("sshfs", self._session.allocation + ":refusal:" + location_id
                                + ":" + refusal.name + ":" + nonce, nonce, "sshfs-refusal-v1", self._token)

        def read(bound):
            self._live()
            view = source.view(location_id, bound)
            if view is None:
                return ReceiverObservation(reference, 0, {"matches": False})
            detail = view.get("detail")
            explained = type(detail) is str and refusal.value in detail
            state = parse_state(view["state"])
            # BUSY reflects an in-use mount rather than server health, so a disconnect while the
            # server is unresponsive may arrive after health checks mark it UNAVAILABLE.
            # The other two refusals require UNAVAILABLE.
            expected_states = {
                SshfsRefusal.BUSY: (SshfsConnectionState.CONNECTED, SshfsConnectionState.UNAVAILABLE),
                SshfsRefusal.HELPER_ENDED: (SshfsConnectionState.UNAVAILABLE,),
                SshfsRefusal.CHANGED_HOST_KEY: (SshfsConnectionState.UNAVAILABLE,),
            }[refusal]
            matched = explained and state in expected_states
            if refusal is SshfsRefusal.CHANGED_HOST_KEY:
                matched = matched and view.get("question") is None
            return ReceiverObservation(reference, 0, {"matches": matched})

        self._receivers.register(reference, read)
        self._references.append(reference)
        return reference

    def _mounted_view(self, location_id, deadline):
        view = self._live().view(location_id, deadline)
        if view is None:
            raise RuntimeError("the location is not saved")
        return view

    def bind_mount(self, location_id, *, deadline):
        view = self._mounted_view(location_id, deadline)
        if view.get("mount_identity") is None:
            raise RuntimeError("the location has no owned FUSE mount to bind")
        self._mounts[location_id] = view["mount_identity"]
        return connection_of(view)

    def mount_reused(self, location_id, connection, *, deadline):
        if location_id not in self._mounts:
            raise RuntimeError("the location's mount was never bound")
        view = self._mounted_view(location_id, deadline)
        if view.get("mount_identity") != self._mounts[location_id]:
            raise RuntimeError("the saved location's mount was replaced or lost")
        if (type(connection) is not SshfsConnection or connection.location_id != location_id
                or connection.local_path is not None and view.get("local_path") != connection.local_path):
            raise RuntimeError("the saved location's local path changed")


    def mount_absent(self, location_id, *, deadline):
        if self._mounted_view(location_id, deadline).get("mount_identity") is not None:
            raise RuntimeError("SeedDesk adopted a mount it does not own")

    def _helpers(self, location_id, deadline, *, kill=False):
        request = {"location": location_id, "kill": kill, "relay": self._session.root + "/sftp-relay.py"}
        with operation_scope(deadline, guest=self._guest):
            found = json.loads(self._guest.ssh(
                "sudo python3 -c " + shlex.quote(HELPER_SCAN) + " "
                + shlex.quote(json.dumps(request, separators=(",", ":")))).stdout)
        if type(found) is not list or any(not self._birth_record(identity) for identity in found):
            raise RuntimeError("the helper scan returned no process list")
        return found




    def _matches(self, effect, deadline):
        if effect is SshfsEffect.FOREIGN_KEPT:
            if self._foreign is None:
                raise RuntimeError("no foreign mount was planted")
            namespace, path = self._foreign
            with operation_scope(deadline, guest=self._guest):
                kept = self._guest.ssh(
                    "sudo nsenter --mount=" + shlex.quote(namespace) + " -- cat "
                    + shlex.quote(path + "/kept"), check=False)
            return kept.returncode == 0 and kept.stdout == "foreign-original"
        return self._source.matches(effect, deadline)

    def effect(self, effect, *, deadline):
        self._live()
        if type(effect) is not SshfsEffect:
            raise TypeError("SSHFS effects use the declared finite effect type")
        nonce = uuid.uuid4().hex
        reference = ReceiverRef("sshfs", self._session.allocation + ":" + effect.value + ":" + nonce,
                                nonce, "sshfs-v1", self._token)

        def read(bound):
            self._live()
            matched = self._matches(effect, bound)
            return None if matched is None else ReceiverObservation(reference, 0, {"matches": matched})

        self._receivers.register(reference, read)
        self._references.append(reference)
        return reference

    def _namespace_run(self, command, deadline):
        if self._early is None:
            raise RuntimeError("the pre-existing terminal was not launched")
        terminal = {"pid": self._early[0], "birth": self._early[1]}
        request = {"terminal": terminal, "command": command, "relay": self._session.root + "/sftp-relay.py"}
        def accept(value):
            if (type(value) is not dict or set(value) != {"terminal", "status", "stdout", "stderr"}
                    or not same_receipt(value["terminal"], terminal) or type(value["status"]) is not int
                    or any(type(value[key]) is not str for key in ("stdout", "stderr"))):
                raise RuntimeError("the namespace run returned no exact process result")
            return value
        with operation_scope(deadline, guest=self._guest) as bound:
            owner = self._new_process(NAMESPACE_RUN, (json.dumps(request),))
            self._processes.append(owner)
            return run_probe_once(owner, bound, accept, "the namespace command did not end")

    def early_terminal(self, check, connection, *, deadline):
        self._live()
        if type(check) is not SshfsNamespaceCheck:
            raise TypeError("namespace checks use the declared finite check type")
        if type(connection) is not SshfsConnection or connection.local_path is None:
            raise TypeError("a namespace check needs the saved location's mount path")
        local = shlex.quote(connection.local_path)
        home_note = shlex.quote(self._session.root.rsplit("/", 1)[1] + "/projects/note")
        command = {
            SshfsNamespaceCheck.READS_NOTE: f'test "$(cat {local}/note)" = original',
            SshfsNamespaceCheck.WRITES_CREATED: f"printf from-terminal > {local}/created",  # atomic-write: exempt the write through the mount is the check; read after it returned its status
            SshfsNamespaceCheck.READS_HOME_NOTE: f'test "$(cat {local}/{home_note})" = original',
            SshfsNamespaceCheck.READS_LOG: f'test "$(cat {local}/log)" = logs',
            SshfsNamespaceCheck.READ_ONLY_REFUSED: f'test "$(cat {local}/log)" = logs && ! touch {local}/refused',
            SshfsNamespaceCheck.DEAD_READ_ENOTCONN: "python3 -c " + shlex.quote(DEAD_READ) + " " + shlex.quote(connection.local_path + "/log"),
            SshfsNamespaceCheck.LOCAL_WRITE_REFUSED: f"! touch {local}/must-not-be-local",
        }[check]
        result = self._namespace_run(command, deadline)
        if result["status"] != 0:
            raise RuntimeError(f"the pre-existing terminal did not prove it {check.value}: "
                               f"{result['stderr'].strip()[-512:]!r}")

    def notice_mentions(self, window, notice, *, deadline):
        instance = self._window(window, deadline)
        if type(notice) is not SshfsNotice:
            raise TypeError("notices use the declared finite notice type")
        with operation_scope(deadline, guest=self._guest) as bound:
            def shown():
                nodes = inventory_controls(self._guest, instance.application,
                                           window=instance.window, within_seconds=bound.remaining)
                status = [node for node in nodes if node.get("control_id") == "browser-status-message"]
                if len(status) > 1:
                    raise RuntimeError("the browser repeats its status message")
                if not status or notice.value not in str(status[0].get("label", "")):
                    return None
                return True
            self._await(bound, "the browser mentioning " + repr(notice.value[:40]), shown)

    def attention_mentions(self, window, notice, *, deadline):
        """Checks the attention dialog text while open; once dismissed, a listing refresh on a dead
        mount overwrites the browser status line with its own error within seconds.
        """
        instance = self._window(window, deadline)
        if type(notice) is not SshfsNotice:
            raise TypeError("notices use the declared finite notice type")
        with operation_scope(deadline, guest=self._guest) as bound:
            def shown():
                nodes = inventory_controls(self._guest, instance.application,
                                           window=instance.window, within_seconds=bound.remaining)
                dialogs = {index for index, node in enumerate(nodes)
                           if node.get("role") == "dialog" and node.get("label") == ATTENTION_TITLE}
                if len(dialogs) != 1:
                    return None
                inside = set(dialogs)
                grew = True
                while grew:
                    grew = False
                    for index, node in enumerate(nodes):
                        if index not in inside and node.get("parent") in inside:
                            inside.add(index)
                            grew = True
                if any(notice.value in str(nodes[index].get("label", ""))
                       for index in inside - dialogs):
                    return True
                return None
            self._await(bound, "the attention dialog mentioning " + repr(notice.value[:40]), shown)


    def prepare_copy_source(self, session, *, deadline):
        self.require_session(session)
        source, root = session.copy_source, session.root
        with operation_scope(deadline, guest=self._guest):
            self._guest.ssh(f"mkdir -p {source} {session.move_target}; printf from-ui > {source}/copied.txt; "  # atomic-write: exempt copied by the UI only after this ssh returned
                            f"ln -s copied.txt {source}/link")
            raw = ("import os; fd = os.open(" + repr((source + "/").encode() + b"raw-\xff")
                   + ", os.O_WRONLY|os.O_CREAT|os.O_EXCL, 0o600); os.write(fd, b'raw'); os.close(fd)")
            self._guest.ssh("python3 -c " + shlex.quote(raw))
            self._guest.ssh(f"test -d {root}/move-target")

    def prepare_drag_source(self, session, *, deadline):
        self.require_session(session)
        with operation_scope(deadline, guest=self._guest):
            self._guest.ssh(f"printf drag-original > {session.copy_source}/drag-source.txt")  # atomic-write: exempt dragged by the UI only after this ssh returned

    def prepare_rename_target(self, connection, *, deadline):
        self._live()
        projects = self._session.projects
        with operation_scope(deadline, guest=self._guest):
            self._guest.ssh(f"mkdir -p {projects}/rename-target; touch {projects}/rename-target/destination-marker")

    def prepare_remote_alias(self, session, connection, *, deadline):
        self.require_session(session)
        if type(connection) is not SshfsConnection or connection.local_path is None:
            raise TypeError("a remote alias needs the saved location's mount path")
        alias = session.root + "/remote-alias"
        with operation_scope(deadline, guest=self._guest):
            self._guest.ssh(f"ln -s {shlex.quote(connection.local_path)} {shlex.quote(alias)}")
        return alias




    def _await_retired(self, identity, deadline):
        # Cleanup never executes a program from the fixture path: its inode
        # may already have been replaced, which final file restoration refuses.
        command = "sudo python3 -c " + shlex.quote(RETIRED_BIRTH) + " " + shlex.quote(json.dumps(identity))
        def gone():
            return True if json.loads(self._guest.ssh(command).stdout)["retired"] else None
        self._await(deadline, "the exact SSHFS process retirement", gone)

    def plant_foreign_mount(self, session, connection, *, deadline):
        self.require_session(session)
        if self._foreign is not None:
            raise RuntimeError("a foreign mount was already planted")
        identity = self._mounts.get(connection.location_id) if type(connection) is SshfsConnection else None
        if identity is None or connection.local_path is None:
            raise TypeError("the foreign mount is planted beside a bound owned mount")
        uid = session.uid
        path = f"{locations.resolve('SESSION_FILESYSTEMS_DIRECTORY')}/{uid}/{FOREIGN_LOCATION}"
        with operation_scope(deadline, guest=self._guest):
            broker = int(self._guest.ssh("/opt/seeddesk/account-session show -p MainPID --value").stdout.strip())
            if broker <= 1:
                raise RuntimeError("the fixture broker has no process")
            request = {"broker": broker, "uid": uid, "identity": identity, "path": connection.local_path}
            source = json.loads(self._guest.ssh(
                "sudo python3 -c " + shlex.quote(SOURCE_NAMESPACE) + " "
                + shlex.quote(json.dumps(request, separators=(",", ":")))).stdout)
            atomic_file.write_text(self._guest.work / "sshfs-source-mountinfo.txt", "\n".join(source["mountinfo"]) + "\n")
            enter = "sudo nsenter --mount=" + shlex.quote(source["namespace"]) + " --"
            self._foreign = (source["namespace"], path)
            self._foreign_created = True
            self._guest.ssh(f"{enter} mkdir {shlex.quote(path)}; {enter} mount -t tmpfs -o size=1m,mode=0755 "
                            f"sshfs-foreign-fixture {shlex.quote(path)}; {enter} sh -c "
                            + shlex.quote("printf foreign-original > " + path + "/kept"))
        return SshfsConnection(FOREIGN_LOCATION, "Foreign occupied path", path)

    def remove_foreign_mount(self, session, *, deadline):
        self.require_session(session)
        if self._foreign is None or not self._foreign_created:
            raise RuntimeError("no planted foreign mount to remove")
        namespace, path = self._foreign
        with operation_scope(deadline, guest=self._guest):
            self._guest.ssh("sudo nsenter --mount=" + shlex.quote(namespace) + " -- umount " + shlex.quote(path))
        self._foreign_created = False









    def reload_candidate(self, outcome, deadline):
        """A copy of the running desktop generation for the experiment to stage."""
        self._live()
        if type(outcome) is not SshfsReload or outcome in self._reloads:
            raise ValueError("each declared SSHFS reload outcome may be staged once")
        self._reloads.add(outcome)
        path = self._session.root + "/seeddesk-desktop-" + outcome.value
        applications = generation_application_arguments("/opt/seeddesk/seeddesk-desktop",
                                                        self._guest.application_ids)
        with operation_scope(deadline, guest=self._guest):
            self._guest.ssh(copy_installed_executable("/opt/seeddesk/seeddesk-desktop", path)
                            + " && printf sshfs-" + outcome.value + " >> " + shlex.quote(path))
        return path, applications

    def require_unsaved(self, session, name, deadline):
        if self.require_session(session).named(name, deadline) is not None:
            raise RuntimeError("a location named " + repr(name) + " is already saved")

    def await_saved(self, session, name, server, folder, deadline):
        """The service listing the form's exact new location; its connection may still follow."""
        source = self.require_session(session)

        def saved():
            view = source.named(name, deadline)
            if view is None:
                return None
            location = view["location"]
            if location.get("server") != server or location.get("folder", "") != folder:
                raise RuntimeError("the saved location does not carry the typed server and folder")
            return connection_of(view)
        return self._await(deadline, "the service listing the saved location " + repr(name), saved)

    def capture_failure(self, error, *, deadline):
        """Retain the frame, inventory, non-secret service reply and server logs before teardown."""
        self._token.check()
        root = self._session.root if self._session is not None else None
        # Preserve admitted terminal failures even when setup stopped before a
        # desktop or service existed. Never copy a probe's arbitrary payload.
        probes = [
            {key: owner.terminal.get(key) for key in (
                "allocation", "invocation", "pid", "start_ticks", "sequence", "state", "success", "failure")}
            for owner in self._processes if type(getattr(owner, "terminal", None)) is dict
        ]
        def capture_source(diagnostics):
            if self._source is not None:
                diagnostics["connections"] = self._source.connections(deadline)
                # What each effect last saw on the server's filesystem: an
                # effect wait that expired is explained by its last sample.
                diagnostics["effects"] = self._source.last_samples
        def capture_logs(_diagnostics):
            evidence = self._guest.ssh(
                f"sudo tail -c 32768 {root}/sshd-{PRIMARY_PORT}.log {root}/sshd-{JUMP_PORT}.log {root}/agent.log"
                if root else "true", check=False)
            atomic_file.write_text(self._guest.work / "sshfs-fixture-state.txt", evidence.stdout + evidence.stderr)
        capture_failure_diagnostics(
            self._guest, error, deadline,
            diagnostics_file="sshfs-diagnostics.json",
            frame_prefix="sshfs-failure-before-cleanup",
            ui_file="sshfs-failure-ui.json",
            initial={"probes": probes},
            capture_frame=settle_frame,
            capture_ui=semantic_ui_inventory,
            extra_steps=(
                ("sshfs fixture state unavailable", capture_source),
                ("sshfs fixture logs unavailable", capture_logs),
            ),
        )


    def retire_dependents(self, *, deadline):
        deadline.check("retiring SSHFS dependent resources")
        # The disposable session's broker stays available until native launches
        # have been sampled and retired by the runner; nothing to end here.

    def restore_resources(self, *, deadline):
        self._check_not_retired("the SSHFS fixture was already retired")
        failures = []
        native_ended = False
        with operation_scope(deadline, guest=self._guest) as bound:
            try:
                self._bridge.require_native_retired()
                native_ended = True
            except Exception as error:
                failures.append(error)
            # Every allocation gets a cleanup attempt, including one
            # whose start or readiness publication failed.
            process_failures = retire_owners(self._processes, bound, reserve=1, force=True, catch=Exception)
            for identity in self._process_births:
                try:
                    self._await_retired(identity, bound)
                except Exception as error:
                    process_failures.append(error)
            failures.extend(process_failures)
            try:
                if self._session_started:
                    # Exact retained process owners retire independently of
                    # observation authority. This controller action instead
                    # targets the current session and needs its live epoch.
                    self._token.check()
                    self._guest.ssh("sudo " + TRUSTED_CONTROLLER_PATH + " stop")
                    self._session_started = False
                    self._guest.ssh(
                        "/opt/seeddesk/seeddeskctl stage --desktop /opt/seeddesk/seeddesk-desktop "
                        "--renderer /opt/seeddesk/seeddesk-renderer "
                        + self._applications(), check=False)
            except Exception as error:
                failures.append(error)
            try:
                # No failed process retirement or unconfirmed session stop
                # authorises removing files beneath a surviving writer.
                if native_ended and not self._session_started and self._session is not None:
                    if process_failures:
                        raise RuntimeError("an SSHFS fixture process has not retired; retaining its files")
                    if self._root_identity is None:
                        raise RuntimeError(
                            "SSHFS setup ended before its root identity was retained; Guest teardown owns it")
                    request = {
                        "root": self._session.root, "identity": self._root_identity,
                        "config": self._config_original,
                        "config_path": self._config_path}
                    answer = json.loads(self._guest.ssh(
                        "python3 -c " + shlex.quote(RETIRE) + " "
                        + shlex.quote(json.dumps(request, separators=(",", ":")))).stdout)
                    if answer.get("failures"):
                        raise RuntimeError("; ".join(answer["failures"]))
                    self._restore_agent_environment()
                    self._unmount_and_remove(bound)
            except Exception as error:
                failures.append(error)
            retire_receivers(self._receivers, self._references, failures)
        raise_cleanup_failures(failures, note_prefix="another SSHFS retirement failed: ")
        self._retired = True

    def _restore_agent_environment(self):
        if self._prior_agent:
            self._guest.ssh(
                "systemctl --user set-environment SSH_AUTH_SOCK=" + shlex.quote(self._prior_agent),
                check=False)
        else:
            self._guest.ssh("systemctl --user unset-environment SSH_AUTH_SOCK", check=False)

    def _unmount_and_remove(self, deadline):
        root = self._session.root
        # Only verified fixture mounts and the allocation tree are removed. A
        # still-associated FUSE mount defers to disposable Guest teardown.
        self._guest.ssh(f"sudo umount {root}/full", check=False)
        self._guest.ssh(f"rm -rf {shlex.quote(root)}", check=False)

    def _applications(self):
        return generation_application_arguments(
            "/opt/seeddesk/seeddesk-desktop", self._guest.application_ids)
