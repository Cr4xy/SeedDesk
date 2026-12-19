"""Owns one real LightDM login after console account setup: AccountBrokerOwner owns shared setup,
state, identity, and operation-24 restart assertions, while LightDM owns PAM opening and greeter
return.
"""
from __future__ import annotations

import json
import re
import shlex

import atomic_file

from .account_broker_owner import AccountBrokerOwner
from .causal_wait import await_condition
from .core import require
from .display_manager_packages import case_packages
from .guest_bus import registered_connection_program
from .guest_recipes import selected_guest_recipe
from .operation import operation_scope
from .held_clock import real_limits


_LIGHTDM_LOG = r'''
import json, os, stat, subprocess
pid = subprocess.check_output(['systemctl', 'show', 'lightdm.service', '-p', 'MainPID', '--value'], text=True).strip()
try:
    fd = os.open('/var/log/lightdm/lightdm.log', os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK)
except FileNotFoundError:
    text = ''  # Startup has not published a log; it is not an exit observation.
else:
    with os.fdopen(fd, 'rb') as source:
        info = os.fstat(source.fileno())
        if not stat.S_ISREG(info.st_mode) or info.st_uid != 0 or info.st_mode & 0o022:
            raise RuntimeError('the LightDM log is not a protected regular file')
        text = source.read(262144).decode(errors='replace')
print(json.dumps({'main_pid': int(pid), 'log': text}))
'''


def _failed_autologin(log, main_pid):
    # LightDM truncates this log on start. Require its own startup PID so a
    # stale log from a preceding invocation cannot end this observation.
    if main_pid <= 1 or not re.search(r'Starting Light Display Manager[^\n]*\bPID=' + str(main_pid) + r'\b', log):
        return None
    for pid in re.findall(r"Session pid=(\d+): Started with service 'lightdm-autologin', username 'seedtest'", log):
        status = re.search(r'Session pid=' + pid + r': Exited with return value ([1-9][0-9]*)\b', log)
        if status:
            return {'session_pid': int(pid), 'exit_status': int(status[1]), 'main_pid': main_pid}
    return None


def login_evidence_command():
    # Failure-only, regular-file reads. These are stock configuration paths,
    # not a distribution selector or a replacement PAM/session wrapper.
    script = r'''
import json, os, stat
paths = ['/home/seedtest/.xsession-errors', '/etc/lightdm/lightdm.conf',
    '/etc/lightdm/lightdm.conf.d/90-seeddesk-vm.conf', '/etc/lightdm/Xsession', '/etc/X11/Xsession',
    '/usr/share/wayland-sessions/seeddesk.desktop', '/etc/pam.d/lightdm',
    '/etc/pam.d/lightdm-autologin', '/etc/pam.d/system-local-login', '/etc/pam.d/system-login',
    '/etc/pam.d/system-auth', '/etc/pam.d/common-auth', '/etc/pam.d/common-account',
    '/etc/pam.d/common-session', '/etc/pam.d/common-session-noninteractive']
evidence = {}
for path in paths:
    try:
        fd = os.open(path, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK)
        with os.fdopen(fd, 'rb') as source:
            info = os.fstat(source.fileno())
            if not stat.S_ISREG(info.st_mode):
                raise RuntimeError('not a regular file')
            source.seek(max(0, info.st_size - 8192))
            evidence[path] = {'size': info.st_size, 'uid': info.st_uid,
                'truncated': info.st_size > 8192, 'text': source.read(8192).decode(errors='replace')}
    except (OSError, RuntimeError) as error:
        evidence[path] = {'unavailable': str(error)}
print(json.dumps(evidence))
'''
    return shlex.join(['sudo', 'python3', '-B', '-c', script]) + ' | head -c 262144'


