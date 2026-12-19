"""Independent fixtures for the installed privileged implementation."""
import unittest

from privileged_service_fixture import run_isolated_check


class ComponentTests(unittest.TestCase):
    def check(self, module, program):
        run_isolated_check(self, "privileged_service.network." + module, program)

    def test_storage_recipe_uses_per_cgroup_storage_without_a_hash_limit(self):
        self.check('bpf', r"""
calls = []
def call(command, attributes):
    calls.append((command, bytes(attributes)))
    return 7
with patch.object(s, 'call', side_effect=call):
    assert s.create_map(storage=True) == 7
kind, key, value, maximum = struct.unpack_from('<IIII', calls[0][1])
assert (kind, key, value, maximum) == (19, 16, 16, 0)
for direction in (0, 8):
    program = s.storage_program(7, 9, direction)
    instructions = [struct.unpack('<BBhi', program[index:index + 8]) for index in range(0, len(program), 8)]
    assert (0x85, 0, 0, 81) in instructions
    assert (0xdb, 0x10, direction, 0) in instructions
    assert instructions[-2:] == [(0xb7, 0, 0, 1), (0x95, 0, 0, 0)]
""")

    def test_generation_caller_requires_a_live_account_peer_in_the_exact_login_scope(self):
        self.check('generation', r"""
from privileged_service import core
scope = '/user.slice/user-1000.slice/session-7.scope'
status = lambda uid=1000: f'Uid:\t{uid}\t{uid}\t{uid}\t{uid}\nTgid:\t42\n'
stat_doc = lambda start=88: '42 (broker) S ' + '0 ' * 18 + str(start)
request = core.Request(1000, 42, 1000, None, [], 0, 0, core.Deadline(clock=lambda: 0), {}, peer_fd=7)
with patch.object(s, 'login_scope', return_value=scope), patch.object(core, 'pidfd_pid', return_value=42), \
     patch.object(core, 'lives', return_value=True), patch.object(core.os, 'open', return_value=12), \
     patch.object(core.os, 'close'), \
     patch.object(core, 'read_at', side_effect=lambda fd, name: stat_doc() if name == 'stat' else status()), \
     patch.object(s, 'read_at', side_effect=lambda fd, name: stat_doc() if name == 'stat' else '0::' + scope + '\n'):
    assert s.prepare(request) == (scope, 88)
    for bad in [core.replace(request, peer_uid=1001), core.replace(request, peer_uid=0),
                core.replace(request, peer_fd=None), core.replace(request, peer_pid=43)]:
        expect_refused(lambda b=bad: s.prepare(b))
    for path in [scope + '/seeddesk-applications/launch-7', scope + '/seeddesk-generation',
                 scope + '/child', '/user.slice/user-1001.slice/session-7.scope', scope + '-other']:
        with patch.object(s, 'read_at', return_value='0::' + path + '\n'):
            expect_refused(lambda: s.prepare(request), core.NOT_YOURS)
    with patch.object(core, 'read_at', side_effect=lambda fd, name: stat_doc() if name == 'stat' else status(1001)):
        expect_refused(lambda: s.prepare(request), core.NOT_YOURS)
    with patch.object(core, 'lives', return_value=False):
        expect_refused(lambda: s.prepare(request), core.GONE)
    expect_refused(lambda: s.caller(request, 89), core.GONE)
    with patch.object(core, 'pidfd_pid', side_effect=ValueError('not a pidfd')):
        expect_raises(ValueError, lambda: s.prepare(request))
""")

    def test_generation_group_is_fixed_readable_and_idempotent_without_controller_writes(self):
        self.check('generation', r"""
scope = '/user.slice/user-1000.slice/session-7.scope'
existing, owner, mode, enabled, kind, scope_enabled = [False], [0], [0o40700], [''], ['domain'], ['']
opened, chmod, removed, closed = [], [], [], []
def open_group(path, flags, dir_fd=None):
    opened.append((path, flags, dir_fd))
    assert flags & os.O_NOFOLLOW and flags & os.O_CLOEXEC and flags & os.O_DIRECTORY
    if dir_fd is None:
        assert path == s.groups.ROOT + scope
        return 10
    assert dir_fd == 10 and path == s.NAME
    if stat.S_ISLNK(mode[0]) or not stat.S_ISDIR(mode[0]):
        raise OSError(errno.ENOTDIR, 'wrong type')
    return 20
def mkdir(name, permissions, dir_fd):
    assert (name, permissions, dir_fd) == (s.NAME, 0o755, 10)
    if existing[0]:
        raise FileExistsError()
def permissions(fd, wanted):
    assert (fd, wanted) == (20, 0o755)
    chmod.append(wanted)
    mode[0] = 0o40755
def metadata(fd):
    return SimpleNamespace(st_uid=owner[0] if fd == 20 else 0, st_mode=mode[0] if fd == 20 else 0o40755)
def filesystem(fd, result):
    ctypes.cast(result, ctypes.POINTER(ctypes.c_long))[0] = 0x63677270
    return 0
def document(fd, name):
    assert name in ['cgroup.subtree_control', 'cgroup.type']
    return (scope_enabled[0] if fd == 10 else enabled[0]) if name == 'cgroup.subtree_control' else kind[0]
with patch.object(s.os, 'open', side_effect=open_group), patch.object(s.os, 'mkdir', side_effect=mkdir), \
     patch.object(s.os, 'fchmod', side_effect=permissions), patch.object(s.os, 'fstat', side_effect=metadata), \
     patch.object(s.os, 'rmdir', side_effect=lambda name, dir_fd: removed.append((name, dir_fd))), \
     patch.object(s.os, 'close', side_effect=closed.append), patch.object(s.groups, 'fixed_cgroup_mount'), \
     patch.object(s.groups.ctypes, 'CDLL', return_value=SimpleNamespace(fstatfs=filesystem)), \
     patch.object(s, 'read_at', side_effect=document):
    assert s.create(scope) == 20 and chmod == [0o755] and closed == [10]
    existing[0] = True
    assert s.create(scope) == 20 and chmod == [0o755]
    for bad_owner, bad_mode in [(1000, 0o40755), (0, 0o40700), (0, 0o40777), (0, 0o41755), (0, 0o120755), (0, 0o100755)]:
        owner[0], mode[0] = bad_owner, bad_mode
        expect_raises((ValueError, OSError), lambda: s.create(scope))
    owner[0], mode[0] = 0, 0o40755
    for bad_scope, bad_group, bad_type in [('cpu', '', 'domain'), ('', 'cpu', 'domain'), ('', '', 'threaded')]:
        scope_enabled[0], enabled[0], kind[0] = bad_scope, bad_group, bad_type
        expect_raises(ValueError, lambda: s.create(scope))
assert chmod == [0o755] and removed == []
""")

    def test_generation_move_rechecks_the_pinned_caller_and_closes_privileged_handles(self):
        self.check('generation', r"""
from privileged_service import core
from privileged_service.operations.dedicated_cores import engine
scope = '/user.slice/user-1000.slice/session-7.scope'
current, alive, ticks, writes, closed = [scope], [True], [88], [], []
request = core.Request(1000, 42, 1000, None, [], 0, 0, core.Deadline(clock=lambda: 0), {}, prepared=(scope, 88), peer_fd=7)
def document(fd, name):
    if name == 'stat':
        return '42 (broker) S ' + '0 ' * 18 + str(ticks[0])
    if name == 'status':
        return 'Uid:\t1000\t1000\t1000\t1000\nTgid:\t42\n'
    assert name == 'cgroup'
    return '0::' + current[0] + '\n'
def write(fd, name, value, deadline):
    assert (fd, name, value) == (20, 'cgroup.procs', '42')
    writes.append(value)
    current[0] = scope + '/' + s.NAME
with patch.object(s, 'login_scope', return_value=scope), patch.object(s, 'create', return_value=20) as create, \
     patch.object(core, 'pidfd_pid', return_value=42), patch.object(core, 'lives', side_effect=lambda fd: alive[0]), \
     patch.object(engine, 'lives', side_effect=lambda fd: alive[0]), patch.object(core, 'read_at', side_effect=document), \
     patch.object(s, 'read_at', side_effect=document), patch.object(engine, 'read_at', side_effect=document), \
     patch.object(core.os, 'open', return_value=12), patch.object(core.os, 'close', side_effect=closed.append), \
     patch.object(engine, 'write', side_effect=write):
    assert s.join(request) == (core.APPLIED, b'', []) and writes == ['42'] and closed == [12, 12, 20]
    for changed in ['ended', 'replaced', 'scope']:
        current[0], alive[0], ticks[0] = scope, True, 88
        writes.clear(); closed.clear()
        def during_create(path, mode=changed):
            assert path == scope
            if mode == 'ended': alive[0] = False
            elif mode == 'replaced': ticks[0] = 89
            else: current[0] = scope + '/seeddesk-applications/launch-7'
            return 20
        create.side_effect = during_create
        expect_refused(lambda: s.join(request))
        assert writes == [] and closed[-1] == 20
    create.side_effect = None; current[0], alive[0], ticks[0] = scope, True, 88
    def ends_on_write(*args):
        write(*args)
        alive[0] = False
    with patch.object(engine, 'write', side_effect=ends_on_write):
        expect_refused(lambda: s.join(request), core.GONE)
""")

    def test_generation_operation_uses_only_the_kernel_socket_peer_and_closes_it_on_refusal(self):
        self.check('server', r"""
from privileged_service.core import Deadline, Refused, GONE
from privileged_service.network.operations.groups import OPERATIONS
from privileged_service.network import generation
operation = next(op for op in OPERATIONS if op.code == 24)
assert operation.descriptors == (0,) and not operation.nice and not operation.start
peer = os.open('/dev/null', os.O_RDONLY)
stream = FakeStream()
slots = threading.BoundedSemaphore(1)
assert slots.acquire(blocking=False)
def refuse(request):
    assert request.peer_fd == peer and request.peer_pid == 42 and request.fds == []
    raise Refused(GONE)
with patch.object(s, 'receive', return_value=(24, 0, 0, [])), patch.object(s, 'peer_pidfd', return_value=peer) as pinned, \
     patch.object(generation, 'caller', side_effect=refuse):
    s.answer(stream, 1000, (42, 1000, 1000), object(), threading.Lock(), slots, Deadline(clock=lambda: 0), {24: operation})
    pinned.assert_called_once()
assert stream.sent == [bytes([GONE])]
expect_raises(OSError, lambda: os.fstat(peer), err_no=errno.EBADF)
assert slots.acquire(blocking=False)
""")

    def test_packaged_unit_has_its_own_reviewed_capability_and_resource_budget(self):
        self.check('server', r"""
sys.path.insert(0, str(Path(sys.argv[1]) / 'scripts'))
import host_network_service as package
import host_privileged_service as original
import host_power_access
payload = dict(package.files(Path(sys.argv[1]).parent, host_power_access.Account('fixture', 1234)))
UNIT_PATH = 'usr/lib/systemd/system/seeddesk-network.service'
SOCKET_UNIT_PATH = 'usr/lib/systemd/system/seeddesk-network.socket'
PRIVILEGED_UNIT = dict(original.POLICY.read(Path(sys.argv[1]).parent, DESKTOP_ACCOUNT="null", DESKTOP_UID="1"))['usr/lib/systemd/system/seeddesk-privileged.service']
assert package.HELPER in payload and SOCKET_UNIT_PATH in payload
assert 'CapabilityBoundingSet=CAP_BPF CAP_NET_ADMIN\n' in payload[UNIT_PATH]
assert 'SystemCallFilter=@system-service bpf\n' in payload[UNIT_PATH]
assert 'LimitNOFILE=16384\n' in payload[UNIT_PATH]
unit_lines = payload[UNIT_PATH].splitlines()
# Writable only below the adopted logins, with only SeedDesk's bpffs directory.
assert [line for line in unit_lines if line.startswith('ReadWritePaths=')] == ['ReadWritePaths=/sys/fs/cgroup/user.slice -/run/seeddesk-network-bpf']
assert [line for line in unit_lines if line.startswith('BindPaths=')] == ['BindPaths=-/sys/fs/bpf/seeddesk-network:/run/seeddesk-network-bpf']
assert [line for line in unit_lines if line.startswith('BindReadOnlyPaths=')] == []
assert [line for line in unit_lines if line.startswith('ExecStartPre=')] == ['ExecStartPre=-+/usr/bin/mkdir -p -m 0700 /sys/fs/bpf/seeddesk-network']
for budget in ['NoNewPrivileges=yes', 'TasksMax=32', 'MemoryMax=256M', 'PrivateDevices=yes', 'PrivateTmp=yes', 'ProtectSystem=strict', 'ProtectKernelTunables=yes', 'RestrictAddressFamilies=AF_UNIX',
               'SystemCallArchitectures=native', 'RestrictRealtime=yes', 'ProtectHostname=yes', 'ProcSubset=pid']:
    assert budget + '\n' in payload[UNIT_PATH], budget
# PrivateNetwork remounts /sys, which holds the cgroup and bpffs mounts.
assert 'PrivateNetwork' not in payload[UNIT_PATH]
assert 'SocketUser=1234\nSocketMode=0600\n' in payload[SOCKET_UNIT_PATH]
assert 'CAP_BPF' not in PRIVILEGED_UNIT and 'LimitNOFILE=256\n' in PRIVILEGED_UNIT
assert '/run/seeddesk-network/control' in payload[SOCKET_UNIT_PATH]
assert 'seeddesk-privileged.socket' not in payload[SOCKET_UNIT_PATH]
assert 'RuntimeDirectory=' not in payload[UNIT_PATH]
""")

    def test_storage_recovery_closes_prior_login_links_and_validates_new_origins(self):
        self.check('server', r"""
from privileged_service.core import Deadline
class Collector:
    storage, machine_failure = True, None
    def attach_group(self, directory):
        assert directory in [43, 44]
        return [200 + directory, 300 + directory]
state = s.State()
state.ready, state.published, state.scope, state.collector = True, True, '/old', Collector()
state.links[(1, 2)] = [91, 92]
closed = []
with patch.object(s, 'login_scope', return_value='/new'), patch.object(s.groups, 'created_handles', return_value=[43, 44]) as validate, \
     patch.object(s.groups, 'identity', side_effect=lambda fd: (1, fd)), patch.object(s.os, 'close', side_effect=closed.append), \
     patch.object(s.os, 'fstat', return_value=SimpleNamespace(st_nlink=1)):
    state.initialize(1000, Deadline(clock=lambda: 0), threading.Lock())
    assert state.scope == '/new' and closed == [91, 92] and set(state.links) == {(1, 43), (1, 44)}
    validate.assert_called_once_with(1000)
    state.initialize(1000, Deadline(clock=lambda: 0), threading.Lock())
    assert validate.call_count == 1
""")

    def test_independent_dispatcher_and_bad_peer_never_reach_operations(self):
        self.check('server', r"""
from privileged_service.server import load_operations
assert not set(range(20, 30)).intersection(load_operations())
operations = s.load_operations()
assert set(operations) == {20, 21, 22, 23, 24, 25}
assert operations[21].descriptors == operations[25].descriptors == (1,)
# An adopted group comes from the broker's session view, whose mounts are
# copies: no pre-check reads its mount; validate_delegated reopens it.
assert operations[25].prepare is None
assert operations[20].descriptors == operations[22].descriptors == (0,)
assert operations[23].descriptors == (0, 1)
stream = FakeStream()
with patch.object(s, 'peer_credentials', return_value=(42, 2000, 2000)), patch.object(s.threading, 'Thread') as spawn:
    s.accept_one(SimpleNamespace(accept=lambda: (stream, None)), 1000, object(), threading.Lock(), threading.BoundedSemaphore(16), threading.Event(), operations)
    spawn.assert_not_called()
assert stream.closed and stream.sent == [bytes([s.NOT_YOURS])]
""")

    def test_foreground_requires_an_issued_group_and_the_exact_account_peer(self):
        self.check('groups', r"""
from privileged_service.core import NOT_YOURS
from privileged_service.network.operations import groups as operation
markers = {}
set_marker, get_marker, clear_marker = marker_patches(s, markers)
with tempfile.TemporaryDirectory() as temp, patch.object(s, 'ROOT', temp), patch.object(s, 'login_scope', return_value='/scope'), \
     patch.object(s, 'cgroup_directory'), patch.object(s.os, 'setxattr', side_effect=set_marker) as write, \
     patch.object(s.os, 'getxattr', side_effect=get_marker), patch.object(s.os, 'removexattr', side_effect=clear_marker) as clear:
    scope = Path(temp) / 'scope'
    scope.mkdir()
    handle, serial = s.create(1000)
    parent_key = ((scope / 'seeddesk-applications').stat().st_dev, (scope / 'seeddesk-applications').stat().st_ino), s.FRONT
    try:
        write.reset_mock()
        s.publish_front(handle, 1000)
        assert markers[parent_key] == f'launch-{serial}'.encode('ascii')
        s.publish_front(handle, 1000)
        assert write.call_count == 1, 'unchanged focus wrote the marker again'
        s.publish_front(None, 1000)
        s.publish_front(None, 1000)
        assert parent_key not in markers and clear.call_count == 1
        unregistered = scope / 'seeddesk-applications/launch-77'
        unregistered.mkdir()
        foreign = os.open(unregistered, os.O_PATH | os.O_DIRECTORY)
        try:
            expect_raises(OSError, lambda: s.publish_front(foreign, 1000), err_no=errno.ENODATA)
        finally:
            os.close(foreign)
        assert write.call_count == 1 and parent_key not in markers
    finally:
        os.close(handle)
for uid in (0, 2000):
    request = SimpleNamespace(uid=1000, peer_uid=uid, nice=0, start=0, fds=[42])
    with patch.object(s, 'fixed_cgroup_mount') as inode:
        expect_refused(lambda r=request: operation.prepare_front(r), NOT_YOURS)
        inode.assert_not_called()
request = SimpleNamespace(uid=1000, peer_uid=1000, nice=0, start=0, fds=[])
operation.prepare_front(request)
with patch.object(s, 'publish_front') as apply:
    assert operation.front(request) == (1, b'', [])
    apply.assert_called_once_with(None, 1000)
""")

    def test_an_adopted_group_is_the_accounts_own_immediate_delegated_launch_group(self):
        self.check('groups', r"""
import fcntl
uid = os.getuid()
def statfs(kind):
    def call(fd, buffer):
        ctypes.cast(buffer, ctypes.POINTER(ctypes.c_long))[0] = kind
        return 0
    return SimpleNamespace(fstatfs=call)
with tempfile.TemporaryDirectory() as temp, patch.object(s, 'ROOT', temp), patch.object(s, 'login_scope', return_value='/scope'), \
     patch.object(s, 'fixed_cgroup_mount') as mount:
    delegated = Path(temp) / 'scope/seeddesk/seeddesk-applications'
    delegated.mkdir(parents=True)
    for name in ('launch-7', 'launch-07', 'other-7'):
        (delegated / name).mkdir()
    (delegated / 'launch-7/child').mkdir()
    (Path(temp) / 'scope/seeddesk-applications/launch-8').mkdir(parents=True)
    opened = lambda relative: os.open(Path(temp) / relative, os.O_PATH | os.O_DIRECTORY)
    with patch.object(s.ctypes, 'CDLL', return_value=statfs(0x63677270)):
        fd = opened('scope/seeddesk/seeddesk-applications/launch-7')
        # The service reopens the group itself, for reading, and checks the
        # mount of its own descriptor: the broker's is a session view's copy.
        group = s.validate_delegated(fd, uid)
        assert group != fd and s.identity(group) == s.identity(fd)
        assert os.get_inheritable(group) is False
        assert fcntl.fcntl(group, fcntl.F_GETFL) & (os.O_ACCMODE | os.O_PATH) == os.O_RDONLY
        mount.assert_called_once_with(group)
        os.close(group)
        # A descriptor whose path names another group is refused.
        other = opened('scope/seeddesk/seeddesk-applications/other-7')
        with patch.object(s.os, 'readlink', return_value=temp + '/scope/seeddesk/seeddesk-applications/launch-7'):
            expect_raises(ValueError, lambda: s.validate_delegated(other, uid))
        os.close(other)
        # Another account's group is not this login's, wherever it stands.
        expect_raises(ValueError, lambda: s.validate_delegated(fd, uid + 1))
        os.close(fd)
        for relative in ('scope/seeddesk/seeddesk-applications/launch-07',
                         'scope/seeddesk/seeddesk-applications/other-7',
                         'scope/seeddesk/seeddesk-applications/launch-7/child',
                         'scope/seeddesk/seeddesk-applications',
                         'scope/seeddesk-applications/launch-8'):
            fd = opened(relative)
            try:
                expect_raises(ValueError, lambda: s.validate_delegated(fd, uid), detail=relative)
            finally:
                os.close(fd)
    with patch.object(s.ctypes, 'CDLL', return_value=statfs(0x01021994)):
        fd = opened('scope/seeddesk/seeddesk-applications/launch-7')
        try:
            expect_raises(ValueError, lambda: s.validate_delegated(fd, uid))
        finally:
            os.close(fd)
""")

    def test_adoption_attaches_counters_only_for_per_launch_storage(self):
        self.check('server', r"""
from privileged_service.core import Deadline
own_group = lambda: os.open('/', os.O_RDONLY | os.O_DIRECTORY)
def is_closed(fd):
    try: os.fstat(fd)
    except OSError: return True
    return False
for storage in (False, True):
    attached = []
    state = s.State(clock=lambda: 0.0)
    state.collector = SimpleNamespace(storage=storage, attach_group=lambda fd: attached.append(fd) or [])
    group = own_group()
    with patch.object(s.groups, 'validate_delegated', return_value=group) as validate, \
         patch.object(s.groups, 'identity', return_value=(1, 55)), \
         patch.object(s.os, 'fstat', return_value=SimpleNamespace(st_ino=55)):
        assert state.adopt(9, 1000, Deadline(clock=lambda: 0.0)) == (s.APPLIED, struct.pack('<Q', 55), [])
        validate.assert_called_once_with(9, 1000)
    # Counters attach to the service's own descriptor, which it then closes.
    assert attached == ([group] if storage else []) and is_closed(group)
    # The same group adopted again is attached once.
    if storage:
        group = own_group()
        with patch.object(s.groups, 'validate_delegated', return_value=group), \
             patch.object(s.groups, 'identity', return_value=(1, 55)), \
             patch.object(s.os, 'fstat', return_value=SimpleNamespace(st_ino=55)):
            state.adopt(9, 1000, Deadline(clock=lambda: 0.0))
        assert attached == [attached[0]] and is_closed(group)
# A refused group attaches nothing.
state = s.State(clock=lambda: 0.0)
state.collector = SimpleNamespace(storage=True, attach_group=lambda fd: (_ for _ in ()).throw(AssertionError('attached')))
with patch.object(s.groups, 'validate_delegated', side_effect=ValueError('not a launch group')):
    expect_raises(ValueError, lambda: state.adopt(9, 1000, Deadline(clock=lambda: 0.0)))
""")

    def test_group_provenance_identity_and_population_gate_empty_removal(self):
        self.check('groups', r"""
from contextlib import contextmanager
@contextmanager
def restrictive_umask():
    previous = os.umask(0o077)
    try: yield
    finally: os.umask(previous)
markers = {}
set_marker, get_marker, _ = marker_patches(s, markers)
with restrictive_umask(), tempfile.TemporaryDirectory() as temp, patch.object(s, 'ROOT', temp), \
     patch.object(s, 'login_scope', return_value='/scope'), patch.object(s, 'cgroup_directory'), \
     patch.object(s.os, 'setxattr', side_effect=set_marker), patch.object(s.os, 'getxattr', side_effect=get_marker):
    scope = Path(temp) / 'scope'
    scope.mkdir()
    handle, serial = s.create(1000)
    path = scope / 'seeddesk-applications' / ('launch-' + str(serial))
    try:
        assert serial == 1 and os.fstat(handle).st_ino == path.stat().st_ino
        assert path.stat().st_mode & 0o777 == 0o755 and path.parent.stat().st_mode & 0o777 == 0o755
        assert os.readlink(f'/proc/self/fd/{handle}') == str(path)
        assert [os.fstat(fd).st_ino for fd in s.created_handles(1000)] == [os.fstat(handle).st_ino]
        with patch.object(s, 'read_at', return_value='populated 1\nfrozen 0\n'), patch.object(s.os, 'rmdir') as remove:
            expect_raises(OSError, lambda: s.remove(handle, 1000), err_no=errno.EBUSY)
            remove.assert_not_called()
        with patch.object(s, 'read_at', return_value='populated 0\nfrozen 0\n'), patch.object(s.os, 'rmdir') as remove:
            s.remove(handle, 1000)
            assert remove.call_args.args == (path.name,)
        markers.clear()
        expect_raises(OSError, lambda: s.validate(handle, 1000), err_no=errno.ENODATA)
        assert list(s.created_handles(1000)) == []
        # A held O_PATH fd cannot name a replacement at the same path.
        path.rmdir(); path.mkdir()
        markers[(s.identity(handle), s.MARKER)] = b'created-v1'
        expect_raises(ValueError, lambda: s.validate(handle, 1000))
    finally:
        os.close(handle)
""")

    def test_fixed_modes_load_once_and_only_readonly_descriptors_are_returned(self):
        self.check('bpf', r"""
loads, attaches, closes, calls = [], [], [], []
def load(program, kind, name):
    loads.append((program, kind))
    return 100 + kind
def attach(program, group, kind):
    attaches.append((program, group, kind))
    return 200 + len(attaches)
def collector_patches(create_map_kw, attach_fn):
    return (patch.object(s, 'cgroup_directory'), patch.object(s, 'create_map', **create_map_kw),
            patch.object(s, 'readonly_map', return_value=19), patch.object(s, 'load', side_effect=load),
            patch.object(s, 'attach', side_effect=attach_fn), patch.object(s, 'element'),
            patch.object(s.os, 'open', return_value=42), patch.object(s.os, 'close', side_effect=closes.append))
from contextlib import ExitStack
with ExitStack() as stack:
    for p in collector_patches({'return_value': 17}, attach): stack.enter_context(p)
    collector = s.Collector(1)
    assert not collector.storage and len(loads) == 2 and len(attaches) == 2 and collector.links == [201, 202]
    collector.attach_group(43); collector.attach_group(44)
    assert len(loads) == 2 and len(attaches) == 6
    collector.close()
    assert {17, 100, 101, 201, 202}.issubset(closes)
loads.clear(); attaches.clear()
def reject_machine(program, group, kind):
    if group == 42: raise OSError(errno.EPERM, 'machine attach refused')
    return attach(program, group, kind)
with ExitStack() as stack:
    for p in collector_patches({'side_effect': [17, 18]}, reject_machine): stack.enter_context(p)
    collector = s.Collector(1)
    assert collector.storage and collector.machine_failure
    collector.attach_group(43); collector.attach_group(44)
    assert len(loads) == 4  # One pair per attempted mode, never per launch.
    collector.close()
unlinks = []
def filesystem(fd, result):
    assert fd == 42
    ctypes.cast(result, ctypes.POINTER(ctypes.c_long))[0] = 0xCAFE4A11
    return 0
def call(command, attr):
    calls.append((command, attr))
    if command in [6, 7]:
        pointer, fd, flags = struct.unpack('<QII', attr)
        assert ctypes.string_at(pointer) == b'/run/seeddesk-network-bpf/seeddesk-network-counters'
        assert (fd, flags) == ((17, 0) if command == 6 else (0, s.READ_ONLY))
        return 0 if command == 6 else 999
    assert struct.unpack_from('<I', attr)[0] == 999
    if command in [2, 3]: raise OSError(errno.EPERM, 'read-only template')
    assert command == 1
    return 0
with patch.object(s, 'call', side_effect=call), patch.object(s.os, 'open', return_value=42), \
     patch.object(s.os, 'fstat', return_value=SimpleNamespace(st_mode=0o40700, st_uid=0)), \
     patch.object(s._LIBC, 'fstatfs', side_effect=filesystem), \
     patch.object(s.os, 'unlink', side_effect=lambda name, dir_fd: unlinks.append((name, dir_fd))), \
     patch.object(s.os, 'close', side_effect=closes.append):
    template = s.readonly_map(17)
    assert template == 999 and len(s.element(1, template, bytes(8), bytes(16))) == 16
    for command, value in [(2, bytes(16)), (3, None)]:
        expect_raises(OSError, lambda cmd=command, val=value: s.element(cmd, template, bytes(8), val), err_no=errno.EPERM)
assert [command for command, _ in calls] == [6, 7, 1, 2, 3]
assert unlinks == [(s.PIN_NAME, 42), (s.PIN_NAME, 42)] and closes[-1] == 42
from privileged_service.network import server
from privileged_service.core import Deadline
state = server.State()
state.ready, state.scope = True, '/scope'
state.collector = SimpleNamespace(map=17, readonly=999, storage=False)
with patch.object(server, 'login_scope', return_value='/scope'), patch.object(server.os, 'dup', return_value=998) as duplicate, \
     patch.object(server.os, 'pidfd_open', return_value=997):
    assert state.counters(1000, Deadline(clock=lambda: 0)) == (server.APPLIED, b'\1', [998, 997])
    duplicate.assert_called_once_with(999)
""")

    def test_bounded_pruning_finishes_iteration_before_deleting_cells(self):
        self.check('bpf', r"""
keys = [struct.pack('<Q', x) for x in [0, 10, 11]]
removed, ended = [], [False]
def element(command, fd, key, value=None, flags=0):
    if command == 4:
        index = 0 if key is None else keys.index(key) + 1
        if index == len(keys): ended[0] = True; raise OSError(errno.ENOENT, 'end')
        return keys[index]
    if command == 1: return bytes(16)
    assert command == 3 and ended[0]
    removed.append(key)
collector = object.__new__(s.Collector)
collector.map, collector.storage = 17, False
collector.states = {key: (bytes(16), 0) for key in keys[1:]}
with patch.object(s, 'element', side_effect=element):
    collector.prune(now=61)
assert removed == keys[1:] and collector.states == {}
""")

    def test_request_cleanup_closes_every_fd_and_releases_the_worker_slot(self):
        self.check('server', r"""
from privileged_service.core import Deadline, Operation
incoming = os.open('/dev/null', os.O_RDONLY)
outgoing = os.open('/dev/null', os.O_RDONLY)
stream = FakeStream(fail_send=OSError('disconnected'))
slots = threading.BoundedSemaphore(1)
assert slots.acquire(blocking=False)
operations = {20: Operation(20, lambda request: (s.APPLIED, b'', [outgoing]))}
with patch.object(s, 'receive', return_value=(20, 0, 0, [incoming])), patch.object(s, 'send', side_effect=OSError('disconnected')):
    s.answer(stream, 1000, (42, 1000, 1000), object(), threading.Lock(), slots, Deadline(clock=lambda: 0), operations)
for descriptor in [incoming, outgoing]:
    expect_raises(OSError, lambda d=descriptor: os.fstat(d), err_no=errno.EBADF)
assert stream.closed and slots.acquire(blocking=False)
""")

    def test_counter_initialization_retries_with_backoff_without_using_a_request_budget(self):
        self.check('server', r"""
from privileged_service.core import Deadline
clock, lock, attempts = [0.0], threading.Lock(), []
collector = SimpleNamespace(storage=False, machine_failure=None, readonly=17)
def initialize(loopback):
    assert not lock.locked(), 'BPF initialization held the mutation lock'
    attempts.append(loopback)
    if len(attempts) == 1: raise OSError('temporary BPF failure')
    clock[0] += 2.0  # longer than a request, inside the separate recovery budget
    return collector
state = s.State(clock=lambda: clock[0])
with patch.object(s, 'login_scope', return_value='/scope'), patch.object(s.bpf, 'Collector', side_effect=initialize):
    state.initialize(1000, Deadline(s.RECOVERY_SECONDS, clock=lambda: clock[0]), lock)
    assert not state.ready and state.collector is None and len(attempts) == 1
    clock[0] = 0.5
    state.initialize(1000, Deadline(s.RECOVERY_SECONDS, clock=lambda: clock[0]), lock)
    assert len(attempts) == 1
    clock[0] = 1.0
    state.initialize(1000, Deadline(s.RECOVERY_SECONDS, clock=lambda: clock[0]), lock)
    assert state.ready and state.collector is collector and len(attempts) == 2
    # A request can only read readiness. It cannot initialize or recover BPF.
    with patch.object(s.os, 'dup', return_value=18), patch.object(s.os, 'pidfd_open', return_value=19):
        assert state.counters(1000, Deadline(clock=lambda: clock[0])) == (s.APPLIED, b'\1', [18, 19])
    assert len(attempts) == 2
""")

    def test_groups_created_during_storage_recovery_are_attached_exactly_once(self):
        self.check('server', r"""
from privileged_service.core import Deadline
clock, lock, attached = [0.0], threading.Lock(), []
state = s.State(clock=lambda: clock[0])
class Collector:
    storage, machine_failure = True, None
    def attach_group(self, directory):
        assert lock.locked()
        attached.append(directory)
        return []
    def close(self): pass
def snapshot(uid):
    yield 43
    assert not state.ready
    clock[0] = 2.0
    with lock:
        assert state.create(uid, Deadline(clock=lambda: clock[0])) == (s.APPLIED, struct.pack('<QQ', 7, 87), [87])
    # Include the new group too, as a concurrent enumeration may do.
    yield 44
with patch.object(s, 'login_scope', return_value='/scope'), patch.object(s.bpf, 'Collector', return_value=Collector()), \
     patch.object(s.groups, 'created_handles', side_effect=snapshot), \
     patch.object(s.groups, 'identity', side_effect=lambda fd: (1, 44 if fd == 87 else fd)), \
     patch.object(s.groups, 'create', return_value=(87, 7)), \
     patch.object(s.groups, 'validate', return_value=(88, 44, 'launch-7')), \
     patch.object(s.os, 'close'), patch.object(s.os, 'fstat', side_effect=lambda fd: SimpleNamespace(st_nlink=1, st_ino=fd)):
    state.initialize(1000, Deadline(s.RECOVERY_SECONDS, clock=lambda: clock[0]), lock)
assert state.ready and attached == [43, 44] and set(state.links) == {(1, 43), (1, 44)}
""")

    def test_group_mount_provenance_accepts_private_bind_and_refuses_fuse_before_fstat(self):
        self.check('groups', r"""
from privileged_service.core import Deadline, Request, prepare_request
from privileged_service.network.operations.groups import OPERATIONS
host = b'42 1 0:9 / /sys/fs/cgroup rw - cgroup2 cgroup rw\n'
tables = lambda pid1, own: lambda path, mode: io.BytesIO(b'mnt_id:\t84\n' if 'fdinfo' in path else pid1 if path == '/proc/1/mountinfo' else own)
request = Request(1000, 42, 1000, None, [7], 0, 0, Deadline(clock=lambda: 0), {})
private = b'84 1 0:9 / /sys/fs/cgroup rw - cgroup2 cgroup rw\n'
with patch('builtins.open', side_effect=tables(host, private)), patch.object(s.os, 'fstat', side_effect=AssertionError('prepare examined an inode')):
    assert prepare_request(request, OPERATIONS[1]).stream is None
for bad_private in [b'84 1 0:9 / /sys/fs/cgroup rw - fuse.fake fake rw\n',
                    b'84 1 0:9 /other /sys/fs/cgroup rw - cgroup2 cgroup rw\n',
                    b'84 1 0:9 / /other rw - cgroup2 cgroup rw\n']:
    with patch('builtins.open', side_effect=tables(host, bad_private)), \
         patch.object(s.os, 'fstat', side_effect=AssertionError('foreign inode reached fstat')), \
         patch.object(s.ctypes, 'CDLL', side_effect=AssertionError('foreign inode reached fstatfs')):
        expect_raises(ValueError, lambda: prepare_request(request, OPERATIONS[1]))
        expect_raises(ValueError, lambda: s.cgroup_directory(7))
# The unit's writable user.slice bind counts only in its own mount table.
bind = b'84 1 0:9 /user.slice /sys/fs/cgroup/user.slice rw - cgroup2 cgroup rw\n'
with patch('builtins.open', side_effect=tables(host, bind)):
    s.fixed_cgroup_mount(7)
for pid1, own in [(bind, b''),
                  (host, b'84 1 0:9 /user.slice /sys/fs/cgroup rw - cgroup2 cgroup rw\n'),
                  (host, b'84 1 0:9 /system.slice /sys/fs/cgroup/system.slice rw - cgroup2 cgroup rw\n'),
                  (host, b'84 1 0:9 /user.slice /sys/fs/cgroup/user.slice rw - fuse.fake fake rw\n')]:
    with patch('builtins.open', side_effect=tables(pid1, own)):
        expect_raises(ValueError, lambda: s.fixed_cgroup_mount(7))
""")

    def test_recovery_attachment_exceeding_its_step_budget_closes_all_links_and_retries(self):
        self.check('server', r"""
from privileged_service.core import Deadline
clock, closed, lock = [0.0], [], threading.Lock()
state = s.State(clock=lambda: clock[0])
class Collector:
    storage, machine_failure = True, None
    def attach_group(self, directory):
        assert lock.locked()
        clock[0] += 0.251
        return [61, 62]
    def close(self): closed.append('collector')
with patch.object(s, 'login_scope', return_value='/scope'), patch.object(s.bpf, 'Collector', return_value=Collector()), \
     patch.object(s.groups, 'created_handles', return_value=[43]), patch.object(s.groups, 'identity', return_value=(1, 43)), \
     patch.object(s.os, 'fstat', return_value=SimpleNamespace(st_nlink=1)), patch.object(s.os, 'close', side_effect=closed.append):
    state.initialize(1000, Deadline(s.RECOVERY_SECONDS, clock=lambda: clock[0]), lock)
assert not state.ready and state.links == {} and state.collector is None
assert closed == [61, 62, 'collector'] and state.retry_at == 1.251
""")
