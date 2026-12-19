"""Fixed local PAM-scope entry with full account credential drop."""
from __future__ import annotations

import shlex

from .configuration import HOST_SESSION_RECORD
from .scheduling import DelayLane, sleep_for

# Guest commands below wait without an internal time limit; callers run them under the host guest
# command's dilated deadline/budget so that budget (not fixed guest seconds) ends hangs.
_PARALLEL_MAKE = r'''
def run_parallel_make(record, command=None):
    try:
        host = json.loads(Path(record).read_text())
    except FileNotFoundError:
        # Account launch discovers its return session without publishing the
        # legacy launcher's record. Retain this fixture's existing observation
        # from the real local Weston PAM login, before dropping credentials.
        if Path('/sys/class/tty/tty0/active').read_text().strip() != 'tty6':
            raise RuntimeError('the parallel launch fixture requires Weston on active tty6')
        sessions = subprocess.check_output(
            ['loginctl', 'list-sessions', '--no-legend', '--no-pager'],
            text=True, cwd='/', env={'PATH':'/usr/bin:/bin'}).splitlines()
        matches = []
        for line in sessions:
            identity = line.split()[0]
            # A listed session can end before it is shown, as a logging-out
            # SSH login does. One that cannot be shown is not this fixture's
            # login, as `_fixture_session_id`'s shell selector treats it.
            shown = subprocess.run(
                ['loginctl', 'show-session', identity], capture_output=True,
                text=True, cwd='/', env={'PATH':'/usr/bin:/bin'})
            if shown.returncode != 0:
                continue
            values = dict(row.split('=', 1) for row in shown.stdout.splitlines())
            expected = dict(User='1000', Seat='seat0', TTY='tty6', VTNr='6',
                            Remote='no', Type='wayland', Class='user', Active='yes', State='active')
            if values.get('Id') == identity and all(values.get(key) == value for key, value in expected.items()):
                leader = int(values['Leader'])
                birth = int(Path('/proc/' + str(leader) + '/stat').read_text().rpartition(')')[2].split()[19])
                matches.append(dict(id=identity, uid=1000, seat='seat0', tty='tty6', vt=6,
                                    session_type='wayland', leader=leader, leader_start_ticks=birth))
        if len(matches) != 1:
            raise RuntimeError('the parallel launch fixture found no single active Weston PAM login')
        host = matches[0]
        temporary = Path(record + '.' + str(os.getpid()) + '.new')
        with temporary.open('x') as stream:
            os.fchmod(stream.fileno(), 0o600)
            json.dump(host, stream)
        temporary.replace(record)
    account = pwd.getpwnam('seedtest')
    if account.pw_uid != 1000 or host['uid'] != account.pw_uid:
        raise RuntimeError('the parallel fixture belongs to another account')
    properties = dict(line.split('=', 1) for line in subprocess.check_output(
        ['loginctl', 'show-session', host['id'], '-p', 'Scope', '-p', 'Leader',
         '-p', 'Active', '-p', 'Remote', '-p', 'User', '-p', 'Type'], text=True, cwd='/', env={'PATH':'/usr/bin:/bin'}).splitlines())
    scope = 'session-' + host['id'] + '.scope'
    if (properties.get('Scope') != scope or properties.get('Active') != 'yes'
            or properties.get('Remote') != 'no' or properties.get('User') != str(account.pw_uid)
            or properties.get('Type') not in ('wayland', 'x11')
            or properties.get('Leader') != str(host['leader'])):
        raise RuntimeError('the parallel PAM login is no longer the active local fixture')
    stat = Path('/proc/' + str(host['leader']) + '/stat').read_text()
    if int(stat.rpartition(')')[2].split()[19]) != host['leader_start_ticks']:
        raise RuntimeError('the parallel PAM login leader was replaced')
    group = subprocess.check_output(
        ['systemctl', 'show', scope, '-p', 'ControlGroup', '--value'], text=True, cwd='/', env={'PATH':'/usr/bin:/bin'}).strip()
    if group != '/user.slice/user-' + str(account.pw_uid) + '.slice/' + scope:
        raise RuntimeError('the parallel PAM login has an unexpected scope')
    Path('/sys/fs/cgroup' + group + '/cgroup.procs').write_text(str(os.getpid()))  # atomic-write: exempt a cgroup kernel interface file
    if Path('/proc/self/cgroup').read_text().splitlines() != ['0::' + group]:
        raise RuntimeError('the fixture command did not enter the parallel PAM login')
    os.initgroups(account.pw_name, account.pw_gid)
    os.setresgid(account.pw_gid, account.pw_gid, account.pw_gid)
    os.setresuid(account.pw_uid, account.pw_uid, account.pw_uid)
    if os.getresuid() != (1000, 1000, 1000) or os.getresgid() != (account.pw_gid,) * 3:
        raise RuntimeError('the fixture command did not drop every root credential')
    capabilities = dict(line.split(':', 1) for line in Path('/proc/self/status').read_text().splitlines() if ':' in line)
    if any(int(capabilities[name], 16) for name in ('CapInh', 'CapPrm', 'CapEff', 'CapAmb')):
        raise RuntimeError('the fixture command retained root capabilities')
    os.closerange(3, os.sysconf('SC_OPEN_MAX'))
    os.chdir('/home/seedtest/SeedDesk')
    executable, arguments = ('/usr/bin/make', ['make', 'run-fast']) if command is None else (
        '/bin/sh', ['sh', '-c', command])
    os.execve(executable, arguments, {
        'PATH': '/usr/bin:/bin', 'HOME': account.pw_dir,
        'USER': account.pw_name, 'LOGNAME': account.pw_name,
        'XDG_RUNTIME_DIR': '/run/user/' + str(account.pw_uid),
    })
'''


# Exit 0 once the login `run_parallel_make` enters is the active local session
# again, 3 while it is not yet; the same session and the same `Active` fact it
# checks, and without a record the VT its discovery requires.
_PARALLEL_LOGIN_ACTIVE = r'''
import json, subprocess, sys
from pathlib import Path
try:
    identity = json.loads(Path(sys.argv[1]).read_text())['id']
except FileNotFoundError:
    sys.exit(0 if Path('/sys/class/tty/tty0/active').read_text().strip() == 'tty6' else 3)
active = subprocess.check_output(['loginctl', 'show-session', identity, '-p', 'Active', '--value'],
    text=True, cwd='/', env={'PATH':'/usr/bin:/bin'}).strip()
sys.exit(0 if active == 'yes' else 3)
'''


def await_parallel_login_active(guest, deadline) -> None:
    """Wait between `seeddeskctl stop` and next launch for logind to switch the seat back to the
    parallel PAM login (`run_parallel_make` refuses an inactive login). A seat that never returns
    indicates a product defect where stop killed the console opener before it asked logind.
    """
    command = ("sudo /usr/bin/python3 -c " + shlex.quote(_PARALLEL_LOGIN_ACTIVE)
               + " " + shlex.quote(HOST_SESSION_RECORD))
    boundary = "the parallel PAM login becoming the active local session after stop"
    while True:
        deadline.check(boundary)
        result = guest.ssh(command, check=False)
        if result.returncode == 0:
            return
        if result.returncode != 3:
            raise RuntimeError("the parallel PAM login could not be observed after stop: "
                               + (result.stderr or result.stdout).strip()[-1024:])
        sleep_for(min(.2, deadline.remaining), lane=DelayLane.OBSERVATION,
                  clock=deadline.clock, deadline=deadline)