# Read GTK's actual focus through its accessibility bus. This observer changes
# no widget, supplies no PAM answer and never reads a password value. Its bus
# application must belong to the greeter process in the exact observed scope.
_GREETER_PASSWORD = registered_connection_program() + r'''
import json, os, re, sys, time
from pathlib import Path
from gi.repository import Gio, GLib
uid, leader, allowance = map(int, sys.argv[1:])
end = time.monotonic() + allowance / 1000
scope = Path('/proc', str(leader), 'cgroup').read_text()
peers = []
for path in Path('/proc').iterdir():
    if not path.name.isdecimal():
        continue
    try:
        if (path.stat().st_uid == uid and (path / 'exe').resolve().name == 'lightdm-gtk-greeter'
                and (path / 'cgroup').read_text() == scope):
            peers.append(path)
    except (FileNotFoundError, PermissionError):
        continue
if len(peers) != 1:
    raise RuntimeError('the exact greeter scope has no unique GTK greeter yet')
peer = peers[0]
environment = dict(item.split('=', 1) for item in (peer / 'environ').read_bytes().decode().split('\0') if '=' in item)
users = re.findall(r'Greeter start authentication for (\S+)', Path('/var/log/lightdm/lightdm.log').read_text())
user = users[-1] if users else None
os.setgroups([])
os.setgid(peer.stat().st_gid)
os.setuid(uid)
def milliseconds():
    remaining = int((end - time.monotonic()) * 1000)
    if remaining <= 0:
        raise RuntimeError('the greeter observation exhausted its scenario deadline')
    return remaining
def connect(address):
    # A connection of its own, registered by a Hello within the scenario's
    # deadline: GDBus's own registration says Hello under its 25-second default.
    bus, _ = registered_connection(address, milliseconds())
    return bus
def call(bus, name, path, interface, method, arguments=None):
    return bus.call_sync(name, path, interface, method, arguments, None, Gio.DBusCallFlags.NONE, milliseconds(),
                         None).unpack()
session = connect(environment['DBUS_SESSION_BUS_ADDRESS'])
address, = call(session, 'org.a11y.Bus', '/org/a11y/bus', 'org.a11y.Bus', 'GetAddress')
bus = connect(address)
interface = 'org.a11y.atspi.Accessible'
applications, = call(bus, 'org.a11y.atspi.Registry', '/org/a11y/atspi/accessible/root', interface, 'GetChildren')
nodes, owners = [], set()
for name, path in applications:
    pid, = call(bus, 'org.freedesktop.DBus', '/org/freedesktop/DBus', 'org.freedesktop.DBus',
        'GetConnectionUnixProcessID', GLib.Variant('(s)', (name,)))
    if pid == int(peer.name):
        nodes.append((name, path))
        owners.add(name)
seen, passwords = set(), []
while nodes:
    name, path = nodes.pop()
    if name not in owners or (name, path) in seen:
        continue
    seen.add((name, path))
    role, = call(bus, name, path, interface, 'GetRoleName')
    if role == 'password text':
        states, = call(bus, name, path, interface, 'GetState')
        extent, = call(bus, name, path, 'org.a11y.atspi.Component', 'GetExtents', GLib.Variant('(u)', (0,)))
        passwords.append({'role': role, 'states': states, 'extent': extent})
    children, = call(bus, name, path, interface, 'GetChildren')
    nodes.extend(children)
print(json.dumps({'uid': uid, 'leader': leader, 'pid': int(peer.name), 'user': user, 'passwords': passwords}))
'''


def _password_ready(observation, greeter, user):
    if (observation.get('uid') != int(greeter['User'])
            or observation.get('leader') != int(greeter['Leader'])
            or observation.get('user') != user or observation.get('pid', 0) <= 1):
        return False
    # AT-SPI: enabled, focused, sensitive, showing, visible. An empty, foreign
    # or incomplete observation cannot authorize typing into another field.
    required = sum(1 << state for state in (8, 12, 24, 25, 30))
    ready = [field for field in observation.get('passwords', ())
        if field.get('role') == 'password text' and len(field.get('states', ())) == 2
        and field['states'][0] & required == required
        and not field['states'][0] & ((1 << 6) | (1 << 27))
        and len(field.get('extent', ())) == 4 and all(value > 0 for value in field['extent'][2:])]
    return len(ready) == 1


