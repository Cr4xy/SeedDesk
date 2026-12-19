"""
Fixed installed-unit proof for the 4-CPU full-session guest (CoreMap + service keep 1 reserve core
and background capacity), calling the installed protocol as the desktop user with 1 dedicated CPU.
Uses the scenario's deadline with no timing threshold or stress loop.
"""

PROBE = r'''
import array, os, signal, socket, struct, subprocess, sys, time
from pathlib import Path

ends = time.monotonic() + float(sys.argv[1])
def remaining():
    value = ends - time.monotonic()
    assert value > 0, 'dedicated-core fixture deadline expired'
    return value
def cpus(path):
    result = set()
    for word in Path(path).read_text().strip().split(','):
        if word:
            bounds = word.split('-'); result.update(range(int(bounds[0]), int(bounds[-1])+1))
    return result
def group(pid):
    return next(line[3:] for line in Path(f'/proc/{pid}/cgroup').read_text().splitlines() if line.startswith('0::'))
def exact(stream, length):
    data = b''
    while len(data) < length:
        stream.settimeout(remaining())
        chunk = stream.recv(length-len(data)); assert chunk, 'short root-service reply'
        data += chunk
    return data
def request(code, start=0, masks=None, pidfd=None):
    with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as stream:
        stream.settimeout(remaining())
        stream.connect('/run/seeddesk-privileged/control')
        assert struct.unpack('iII', stream.getsockopt(socket.SOL_SOCKET, socket.SO_PEERCRED, 12))[1] == 0
        ancillary = [] if pidfd is None else [(socket.SOL_SOCKET, socket.SCM_RIGHTS, array.array('i', [pidfd]))]
        header = struct.pack('<4sB3xiQ', b'SDV1', code, 0, start)
        assert stream.sendmsg([header], ancillary) == len(header)
        if masks is not None:
            stream.sendall(b''.join(struct.pack('<I', len(mask)) + b''.join(struct.pack('<I', cpu) for cpu in sorted(mask)) for mask in masks))
        outcome = exact(stream, 1)[0]
        handle = struct.unpack('<Q', exact(stream, 8))[0] if code == 30 and outcome == 1 else None
        return outcome, handle
def release(handle, background):
    for _ in range(64):
        remaining()
        outcome, _ = request(31, handle, (set(), background - {0}, background))
        if outcome == 1: return
        assert outcome == 9, f'root-service release refused: {outcome}'
    raise AssertionError('dedication kept refilling')

assert os.getuid() == 1000 and os.geteuid() == 1000
assert Path('/usr/lib/seeddesk/privileged_service/operations/dedicated_cores/__init__.py').is_file()
root = Path('/sys/fs/cgroup')
background_path = root / 'seeddesk-background-work.service' / 'cpuset.cpus'
before = cpus(background_path)
assert cpus(root / 'cpuset.cpus.effective') == {0,1,2,3}, 'fixture must retain its four-CPU topology'
assert before == {1,2,3}, 'normal broker background plan disagrees with the fixture'
child_program = """
import os, signal, sys
child = os.fork()
if child == 0:
    sys.stdin.buffer.read(); os._exit(0)
print(child, flush=True)
sys.stdin.buffer.read()
try: os.kill(child, signal.SIGTERM)
except ProcessLookupError: pass
os.waitpid(child, 0)
"""
parent = subprocess.Popen([sys.executable, '-I', '-B', '-c', child_program], stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True)
pidfd = None; handle = None
try:
    descendant = int(parent.stdout.readline())
    origin = group(parent.pid)
    assert group(descendant) == origin
    pidfd = os.pidfd_open(parent.pid, 0)
    start = int(Path(f'/proc/{parent.pid}/stat').read_text().rsplit(')',1)[1].split()[19])
    outcome, handle = request(30, start, ({0},{2,3},{2,3}), pidfd)
    assert outcome == 1 and handle, f'installed apply refused: {outcome}'
    dedication = '/seeddesk-dedicated-cores-' + str(handle)
    path = root / dedication[1:]
    assert (path / 'cpuset.cpus.partition').read_text().strip() == 'root'
    assert cpus(path / 'cpuset.cpus.effective') == {0}
    assert group(parent.pid) == dedication and group(descendant) == dedication
    assert cpus(root / 'cpuset.cpus.effective') == {1,2,3}
    assert cpus(background_path) == {2,3}
    refused, _ = request(30, start, ({0,1,2,3},{2},{2}), pidfd)
    assert refused == 5, f'all-CPU dedication was not refused: {refused}'
    assert cpus(path / 'cpuset.cpus.effective') == {0}
    release(handle, before); handle = None
    assert group(parent.pid) == origin and group(descendant) == origin
    assert not path.exists()
    assert cpus(background_path) == before and cpus(root / 'cpuset.cpus.effective') == {0,1,2,3}
    print('hardened-dedicated-cores-ready')
finally:
    try:
        if handle is not None: release(handle, before)
    finally:
        if pidfd is not None: os.close(pidfd)
        parent.stdin.close()
        try: parent.wait(timeout=remaining())
        except BaseException:
            parent.kill(); parent.wait(); raise
'''
