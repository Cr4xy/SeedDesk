"""
Guest fixture that enters the parallel PAM scope, drops credentials, and runs the account
controller (never a root broker); reads broker env/birth via the session supervisor.
"""
from __future__ import annotations

import shlex
from .parallel_login import _PARALLEL_MAKE
from .configuration import HOST_SESSION_RECORD

from .account_launch import HELPER
# Helper subcommands omit internal timeouts because the host's dilated operation deadline bounds
# hangs;
# the capture renewer outlives host commands until `until_login_ends`.
SOURCE = r'''
import argparse, json, os, pathlib, pwd, shlex, stat, subprocess, sys
from pathlib import Path

def account_state():
    unit = subprocess.run(['systemctl', 'show', 'seeddesk-login@seedtest.service',
        '-p', 'ActiveState', '--value'], check=True, capture_output=True, text=True, cwd='/', env={'PATH':'/usr/bin:/bin'}).stdout.strip()
    if unit in ('inactive', 'failed'):
        return None
    if os.geteuid() != 0:
        return supervision()
    result = subprocess.run(['/usr/sbin/runuser', '-u', 'seedtest', '--',
        '/usr/bin/python3', '/opt/seeddesk/account-session', 'supervision'],
        check=True, capture_output=True, text=True, cwd='/', env={'PATH':'/usr/bin:/bin'})

    value = json.loads(result.stdout)
    if type(value) is not dict or type(value.get('pid')) is not int or type(value.get('ready')) is not bool:
        raise RuntimeError('the fixed account supervisor returned incomplete evidence')
    return value

def supervision():
    import socket, struct
    if os.geteuid() != 1000:
        raise RuntimeError('the fixed supervision observation belongs to the guest account')
    with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as connection:
        connection.connect('/run/user/1000/seeddesk/session-supervisor-v1')
        peer = struct.unpack('3i', connection.getsockopt(socket.SOL_SOCKET, socket.SO_PEERCRED, 12))
        group = Path(f'/proc/{peer[0]}/cgroup').read_text()
        if peer[1] != 1000 or not any(line.startswith('0::/user.slice/') and line.endswith('.scope/seeddesk/supervisor')
                                      for line in group.splitlines()):
            raise RuntimeError('the fixed supervision peer is not the login\'s session supervisor')
        connection.sendall(bytes([1]))
        response = b''
        while len(response) <= 4096:
            block = connection.recv(4097 - len(response))
            if not block: break
            response += block
    if len(response) != 26 or response[0] != 0:
        raise RuntimeError('the fixed supervisor refused its broker observation')
    token, pid, ready, restart_pid, nonce = struct.unpack('<QIBIQ', response[1:])
    if ready not in (0, 1):
        raise RuntimeError('invalid fixed readiness evidence')
    return {'token':token, 'pid':pid, 'ready':bool(ready),
            'restart_pid':restart_pid, 'restart_nonce':nonce}

def properties():
    state = account_state()
    if state is None:
        return {'MainPID':'0', 'ActiveState':'inactive', 'SubState':'dead',
                'InvocationID':'', 'Environment':'', 'ActiveEnterTimestampMonotonic':'0',
                'ExecMainPID':'0', 'ControlPID':'0', 'ControlGroup':'', 'Result':'success',
                'ExecMainStartTimestampMonotonic':'0', 'StartTicks':'0'}
    pid = state['pid']
    if pid <= 1:
        raise RuntimeError('the account supervisor has no live broker')
    proc = Path('/proc') / str(pid)
    before = (proc / 'stat').read_text().rsplit(')', 1)[1].split()
    if before[0] in ('Z', 'X', 'x'):
        raise RuntimeError('the registered account broker is no longer live')
    environment = (proc / 'environ').read_bytes().split(b'\0')
    values = dict(entry.decode().split('=', 1) for entry in environment if b'=' in entry)
    group = next(line[3:] for line in (proc / 'cgroup').read_text().splitlines() if line.startswith('0::'))
    if account_state() != state or (proc / 'stat').read_text().rsplit(')', 1)[1].split()[19] != before[19]:
        raise RuntimeError('the registered account broker changed during observation')
    ticks = int(before[19]); started = ticks * 1000000 // os.sysconf('SC_CLK_TCK')
    return {'MainPID':str(pid), 'ExecMainPID':str(pid), 'ControlPID':'0',
        'ActiveState':'active' if state['ready'] else 'activating',
        'SubState':'running' if state['ready'] else 'start', 'Result':'success',
        'InvocationID':values['INVOCATION_ID'],
        'Environment':shlex.join(key+'='+value for key,value in values.items()),
        'ControlGroup':group, 'ExecMainStartTimestampMonotonic':str(started),
        'ActiveEnterTimestampMonotonic':str(started), 'StartTicks':str(ticks)}


def publish_fixture_checkout(project):
    # This protected fixture record is the same input real root setup leaves.
    # Its value is passed to the account; root never opens the named checkout.
    if (not project.startswith('/home/seedtest/') or len(project) > 4096
            or any(part in ('', '.', '..') for part in project.split('/')[1:])
            or any(character in project for character in '\n\r\0')):
        raise RuntimeError('the fixture checkout must be a plain guest account path')
    path = Path('/var/lib/seeddesk/accounts/1000')
    temporary = path.with_name(path.name + '.' + str(os.getpid()) + '.new')
    descriptor = os.open(temporary, os.O_WRONLY | os.O_CREAT | os.O_EXCL | os.O_NOFOLLOW, 0o644)
    with os.fdopen(descriptor, 'w') as stream:
        os.fchmod(stream.fileno(), 0o644)
        stream.write(project + '\n')
        stream.flush()
        os.fsync(stream.fileno())
    temporary.replace(path)


def launch_fixture(record, command, project):
    old = properties()
    activated = False
    if (Path('/sys/class/tty/tty0/active').read_text().strip() == 'tty9'
            and old['ActiveState'] == 'active' and int(old['MainPID']) > 1):
        # A relaunch is asked from the existing account desktop. Bring its
        # exact parallel PAM fixture to the foreground before the real account
        # controller runs. A foreign VT owner is never switched away here.
        descriptor = os.open(record, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK)
        with os.fdopen(descriptor) as stream:
            metadata = os.fstat(stream.fileno())
            if (not stat.S_ISREG(metadata.st_mode) or metadata.st_nlink != 1
                    or metadata.st_uid != 0 or metadata.st_mode & 0o777 != 0o600
                    or metadata.st_size > 4096):
                raise RuntimeError('the parallel PAM fixture record is not protected')
            host = json.load(stream)
        identity = host['id']
        if (type(identity) is not str or not identity.isascii() or not identity.isalnum()
                or host['uid'] != 1000):
            raise RuntimeError('the parallel PAM fixture has an invalid identity')
        values = dict(row.split('=', 1) for row in subprocess.check_output(
            ['loginctl', 'show-session', identity], text=True, cwd='/',
            env={'PATH':'/usr/bin:/bin'}).splitlines())
        expected = dict(Id=identity, User='1000', Seat='seat0', TTY='tty6', VTNr='6',
                        Remote='no', Class='user', Leader=str(host['leader']),
                        Scope='session-' + identity + '.scope')
        birth = Path('/proc/' + str(host['leader']) + '/stat').read_text().rpartition(')')[2].split()
        if (any(values.get(key) != value for key, value in expected.items())
                or values.get('Type') not in ('wayland', 'x11')
                or values.get('State') not in ('active', 'online')
                or birth[0] in ('Z', 'X', 'x') or int(birth[19]) != host['leader_start_ticks']):
            raise RuntimeError('the parallel PAM fixture was replaced')
        subprocess.run(['loginctl', 'activate', '--', identity], check=True,
                       cwd='/', env={'PATH':'/usr/bin:/bin'}, close_fds=True)
        activated = True
    previous_project = Path('/var/lib/seeddesk/accounts/1000').read_text().removesuffix('\n')
    try:
        publish_fixture_checkout(project)
        result = subprocess.run(['/usr/bin/python3', '/opt/seeddesk/account-session',
            'parallel-exec', command], cwd='/', env={'PATH':'/usr/bin:/bin'}, close_fds=True)
        return result.returncode if result.returncode >= 0 else 128 - result.returncode
    finally:
        # An artifact refusal must leave the original desktop on screen. Only
        # its unchanged registered PID and birth may authorize this restoration.
        if activated:
            try:
                current = properties()
            except (OSError, RuntimeError, subprocess.SubprocessError):
                current = None
            if (current is not None and current['ActiveState'] == 'active'
                    and (current['MainPID'], current['StartTicks']) == (old['MainPID'], old['StartTicks'])):
                publish_fixture_checkout(previous_project)
                subprocess.run(['chvt', '9'], check=True, cwd='/',
                               env={'PATH':'/usr/bin:/bin'}, close_fds=True)


def start_capture():
    # Only an explicitly requested fixture cadence starts this account child.
    import select, socket, struct, tempfile
    if os.geteuid() != 1000:
        raise RuntimeError('performance capture belongs to the guest account')
    marker = Path('/home/seedtest/.local/share/seeddesk/runtime/vm-capture-cadence')
    if not marker.exists():
        return
    if marker.read_text() != '1\n':
        raise RuntimeError('unsupported VM capture cadence')
    # This command was placed in the fixture's exact PAM scope before the
    # credential drop. Ask logind about that caller, without reading root's
    # private fixture observation as the account.
    leader_pid = int(subprocess.check_output(
        ['loginctl', 'show-session', 'self', '-p', 'Leader', '--value'],
        text=True, cwd='/', env={'PATH':'/usr/bin:/bin'}).strip())
    leader = os.pidfd_open(leader_pid)
    with socket.socket(socket.AF_UNIX) as connection:
        connection.connect('/run/user/1000/seeddesk/generation-control.sock')
        pid, uid, gid = struct.unpack('3i', connection.getsockopt(socket.SOL_SOCKET, socket.SO_PEERCRED, 12))
        if uid != os.geteuid() or pid <= 1:
            raise RuntimeError('VM capture endpoint belongs to another account')
        broker = os.pidfd_open(pid)
    poll = select.poll()
    poll.register(leader, select.POLLIN)
    poll.register(broker, select.POLLIN)
    command = ['/opt/seeddesk/seeddeskctl', 'capture-performance', '--interval-seconds', '1', '--seconds', '300']
    def until_login_ends(arguments, environment):
        # Nothing on the host waits for the detached renewer, so no host budget ends a stalled child of it: it is
        # waited for until it exits or until the login's leader or broker ends, and the login's end ends it too.
        # Its status and what it wrote to stderr, or None once the login ended first.
        with tempfile.TemporaryFile() as diagnostics:
            child = subprocess.Popen(arguments, cwd='/', env=environment, close_fds=True,
                                     stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=diagnostics)
            exited = os.pidfd_open(child.pid)
            try:
                watcher = select.poll()
                for descriptor in (exited, leader, broker):
                    watcher.register(descriptor, select.POLLIN)
                ended = {descriptor for descriptor, _ in watcher.poll()}
            finally:
                os.close(exited)
            if exited not in ended:
                child.kill()
                child.wait()
                return None
            status = child.wait()
            diagnostics.seek(0)
            return status, diagnostics.read(4096).decode(errors='replace')
    def renew():
        if poll.poll(0):
            return False
        answer = until_login_ends(command, {'PATH':'/usr/bin:/bin', 'HOME':'/home/seedtest',
                                            'XDG_RUNTIME_DIR':'/run/user/1000'})
        if answer is None:
            return False
        status, diagnostics = answer
        if status:
            raise RuntimeError(diagnostics.strip()[:1024] or 'performance capture renewal failed')
        return True
    try:
        if not renew():
            return
        log = os.open('/home/seedtest/.local/share/seeddesk/runtime/vm-capture.log',
                      os.O_WRONLY | os.O_CREAT | os.O_TRUNC | os.O_NOFOLLOW | os.O_CLOEXEC, 0o600)
        os.fchmod(log, 0o600)
        child = os.fork()
        if child:
            os.close(log)
            return
        os.setsid()
        null = os.open('/dev/null', os.O_RDONLY)
        os.dup2(null, 0); os.dup2(log, 1); os.dup2(log, 2)
        os.close(null); os.close(log)
        # Keep only stdio and the two lifecycle witnesses in the renewer.
        for entry in Path('/proc/self/fd').iterdir():
            descriptor = int(entry.name)
            if descriptor > 2 and descriptor not in (leader, broker):
                try: os.close(descriptor)
                except OSError: pass
        try:
            # A 180-second renewal leaves 120 seconds before the 300-second end.
            while not poll.poll(180000):
                if not renew():
                    break
        except Exception as error:
            message = json.dumps({'event':'vm_performance_capture_failed', 'reason':str(error)[:1024]})
            print(message, file=sys.stderr, flush=True)
            until_login_ends(['/usr/bin/logger', '-t', 'seeddesk', '--', message], {'PATH':'/usr/bin:/bin'})
            os._exit(1)
        os._exit(0)
    finally:
        os.close(leader); os.close(broker)
'''