def _scope_empty(result):
    if result.returncode != 0:
        return False
    if result.stdout == 'scope-absent\n':
        return True
    populated = [line for line in result.stdout.splitlines() if line.startswith('populated ')]
    return populated == ['populated 0']


class DisplayManagerOwner(AccountBrokerOwner):
    def __init__(self, guest, bridge, executor):
        super().__init__(guest, bridge, executor)
        self.setup = AccountBrokerOwner(guest, bridge, executor)
        self.host_login = None
        self.greeter = None
        self.autologin_group_created = False
        self.autologin_member_added = False

    def _login(self, login):
        result = self._call('loginctl show-session ' + shlex.quote(login)
            + ' -p Id -p User -p Seat -p Type -p Class -p Desktop -p Service -p Leader -p VTNr -p State', check=False)
        return dict(line.split('=', 1) for line in result.stdout.splitlines() if '=' in line)

    def _active_login(self):
        login = self._call('loginctl show-seat seat0 -p ActiveSession --value').stdout.strip()
        return self._login(login) if login else {}

    def launch(self, *, deadline):
        with operation_scope(deadline, guest=self.guest):
            with case_packages(self.guest, deadline=deadline) as install:
                self._call(install)
            # The installed packages' archives would stay on the guest's
            # disk, which the host keeps in its memory, to the end.
            self._call(selected_guest_recipe().package_cache_clean_command())
            # Enroll only this disposable account for the package's real
            # autologin policy; restore precisely the membership we added.
            self.autologin_group_created = not bool(self._call('getent group autologin', check=False).stdout.strip())
            self.autologin_member_added = 'autologin' not in self._call('id -nG seedtest').stdout.split()
            self._call('sudo groupadd --force autologin')
            self._call('sudo usermod -a -G autologin seedtest')
            # The supported switch installs the account runtime and opens a
            # fresh console login. This DM is the next login after that ends.
            self.setup.launch(deadline=deadline)
            self.installed = self.setup.installed
            self._call('sudo loginctl terminate-session ' + shlex.quote(self.setup.current['login']))
            self.setup.logout(deadline=deadline, orderly=False)
            # The greeter login proves the real limits: root's test clock,
            # which the console login above held, is switched off first.
            real_limits(self.guest, 'display-manager-account')
            self.host_login = self._active_login()
            require(self.host_login.get('Class') == 'user' and self.host_login.get('Leader', '0') != '0',
                'the parallel host login disappeared before LightDM started',
                'retain the original desktop login', 'loginctl seat-status seat0')
            program = self.installed['root'] + '/artifact/session/seeddesk-session'
            self._call('/usr/lib/seeddesk/console-login --select ' + shlex.quote(program))
            configuration = '''[LightDM]
minimum-vt=7
logind-check-graphical=false
[Seat:*]
greeter-session=lightdm-gtk-greeter
greeter-hide-users=false
greeter-show-manual-login=false
user-session=seeddesk
autologin-session=seeddesk
autologin-user=seedtest
autologin-user-timeout=0
xserver-command=/usr/bin/Xorg -core -nolisten tcp
'''
            script = "from pathlib import Path\np=Path('/etc/lightdm/lightdm.conf.d/90-seeddesk-vm.conf')\np.parent.mkdir(parents=True,exist_ok=True)\nt=p.with_name(p.name+'.new')\nt.write_text(" + repr(configuration) + ")\nt.chmod(0o644)\nt.replace(p)\n"
            self._call("sudo python3 - <<'DM_CONFIG'\n" + script + 'DM_CONFIG')
            self._call('sudo systemctl start lightdm.service')
            def ready():
                result = self._call('/opt/seeddesk/seeddeskctl-fault --account-supervision-fixture state', check=False)
                try:
                    return json.loads(result.stdout)
                except ValueError:
                    # An ended autologin is a failure, not readiness that can
                    # arrive later. Preserve the current invocation's evidence
                    # before fixture cleanup and stop querying absent brokers.
                    raw = self._call("sudo python3 - <<'LIGHTDM_LOG'\n" + _LIGHTDM_LOG + '\nLIGHTDM_LOG')
                    evidence = json.loads(raw.stdout)
                    failed = _failed_autologin(evidence['log'], evidence['main_pid'])
                    if failed is not None:
                        atomic_file.write_text(self.guest.work / 'display-manager-autologin-failure.json',
                            json.dumps({'failure': failed, 'log': evidence['log'],
                                'state_stdout': result.stdout, 'state_stderr': result.stderr}, indent=2) + '\n')
                        raise RuntimeError('LightDM autologin exited with status ' + str(failed['exit_status'])
                            + ' before broker readiness; see display-manager-autologin-failure.json')
                    return {}
            self.original = self.current = await_condition(ready,
                lambda state: state.get('ready') and state.get('pid', 0) > 1,
                boundary='LightDM opening its PAM login and the fixed spawner registering the account broker',
                seconds=deadline.remaining)
            facts = self._login(self.current['login'])
            require(facts.get('Service') == 'lightdm-autologin' and facts.get('Type') == 'wayland'
                and facts.get('Desktop', '').lower() == 'seeddesk'
                and int(facts.get('Leader', '0')) == self.current['leader'],
                'the account broker did not adopt LightDM\'s actual autologin',
                'use the DM PAM session, exact leader and fixed broker recipe', 'loginctl show-session LOGIN')
            # Returning from a locked login must authenticate in the greeter.
            self._call("sudo sed -i '/^autologin-/d' /etc/lightdm/lightdm.conf.d/90-seeddesk-vm.conf")
            self.bridge.session_restarted()
            self.integrity(deadline=deadline)

    def await_greeter(self, *, deadline):
        with operation_scope(deadline, guest=self.guest):
            self.greeter = await_condition(self._active_login,
                lambda facts: facts.get('Class') == 'greeter' and facts.get('State') == 'active'
                    and int(facts.get('Leader', '0')) > 1,
                boundary='LightDM\'s live greeter becoming the active local login', seconds=deadline.remaining)
            require(self._call('cat /sys/class/tty/tty0/active').stdout.strip() == 'tty' + self.greeter['VTNr'],
                'the greeter login did not own the visible VT', 'activate LightDM\'s real greeter', 'loginctl seat-status seat0')

    def returned_unlocked(self, *, deadline):
        with operation_scope(deadline, guest=self.guest):
            await_condition(self._active_login,
                lambda facts: facts.get('Id') == self.current['login'] and facts.get('State') == 'active',
                boundary='the greeter returning to the same adopted login', seconds=deadline.remaining)
            self.require_locked(False, deadline=deadline)
            require(self._state()['token'] == self.current['token'],
                'greeter authentication replaced the account broker', 'unlock the retained login through logind', 'journalctl -t seeddesk')

    def await_password(self, *, deadline):
        with operation_scope(deadline, guest=self.guest):
            def observe():
                command = shlex.join(['sudo', 'python3', '-', self.greeter['User'], self.greeter['Leader'],
                    str(int(deadline.remaining * 1000))])
                result = self._call(command + " <<'GREETER_PASSWORD'\n" + _GREETER_PASSWORD + '\nGREETER_PASSWORD', check=False)
                if result.returncode and not any(message in result.stderr for message in (
                        'no unique GTK greeter yet', 'org.freedesktop.DBus.Error.ServiceUnknown',
                        'org.freedesktop.DBus.Error.NameHasNoOwner', 'org.freedesktop.DBus.Error.UnknownObject')):
                    raise RuntimeError('the greeter focus observer failed: ' + result.stderr)
                try:
                    return json.loads(result.stdout)
                except ValueError:
                    return {'error': result.stderr}
            observation = await_condition(observe,
                lambda value: _password_ready(value, self.greeter, 'seedtest'),
                boundary='the exact LightDM greeter focusing its live seedtest PAM password field', seconds=deadline.remaining)
            atomic_file.write_text(self.guest.work / 'greeter-password-ready.json', json.dumps(observation) + '\n')

    def capture_greeter(self, label, *, deadline):
        """Keep the active greeter before fixture retirement blanks its VT."""
        with operation_scope(deadline, guest=self.guest):
            for output in range(getattr(self.guest, "graphics_output_count", 2)):
                self.guest.hmp(f'screendump {self.guest.work / (label + "-display" + str(output) + ".ppm")} display{output}')
            result = self._call('sudo journalctl -b -u lightdm.service --no-pager -o short-precise; '
                'sudo sh -c \'for log in /var/log/lightdm/*.log; do printf "\\n--- %s ---\\n" "$log"; cat "$log"; done\'; '
                'loginctl seat-status seat0; cat /sys/class/tty/tty0/active', check=False)
            atomic_file.write_text(self.guest.work / (label + '.txt'), result.stdout + result.stderr)

    def logout(self, *, deadline):
        with operation_scope(deadline, guest=self.guest):
            scope = shlex.quote(self.current['scope'] + '/cgroup.events')
            def ended():
                events = self._call('if test ! -e ' + scope
                    + '; then printf "scope-absent\\n"; else cat ' + scope + '; fi', check=False)
                background = self._call('systemctl show seeddesk-background-work.service -p ActiveState --value').stdout.strip()
                # The one-shot preparer answered and exited long before logout.
                preparers = self._call("systemctl list-units 'seeddesk-login-preparer@*' --state=active --no-legend --plain").stdout.strip()
                return _scope_empty(events) and background == 'inactive' and not preparers
            await_condition(ended, bool, boundary='the DM login scope and fixed cleanup retiring once', seconds=deadline.remaining)
            self.ended = True
            self.await_greeter(deadline=deadline)
            host = self._login(self.host_login['Id'])
            require(host.get('Leader') == self.host_login['Leader'] and host.get('State') in {'active', 'online'},
                'DM logout ended the parallel host login', 'clean up only the adopted login', 'loginctl seat-status seat0')
            self._call('sudo loginctl activate ' + shlex.quote(host['Id']))
            await_condition(lambda: self._call('cat /sys/class/tty/tty0/active').stdout.strip(),
                lambda vt: vt == 'tty' + host['VTNr'], boundary='the parallel host login remaining usable', seconds=deadline.remaining)
            self._call('sudo loginctl activate ' + shlex.quote(self.greeter['Id']))
            self.await_greeter(deadline=deadline)

    def retire(self, *, deadline):
        with operation_scope(deadline, guest=self.guest):
            # LightDM can start a pending PAM auth after accepting stop and hang forever waiting for
            # an answer; real logout is already asserted, so SIGKILL the unit before stop rather
            # than spending cleanup's deadline.
            self._call('sudo systemctl kill --kill-whom=all --signal=KILL lightdm.service', check=False)
            self._call('sudo systemctl stop lightdm.service', check=False)
            super().retire(deadline=deadline)

    def restore(self, *, deadline):
        with operation_scope(deadline, guest=self.guest):
            self._call('sudo rm -f /etc/lightdm/lightdm.conf.d/90-seeddesk-vm.conf')
            try:
                self.setup.restore(deadline=deadline)
            finally:
                if self.autologin_member_added:
                    self._call('sudo gpasswd -d seedtest autologin', check=False)
                if self.autologin_group_created:
                    self._call('sudo groupdel autologin', check=False)
