"""Fixed installed-unit probe, owned by the protocols fixture backend."""
from __future__ import annotations

# Runs as seedtest, never sudo. The only authority received is the packaged
# protocol's BPF_F_RDONLY map; the launch group is the account's own.
PROGRAM = r'''
import array, ctypes, errno, fcntl, json, os, re, socket, stat, struct, sys
from pathlib import Path
sys.path.insert(0, '/usr/lib/seeddesk')
from privileged_service.core import account_uid, login_scope
from privileged_service.network import bpf, groups
assert os.geteuid() == account_uid() and os.geteuid() != 0

def request(code, descriptor=None):
    with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as stream:
        # No time limit of its own: every request is answered, and the host's guest command (the operation's
        # dilated deadline) ends a hang.
        stream.connect('/run/seeddesk-network/control')
        assert struct.unpack('3i', stream.getsockopt(socket.SOL_SOCKET, socket.SO_PEERCRED, 12))[1] == 0
        rights = [] if descriptor is None else [(socket.SOL_SOCKET, socket.SCM_RIGHTS, array.array('i', [descriptor]))]
        header = struct.pack('<4sB3xiQ', b'SDV1', code, 0, 0)
        sent = stream.sendmsg([header], rights)
        assert sent > 0
        # The service can reply and close as soon as the whole header arrives.
        # An empty send can then report EPIPE despite successful delivery.
        if sent < len(header):
            stream.sendall(header[sent:])
        outcome, ancillary, flags, _ = stream.recvmsg(1, socket.CMSG_SPACE(4 * 4), socket.MSG_CMSG_CLOEXEC)
        descriptors = []
        try:
            for level, kind, data in ancillary:
                assert (level, kind) == (socket.SOL_SOCKET, socket.SCM_RIGHTS)
                numbers = array.array('i')
                numbers.frombytes(data)
                descriptors.extend(numbers)
            assert not flags & socket.MSG_CTRUNC and outcome == b'\1', (code, outcome, flags)
            payload = b''
            while True:
                part = stream.recv(32)
                if not part:
                    break
                payload += part
                assert len(payload) <= 32
            return payload, descriptors
        except BaseException:
            for descriptor in descriptors:
                os.close(descriptor)
            raise

scope = Path('/sys/fs/cgroup' + login_scope(os.geteuid()))
# The broker makes each launch's group itself, as the account, in the login's
# delegated part; the installed service only adopts and counts it.
delegated = scope / 'seeddesk'
parent = delegated / 'seeddesk-applications'
before = [(path, path.read_text()) for path in (delegated / 'cgroup.subtree_control', parent / 'cgroup.subtree_control')]
# The mapped terminal proves the broker placed its launch in such a group.
terminal_pid = int(sys.argv[1])
terminal_group = next(line[3:] for line in Path(f'/proc/{terminal_pid}/cgroup').read_text().splitlines() if line.startswith('0::/'))
terminal_path = Path('/sys/fs/cgroup' + terminal_group)
assert terminal_path.parent == parent and re.fullmatch(r'launch-[1-9][0-9]*', terminal_path.name), terminal_path
terminal_metadata = os.stat(terminal_path)
assert terminal_metadata.st_uid == os.geteuid() and stat.S_ISDIR(terminal_metadata.st_mode)

payload, descriptors = request(22)
try:
    assert payload == b'\1', ('VM must exercise machine counters', payload)
    assert len(descriptors) == 2
    counter, service = descriptors
    assert os.readlink(f'/proc/self/fd/{service}') == 'anon_inode:[pidfd]'
    assert fcntl.fcntl(counter, fcntl.F_GETFL) & os.O_ACCMODE == os.O_RDONLY
    zero = struct.pack('<Q', 0)
    assert len(bpf.element(1, counter, zero, bytes(16))) == 16
    for command, value in [(2, bytes(16)), (3, None)]:
        try:
            bpf.element(command, counter, zero, value)
        except OSError as refusal:
            assert refusal.errno == errno.EPERM, refusal
        else:
            raise AssertionError('read-only counter descriptor permitted mutation')
finally:
    for descriptor in descriptors:
        os.close(descriptor)

# Adoption accepts the account-made group and names the same directory.
group = os.open(terminal_path, os.O_RDONLY | os.O_DIRECTORY | os.O_CLOEXEC)
try:
    filesystem = (ctypes.c_long * 32)()
    assert ctypes.CDLL(None, use_errno=True).fstatfs(group, ctypes.byref(filesystem)) == 0
    assert filesystem[0] == 0x63677270
    payload, descriptors = request(25, group)
    for descriptor in descriptors:
        os.close(descriptor)
    assert not descriptors and payload == struct.pack('<Q', terminal_metadata.st_ino), payload
finally:
    os.close(group)
assert all(path.read_text() == text for path, text in before), 'controller state changed'
print(json.dumps({'mode': 'machine hash', 'read_only_lookup': True, 'mutations_refused': True,
                  'layout': str(terminal_path), 'adopted': True, 'controllers_unchanged': True}))
'''