def helper_source():
    # Every VM login is this helper's `launch`, which switches root's test clock on first.
    from .held_clock import GUEST_SOURCE
    return '#!/usr/bin/python3\n' + SOURCE + '\n' + _PARALLEL_MAKE + '\n' + GUEST_SOURCE + r'''
parser = argparse.ArgumentParser()
parser.add_argument('operation', choices=['launch', 'parallel-exec', 'show', 'active', 'capture', 'supervision'])
parser.add_argument('command', nargs='?')
parser.add_argument('--project-root', default='/home/seedtest/SeedDesk')
parser.add_argument('-p', '--property', action='append', default=[])
parser.add_argument('--value', action='store_true')
parser.add_argument('--no-pager', action='store_true')
args = parser.parse_args()
if args.operation == 'launch':
    if args.command is None or os.geteuid() != 0:
        raise RuntimeError('the parallel launch fixture needs its fixed root entry')
    switch_test_clock()
    sys.exit(launch_fixture(HOST_SESSION_RECORD, args.command, args.project_root))
elif args.operation == 'parallel-exec':
    if args.command is None or os.geteuid() != 0:
        raise RuntimeError('the parallel launch fixture needs its fixed root entry')
    run_parallel_make(HOST_SESSION_RECORD, args.command)
elif args.operation == 'supervision':
    print(json.dumps(supervision()))
elif args.operation == 'capture':
    start_capture()
else:
    if os.geteuid() != 0:
        os.chdir('/')
        os.closerange(3, os.sysconf('SC_OPEN_MAX'))
        os.execve('/usr/bin/sudo', ['sudo', '--', '/usr/bin/python3',
            '/opt/seeddesk/account-session', *sys.argv[1:]], {'PATH':'/usr/bin:/bin'})
    values = properties()
    if args.operation == 'active':
        sys.exit(0 if values['ActiveState'] == 'active' else 3)
    names = [name for selection in args.property for name in selection.split(',')] or sorted(values)
    for name in names:
        if name not in values:
            raise RuntimeError('the account broker has no property ' + name)
        print(values[name] if args.value else name+'='+values[name])
'''.replace('HOST_SESSION_RECORD', repr(HOST_SESSION_RECORD))



def setup_command():
    source = helper_source()
    script = 'from pathlib import Path\np=Path(' + repr(HELPER) + ')\nt=p.with_name(p.name+".new")\nt.write_text(' + repr(source) + ')\nt.chmod(0o755)\nt.replace(p)\n'
    return 'sudo /usr/bin/python3 -c ' + shlex.quote(script) + '; '
