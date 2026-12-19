"""Independent fixtures of the installed service and its fixed operations."""
import unittest

from privileged_service_fixture import run_isolated_check


class ComponentTests(unittest.TestCase):
    def check(self, module, program):
        run_isolated_check(self, "privileged_service." + module, program)

    def test_login_reader_refuses_account_owned_or_writable_record_and_parent(self):
        self.check('core', r"""
for directory, kind in [(False, stat.S_IFREG), (True, stat.S_IFDIR)]:
    for uid, mode, accepted in [(0, 0o644, True), (1000, 0o644, False), (0, 0o664, False), (0, 0o666, False)]:
        meta = SimpleNamespace(st_uid=uid, st_mode=kind | mode)
        if accepted:
            s.trusted_metadata(meta, directory=directory)
        else:
            expect_raises(ValueError, lambda: s.trusted_metadata(meta, directory=directory))
    expect_raises(ValueError, lambda: s.trusted_metadata(SimpleNamespace(st_uid=0, st_mode=stat.S_IFLNK | 0o777), directory=directory))

# Exercise the reader, including its descriptor-relative leaf resolution,
# rather than only the metadata predicate above.
class Record(io.BytesIO):
    def fileno(self): return 22
for parent_uid, parent_mode, record_uid, record_mode, accepted in [
    (0, 0o711, 0, 0o644, True),
    (1000, 0o711, 0, 0o644, False),
    (0, 0o777, 0, 0o644, False),
    (0, 0o711, 1000, 0o644, False),
    (0, 0o711, 0, 0o664, False),
]:
    opened, closed = [], []
    def opening(path, flags, **kwargs):
        opened.append(path)
        assert flags & os.O_NOFOLLOW
        if path == '/run/seeddesk':
            assert flags & os.O_DIRECTORY and flags & os.O_PATH and not kwargs
            return 10
        assert path == 'login-session' and kwargs == {'dir_fd': 10}
        return 22
    metadata = {10: SimpleNamespace(st_uid=parent_uid, st_mode=stat.S_IFDIR | parent_mode),
                22: SimpleNamespace(st_uid=record_uid, st_mode=stat.S_IFREG | record_mode)}
    with patch.object(s.os, 'open', side_effect=opening), patch.object(s.os, 'fstat', side_effect=metadata.__getitem__), \
         patch.object(s.os, 'fdopen', return_value=Record(b'/fixed/login\n')), patch.object(s.os, 'close', side_effect=closed.append):
        if accepted:
            assert s.trusted_document(s.LOGIN_RECORD) == '/fixed/login\n'
        else:
            expect_raises(ValueError, lambda: s.trusted_document(s.LOGIN_RECORD))
    assert closed == [10]
    assert opened == (['/run/seeddesk'] if (parent_uid != 0 or parent_mode & 0o022) else ['/run/seeddesk', 'login-session'])

# Traverse an actual non-listable parent, as the account does at mode 0711.
# Only ownership is supplied as a root fact; kernel permission and descriptor
# resolution use real files and syscalls.
with tempfile.TemporaryDirectory() as temporary:
    parent = Path(temporary) / 'protected'
    parent.mkdir()
    publish(parent / 'login-session', '/fixed/login\n')
    parent.chmod(0o111)
    actual_open = os.open
    try:
        with patch.object(s.os, 'open', side_effect=lambda path, flags, **kw: actual_open(parent if path == '/run/seeddesk' else path, flags, **kw)), \
             patch.object(s.os, 'fstat', side_effect=root_fstat()):
            assert s.trusted_document(s.LOGIN_RECORD) == '/fixed/login\n'
    finally:
        parent.chmod(0o700)

# A preserved record is only a selector for this account's existing scope.
# Retirement revokes it; a similarly named foreign account/login never gains
# a route through the retained document.
scope = '/sys/fs/cgroup/user.slice/user-1000.slice/session-7.scope'
with patch.object(s, 'trusted_document', return_value=scope), patch.object(s.os, 'open', side_effect=FileNotFoundError):
    expect_raises(FileNotFoundError, lambda: s.login_scope(1000))
for foreign in ['/sys/fs/cgroup/user.slice/user-1001.slice/session-7.scope', '/sys/fs/cgroup/system.slice/seeddesk.service']:
    with patch.object(s, 'trusted_document', return_value=foreign), patch.object(s.os, 'open') as opening:
        expect_raises(ValueError, lambda: s.login_scope(1000))
        opening.assert_not_called()
""")

    def test_service_checks_all_three_uids_and_exact_cgroup_boundaries(self):
        self.check('core', r"""
assert s.own_uids('Uid:\t1000\t1000\t1000\t1000', 1000)
for fields in ['0 1000 1000 1000', '1000 0 1000 1000', '1000 1000 0 1000', '1000 1000']:
    assert not s.own_uids('Uid: ' + fields, 1000)
assert s.unified_group('9:memory:/wrong\n0::/seeddesk-background-work.service/work\n') == s.LEAF
assert s.below(s.LEAF, s.BACKGROUND)
assert s.below(s.BACKGROUND + '/job-3', s.BACKGROUND)
assert not s.below(s.BACKGROUND + '-foreign/job', s.BACKGROUND)
for document in ['', '0::relative']:
    expect_raises(ValueError, lambda doc=document: s.unified_group(doc))
""")

    def test_enrollment_is_self_only_account_wide_one_way_and_confirmed(self):
        self.check('operations.enrollment', r"""
with tempfile.TemporaryDirectory() as temporary:
    root = Path(temporary)
    publish(root / 'status', 'Uid: 1000 1000 1000 1000')
    publish(root / 'cgroup', '0::/user.slice/user-1000.slice/session-external.scope\n')
    publish(root / 'oom_score_adj', '0')
    calls = []
    def move(pid):
        calls.append(pid)
        publish(root / 'cgroup', '0::' + s.LEAF + '\n')
    with patch.object(s, 'target', lambda fd, uid, start: (4242, os.open(root, os.O_RDONLY | os.O_DIRECTORY))), \
         patch.object(s, 'login_scope', lambda uid: '/user.slice/user-1000.slice/session-adopted.scope'), \
         patch.object(s, 'lives', lambda fd: True), patch.object(s, 'move_background', move), \
         patch.object(s, 'pidfd_pid', lambda fd: 4242):
        assert s.enroll(7, 1000, 7777, 1000, peer_fd=9) == s.NOT_YOURS
        assert not calls and (root / 'oom_score_adj').read_text() == '0'
        assert s.enroll(7, 1000, 4242, 1000, peer_fd=9) == s.APPLIED
        assert calls == [4242] and (root / 'oom_score_adj').read_text() == '1000'
        assert s.enroll(7, 1000, 9999, 0) == s.NOT_YOURS
        assert s.OPERATION.descriptors == (1,)
        publish(root / 'oom_score_adj', '0')
        with patch.object(s, 'lives', side_effect=[True, True, True, False]):
            assert s.enroll(7, 1000, 4242, 1000, peer_fd=9) == s.GONE
        assert (root / 'oom_score_adj').read_text() == '0'
""")

    def test_complete_census_uses_native_library_retries_short_buffer_and_bounds_document(self):
        self.check('operations.census', r"""
from privileged_service import core as c, server
import json
calls = []
sample_doc = json.dumps(dict(
    schema=1, sampled_monotonic_ns=123, available=True, delay_accounting=True,
    clock_ticks_per_second=100,
    processes=[dict(pid=10, start_ticks=777, read_bytes=1, write_bytes=2, cancelled_write_bytes=3, blkio_delay_ticks=7)],
), separators=(',', ':')).encode()
mode = ['ok']
class FakeLib:
    def seeddesk_census_json(self, root_bytes, sampled_ns, clk, buf, cap):
        calls.append((root_bytes, sampled_ns, clk, cap))
        if mode[0] == 'ok':
            ctypes.memmove(buf, sample_doc, len(sample_doc))
            return len(sample_doc)
        if mode[0] == 'retry':
            if cap < c.MAX_DOCUMENT:
                return -2
            ctypes.memmove(buf, sample_doc, len(sample_doc))
            return len(sample_doc)
        if mode[0] == 'oversized':
            return -3
        return -1

with patch.object(s, '_library', return_value=FakeLib()):
    result = s.census(Path('/proc'))
    assert set(result) == {'schema', 'sampled_monotonic_ns', 'available', 'delay_accounting', 'clock_ticks_per_second', 'processes'}
    assert result['available'] and result['schema'] == 1
    assert result['processes'] == [dict(pid=10, start_ticks=777, read_bytes=1, write_bytes=2, cancelled_write_bytes=3, blkio_delay_ticks=7)]
    assert calls[-1][0] == b'/proc' and calls[-1][3] == s.INITIAL_BUFFER_BYTES

    # Short initial buffer (-2) retries once at MAX_DOCUMENT.
    calls.clear()
    mode[0] = 'retry'
    assert s.sample_bytes(Path('/proc')) == sample_doc
    assert [cap for _, _, _, cap in calls] == [s.INITIAL_BUFFER_BYTES, c.MAX_DOCUMENT]

    # Document above MAX_DOCUMENT (-3) raises ValueError; unreadable root (-1) raises OSError.
    mode[0] = 'oversized'
    expect_raises(ValueError, lambda: s.sample_bytes(Path('/proc')))
    mode[0] = 'fail'
    expect_raises(OSError, lambda: s.sample_bytes(Path('/proc')))

    # handle() works with both a plain cached dict and a SamplerCache and refuses > MAX_DOCUMENT.
    mode[0] = 'ok'
    cache = server.SamplerCache({4: s.OPERATION})
    outcome, framed = s.handle(SimpleNamespace(cached=cache, deadline=c.Deadline()))
    assert outcome == c.APPLIED and struct.unpack('<I', framed[:4])[0] == len(sample_doc) and framed[4:] == sample_doc
    expect_refused(lambda: s.handle(SimpleNamespace(cached={4: b'x' * (c.MAX_DOCUMENT + 1)}, deadline=c.Deadline())), c.FAILED)

unavail = json.loads(s.unavailable_census())
assert unavail['schema'] == 1 and unavail['available'] is False and unavail['delay_accounting'] is False and unavail['processes'] == []
assert c.stat_fields(stat_line()) == (777, 31, 'S')
assert c.io_values('wchar: 999\nread_bytes: 4096\n') == dict(read_bytes=4096, write_bytes=0, cancelled_write_bytes=0)
""")

    def test_process_io_samples_on_demand_coalesces_bursts_and_stays_idle_without_polling(self):
        self.check('server', r"""
from privileged_service import core as c
clock = [10.0]
samples = []
def take_sample():
    samples.append(clock[0])
    return f'sample-{len(samples)}'.encode()

op = c.Operation(4, lambda request: (c.APPLIED, request.cached.read(4, request.deadline)),
                 sample=take_sample, unavailable=lambda: b'unavailable', service='process-io')
cache = s.SamplerCache({4: op}, fresh_seconds=0.9, clock=lambda: clock[0])

# Idle creation performs zero scans.
assert samples == []

# First request computes a fresh sample; bursts within fresh_seconds reuse it.
assert cache.read(4, c.Deadline(clock=lambda: clock[0])) == b'sample-1'
assert samples == [10.0]
clock[0] = 10.5
assert cache.read(4, c.Deadline(clock=lambda: clock[0])) == b'sample-1'
assert samples == [10.0]

# Next 1 Hz tick (>= 0.9s later) computes a fresh sample.
clock[0] = 11.0
assert cache.read(4, c.Deadline(clock=lambda: clock[0])) == b'sample-2'
assert samples == [10.0, 11.0]

# Sample failure caches unavailable() cleanly.
fail_op = c.Operation(4, lambda request: (c.APPLIED, b''),
                      sample=lambda: (_ for _ in ()).throw(OSError('proc unreadable')),
                      unavailable=lambda: b'unavailable', service='process-io')
fail_cache = s.SamplerCache({4: fail_op}, fresh_seconds=0.9, clock=lambda: clock[0])
assert fail_cache.read(4, c.Deadline(clock=lambda: clock[0])) == b'unavailable'

# Concurrent callers share one in-flight scan, even when the scan takes longer than fresh_seconds.
entered = threading.Event()
release = threading.Event()
concurrent_calls = []
def slow_sample():
    concurrent_calls.append(clock[0])
    entered.set()
    release.wait(5)
    clock[0] += 1.5  # Exceeds fresh_seconds while in flight.
    return b'shared-sample'

shared_op = c.Operation(4, lambda request: (c.APPLIED, b''),
                        sample=slow_sample, unavailable=lambda: b'unavailable', service='process-io')
shared_cache = s.SamplerCache({4: shared_op}, fresh_seconds=0.9, clock=lambda: clock[0])
results = []
waiter_entered = threading.Event()
real_wait = shared_cache._condition.wait
def recording_wait(timeout=None):
    # Called while holding shared_cache._condition; first cannot acquire the
    # condition to notify until real_wait atomically registers this waiter and
    # releases the lock.
    waiter_entered.set()
    return real_wait(timeout=timeout)
shared_cache._condition.wait = recording_wait
first = threading.Thread(target=lambda: results.append(shared_cache.read(4, c.Deadline(seconds=5, clock=lambda: 0.0))))
first.start()
assert entered.wait(5)
# Waiter blocks on the in-flight scan and receives its exact result without starting a second scan.
second = threading.Thread(target=lambda: results.append(shared_cache.read(4, c.Deadline(seconds=5, clock=lambda: 0.0))))
second.start()
assert waiter_entered.wait(5)
release.set()
first.join(5)
second.join(5)
assert results == [b'shared-sample', b'shared-sample'] and len(concurrent_calls) == 1

# A waiter whose deadline already expired refuses with FAILED without waiting forever.
entered.clear()
release.clear()
slow_cache = s.SamplerCache({4: shared_op}, fresh_seconds=0.9, clock=lambda: clock[0])
holder = threading.Thread(target=lambda: slow_cache.read(4, c.Deadline(seconds=5, clock=lambda: 0.0)))
holder.start()
assert entered.wait(5)
expired_clock = [0.0]
expired = c.Deadline(seconds=1.0, clock=lambda: expired_clock[0])
expired_clock[0] = 2.0
expect_refused(lambda: slow_cache.read(4, expired), c.FAILED)
release.set()
holder.join(5)

# serve('process-io') neither starts a background polling thread nor samples when idle.
sampled_during_serve = []
idle_op = c.Operation(4, lambda request: (c.APPLIED, b''),
                      sample=lambda: sampled_during_serve.append(True) or b'x',
                      unavailable=lambda: b'u', service='process-io')
fake_listener = SimpleNamespace(settimeout=lambda t: None)
with patch.object(s, 'account_uid', return_value=1000), \
     patch.object(s, 'activated_listener', return_value=fake_listener), \
     patch.object(s, 'load_operations', return_value={4: idle_op}), \
     patch.object(s, 'accept_handoff', return_value=False), \
     patch.object(s.threading, 'Thread', side_effect=AssertionError('idle service must not spawn a polling thread')):
    s.serve(['process-io'])
assert sampled_during_serve == []
""")

    def test_fresh_io_keeps_identity_cancellation_and_unavailable_counters(self):
        self.check('operations.process_io', r"""
with tempfile.TemporaryDirectory() as temporary:
    root = Path(temporary)
    publish(root / 'stat', stat_line())
    publish(root / 'cgroup', '0::' + s.BACKGROUND + '/job-3\n')
    publish(root / 'io', 'read_bytes: 10\nwrite_bytes: 50\ncancelled_write_bytes: 7\n')
    with patch.object(s, 'target', lambda fd, uid, start: (4242, os.open(root, os.O_RDONLY | os.O_DIRECTORY))), \
         patch.object(s, 'lives', lambda fd: True):
        assert s.struct.unpack('<QQQQ', s.process_io(7, 1000, 777)) == (777, 10, 50, 7)
        for contents in ['read_bytes: invalid\nwrite_bytes: 50', 'read_bytes: 10']:
            publish(root / 'io', contents)
            expect_refused(lambda: s.process_io(7, 1000, 777), s.FAILED)
        (root / 'io').unlink()
        expect_raises(FileNotFoundError, lambda: s.process_io(7, 1000, 777))
""")

    def test_priority_keeps_two_passes_account_wide_control_and_background_refusal(self):
        self.check('operations.priority', r"""
with tempfile.TemporaryDirectory() as temporary:
    root = Path(temporary)
    publish(root / 'cgroup', '0::/user.slice/user-1000.slice/user@1000.service\n')
    for tid in [10, 11]:
        thread = root / 'task' / str(tid)
        publish(thread / 'stat', stat_line())
        publish(thread / 'status', 'Uid: 1000 1000 1000 1000')
    calls = []
    def target(fd, uid, start):
        assert uid == 1000 and start == 777
        return 4242, os.open(root, os.O_RDONLY | os.O_DIRECTORY)
    with patch.object(s, 'target', target), patch.object(s, 'lives', lambda fd: True), \
         patch.object(s.os, 'setpriority', lambda kind, tid, nice: calls.append((tid, nice))):
        assert s.priority(7, 1000, 777, -10) == s.APPLIED
        assert sorted(calls) == [(10, -10), (10, -10), (11, -10), (11, -10)]
        calls.clear()
        assert s.priority(7, 1000, 777, -11) == s.MALFORMED
        assert not calls
        with patch.object(s, 'MAX_PRIORITY_THREADS', 1):
            assert s.priority(7, 1000, 777, 19) == s.FAILED
        assert not calls  # An oversized first pass changes no thread.
        publish(root / 'cgroup', '0::' + s.BACKGROUND + '/job-3\n')
        assert s.priority(7, 1000, 777, 19) == s.BACKGROUND_WORK
        assert not calls
""")

    def test_protocol_requires_pidfds_for_mutations_and_never_accepts_account_arguments(self):
        self.check('core', r"""
from privileged_service.server import load_operations
operations = load_operations()
valid = s.HEADER.pack(b'SDV1', 4, 0, 0)
assert s.receive(FakeStream(valid), operations, s.Deadline(clock=lambda: 0.0)) == (4, 0, 0, [])
for header in [s.HEADER.pack(b'SDV2', 4, 0, 0), s.HEADER.pack(b'SDV1', 2, 0, 0), s.HEADER.pack(b'SDV1', 4, 1000, 0), valid[:5] + b'uid' + valid[8:]]:
    expect_refused(lambda h=header: s.receive(FakeStream(h), operations, s.Deadline(clock=lambda: 0.0)), s.MALFORMED)
# The retired sleep operations: an installed older broker gets the same
# typed refusal as any unknown operation and reports sleep as failed.
for retired in range(50, 56):
    assert retired not in operations
    expect_refused(lambda r=retired: s.receive(FakeStream(s.HEADER.pack(b'SDV1', r, 0, 0)), operations, s.Deadline(clock=lambda: 0.0)), s.MALFORMED)
with tempfile.TemporaryFile() as file:
    expect_raises(ValueError, lambda: s.pidfd_pid(file.fileno()))
""")

    def test_one_request_deadline_bounds_trickling_bytes_and_releases_descriptors(self):
        self.check('core', r"""
from privileged_service.server import load_operations
clock = [0.0]
class TricklingStream(FakeStream):
    def recvmsg(self, *args):
        clock[0] += 0.3
        return super().recvmsg(*args)
    def recv(self, size):
        clock[0] += 0.3
        return b'D'
with tempfile.TemporaryFile() as file:
    descriptor = os.dup(file.fileno())
    stream = TricklingStream(b'S', descriptors=(descriptor,))
    deadline = s.Deadline(clock=lambda: clock[0])
    expect_refused(lambda: s.receive(stream, load_operations(), deadline), s.FAILED)
    assert clock[0] < 1.3 and stream.timeouts == [1.0, 0.7, 0.4, 0.10000000000000009]
    expect_raises(OSError, lambda: os.fstat(descriptor))
""")

    def test_dispatcher_authenticates_unsigned_accounts_before_slots_and_survives_failures(self):
        self.check('server', r"""
from privileged_service import core as c
uid = 2**31 + 17
class Workers:
    def __init__(self):
        self.claims, self.releases, self.room = 0, 0, True
    def acquire(self, **arguments):
        assert arguments == {'blocking': False}
        self.claims += 1
        return self.room
    def release(self):
        self.releases += 1
workers = Workers()
delays = []
stop = SimpleNamespace(wait=delays.append)
stream_for = lambda account: FakeStream(account=account, check_blocking=True)
other = stream_for(uid + 1)
assert c.peer_credentials(stream_for(uid)) == (42, uid, 2**31 + 31)
s.accept_one(SimpleNamespace(accept=lambda: (other, None)), uid, {}, None, workers, stop, {})
assert workers.claims == 0 and other.closed and other.sent == [bytes([c.NOT_YOURS])]
s.accept_one(SimpleNamespace(accept=lambda: (_ for _ in ()).throw(OSError('temporary accept failure'))), uid, {}, None, workers, stop, {})
assert delays == [0.05]
ours = stream_for(uid)
with patch.object(s.threading, 'Thread', side_effect=RuntimeError('thread exhausted')):
    s.accept_one(SimpleNamespace(accept=lambda: (ours, None)), uid, {}, None, workers, stop, {})
assert workers.claims == 1 and workers.releases == 1 and ours.closed
failed = stream_for(uid)
with patch.object(s.threading, 'Thread', return_value=SimpleNamespace(start=lambda: (_ for _ in ()).throw(RuntimeError('thread could not start')))):
    s.accept_one(SimpleNamespace(accept=lambda: (failed, None)), uid, {}, None, workers, stop, {})
assert workers.claims == 2 and workers.releases == 2 and failed.closed
workers.room = False
busy = stream_for(uid)
s.accept_one(SimpleNamespace(accept=lambda: (busy, None)), uid, {}, None, workers, stop, {})
assert workers.claims == 3 and workers.releases == 2 and busy.closed and busy.sent == [bytes([c.FAILED])]
workers.room = True
started = []
with patch.object(s.threading, 'Thread', return_value=SimpleNamespace(start=lambda: started.append(True))):
    live = stream_for(uid)
    s.accept_one(SimpleNamespace(accept=lambda: (live, None)), uid, {}, None, workers, stop, {})
assert started == [True] and workers.claims == 4 and workers.releases == 2 and not live.closed
live.close()  # The recording worker owns no real task.
""")

    def test_control_hands_unprivileged_operations_to_their_own_services_on_the_same_connection(self):
        self.check('server', r"""
from privileged_service import core as c
operations = s.load_operations()
assert {code: operations[code].service for code in (3, 4, 5, 7)} == {3: 'priority', 4: 'process-io', 5: 'process-io', 7: 'process-io'}
assert all(operation.service == 'control' for code, operation in operations.items() if code not in (3, 4, 5, 7))
for arguments in [['census'], ['process-io', 'priority'], ['control', '']]:
    expect_raises(ValueError, lambda args=arguments: s.serve(args))
class Now:
    def __init__(self, target, args, kwargs, daemon): self.run = lambda: target(*args, **kwargs)
    def start(self): self.run()
seen = []
local = {code: operation for code, operation in operations.items() if operation.service == 'process-io'}
local[5] = c.Operation(5, lambda request: (seen.append(request) or c.APPLIED, b'counters'),
                       descriptors=(1,), start=True, service='process-io')
with tempfile.TemporaryDirectory() as temporary:
    path = os.path.join(temporary, 'process-io')
    listener = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM); listener.bind(path); listener.listen(4)
    listener.settimeout(0.01)
    accounts = {'handoff': 0, 'client': 1000}
    def credentials(stream):
        # The handoff's listener is systemd's (root); its connecting peer is
        # the control service; anything else is the client's connection.
        if stream.getpeername() == path:
            return (1, 0, 0)
        if stream.getsockname() == path:
            return (1, accounts['handoff'], 0)
        return (42, accounts['client'], 1000)
    def hand(operation, start, descriptors):
        client, served = socket.socketpair()
        client.settimeout(1)
        released = []
        # Both names lead to this one fixture service, so a misrouted operation reaches it.
        with patch.dict(s.SERVICES, {'process-io': path, 'priority': path}), patch.object(s, 'peer_credentials', side_effect=credentials), \
             patch.object(s, 'receive', return_value=(operation, 0, start, descriptors)):
            s.answer(served, 1000, (42, 1000, 1000), {}, None, make_workers(released), c.Deadline(clock=lambda: 0), operations)
        assert released == [True] and served.fileno() == -1
        return client
    target = os.open('/dev/null', os.O_RDONLY)
    before = set(os.listdir('/proc/self/fd'))
    workers = threading.BoundedSemaphore(s.WORKERS)
    def receive_handoff():
        with patch.object(s, 'peer_credentials', side_effect=credentials), patch.object(s.threading, 'Thread', Now):
            return s.accept_handoff(listener, 1000, {}, threading.Lock(), workers, threading.Event(), local, 'process-io')
    # The control service delegated and closed its copies; the client hears the
    # receiving service on the connection it opened, then end of stream.
    client = hand(5, 777, [os.dup(target)])
    assert receive_handoff()
    assert client.recv(64) == bytes([c.APPLIED]) + b'counters' and client.recv(1) == b''
    request = seen.pop()
    assert (request.start, request.peer_uid, request.peer_pid, len(request.fds)) == (777, 1000, 42, 1)
    client.close()
    # The receiving service repeats the account check and refuses operations it
    # does not serve, even from its root control service.
    for operation, start, client_account, outcome in [(5, 777, 1001, c.NOT_YOURS), (3, 777, 1000, c.MALFORMED)]:
        accounts['client'] = client_account
        client = hand(operation, start, [os.dup(target)])
        assert receive_handoff()
        assert client.recv(64) == bytes([outcome]) and not seen
        client.close()
    accounts['client'] = 1000
    # Only root may hand over a connection; anything else is dropped unread.
    accounts['handoff'] = 1000
    client = hand(5, 777, [os.dup(target)])
    assert receive_handoff() and client.recv(64) == b'' and not seen
    client.close()
    accounts['handoff'] = 0
    # No handoff within the idle period lets an unused service exit.
    assert not receive_handoff() and s.quiescent(workers)
    # Every handed-over connection and target duplicate was closed.
    assert set(os.listdir('/proc/self/fd')) == before
    os.close(target)
    # An absent service fails the request without calling the target gone.
    client, served = socket.socketpair()
    client.settimeout(1)
    with patch.dict(s.SERVICES, {'process-io': os.path.join(temporary, 'absent')}), patch.object(s, 'receive', return_value=(4, 0, 0, [])):
        s.answer(served, 1000, (42, 1000, 1000), {}, None, make_workers(), c.Deadline(clock=lambda: 0), operations)
    assert client.recv(8) == bytes([c.FAILED])
busy = threading.BoundedSemaphore(s.WORKERS)
assert busy.acquire(blocking=False) and not s.quiescent(busy) and busy.acquire(blocking=False)
""")

    def test_accept_exhaustion_exits_for_restart_only_when_this_process_is_out_of_descriptors(self):
        self.check('server', r"""
import subprocess
delays = []
for code in [errno.ENFILE, errno.EAGAIN]:
    def accept(c=code):
        raise OSError(c, os.strerror(c))
    s.accept_one(SimpleNamespace(accept=accept), 1000, {}, None, None, SimpleNamespace(wait=delays.append), {})
assert delays == [0.05, 0.05]
program = '''
import errno, sys
from types import SimpleNamespace
sys.path.insert(0, sys.argv[1])
from privileged_service.server import accept_one
def accept():
    raise OSError(errno.EMFILE, 'process descriptor table full')
accept_one(SimpleNamespace(accept=accept), 1000, {}, None, None, SimpleNamespace(wait=lambda delay: None), {})
'''
result = subprocess.run(['/usr/bin/python3', '-I', '-B', '-c', program, sys.argv[1]], capture_output=True, text=True)
assert result.returncode == 1, (result.returncode, result.stderr)
assert 'process descriptor table full' in result.stderr
""")

    def test_busy_mutations_refuse_without_running_and_use_the_remaining_request_budget(self):
        self.check('server', r"""
from privileged_service import core as c
calls, waits, releases = [], [], []
operation = c.Operation(99, lambda request: calls.append(request), mutation=True)
lock = make_lock(acquire_result=False, waits=waits)
workers = make_workers(releases)
clock = [0.0]
with patch.object(s, 'receive', return_value=(99, 0, 0, [])):
    for consumed, expected in [(0.0, c.MUTATION_WAIT_SECONDS), (0.9, 0.1)]:
        clock[0] = 0.0
        deadline = c.Deadline(clock=lambda: clock[0])
        clock[0] = consumed
        stream = FakeStream(check_blocking=True)
        s.answer(stream, 1000, (42, 1000, 1000), {}, lock, workers, deadline, {99: operation})
        assert stream.closed and stream.sent == [bytes([c.FAILED])]
        assert abs(waits[-1] - expected) < 1e-12
assert not calls and releases == [True, True]
operations = s.load_operations()
assert {1, 2, 3, 4, 5} <= set(operations)
with patch.object(s.importlib, 'import_module', return_value=SimpleNamespace(OPERATION=operations[3])):
    expect_raises(ValueError, s.load_operations)
""")

    def test_broker_exit_record_keeps_its_bounds_and_answers_only_its_login(self):
        self.check('operations.broker_exit_report', r"""
from privileged_service import core as c
import json
data = s.render(4242, 1000, 9, True, [{"pid": 7, "uid": 0, "name": 'Xorg"\\x\x01', "device_kind": "drm"}], True)
assert json.loads(data) == {"schema": 1, "pid": 4242, "uid": 1000, "status": None, "signal": 9,
    "watchdog": True, "holders_complete": True,
    "device_holders": [{"pid": 7, "uid": 0, "name": 'Xorg"\\x?', "device_kind": "drm"}]}
assert json.loads(s.render(4242, 1000, 256, False, [], False)) == {"schema": 1, "pid": 4242, "uid": 1000,
    "status": 1, "signal": 0, "watchdog": False, "holders_complete": False, "device_holders": []}
for holder in [{"pid": "7", "uid": 0, "device_kind": "drm"}, {"pid": 7, "uid": 0, "device_kind": "disk"}]:
    expect_refused(lambda h=holder: s.render(4242, 1000, 0, False, [h], True), c.FAILED)
assert s.prepare(SimpleNamespace(stream=FakeStream(struct.pack('<iB', 9, 1)), deadline=c.Deadline())) == (9, True)
for payload in [struct.pack('<iB', 9, 2), b'\x09\x00']:
    expect_refused(lambda p=payload: s.prepare(SimpleNamespace(stream=FakeStream(p), deadline=c.Deadline())), c.MALFORMED)
# Another account, or a pid no broker can have, is refused before any scan.
for peer_uid, start, outcome in [(1001, 4242, c.NOT_YOURS), (1000, 1, c.MALFORMED), (1000, 2**22, c.MALFORMED)]:
    request = SimpleNamespace(uid=1000, peer_uid=peer_uid, peer_pid=42, start=start, prepared=(9, False),
                              deadline=c.Deadline())
    with patch.object(s, 'seat_holders', side_effect=AssertionError('scanned')):
        expect_refused(lambda r=request: s.handle(r), outcome)
operation = s.OPERATION
assert operation.code == 6 and operation.service == 'control' and operation.start and operation.seconds == 10
""")

    def test_seat_holder_scan_answers_only_root_and_names_seat_devices_by_link(self):
        self.check('operations.seat_holders', r"""
from privileged_service import core as c
expect_refused(lambda: s.handle(SimpleNamespace(peer_uid=1000, deadline=c.Deadline())), c.NOT_YOURS)
assert s.OPERATION.service == 'process-io' and s.OPERATION.code == 7
assert s.seat0('not a number') is None
with patch.object(s.os, 'open', side_effect=FileNotFoundError):
    assert s.seat0('226:0') is True
for text, expected in [(b'E:ID_SEAT=seat0\n', True), (b'E:ID_SEAT=seat1\n', False), (b'G:seat\n', True)]:
    with tempfile.TemporaryDirectory() as directory:
        path = Path(directory) / 'record'
        publish(path, text.decode())
        real_open = os.open
        with patch.object(s.os, 'open', side_effect=lambda name, flags: real_open(str(path), flags)), \
             patch.object(s.os, 'fstat', return_value=SimpleNamespace(st_uid=0)):
            assert s.seat0('226:0') is expected, text
links = {'/proc/10/fd/3': '/dev/dri/card0', '/proc/10/fd/4': 'socket:[1]',
         '/proc/11/fd/5': '/dev/input/event2', '/proc/12/fd/6': '/dev/dri/card1'}
listings = {'/proc': ['10', '11', '12', 'self'], '/proc/10/fd': ['3', '4'], '/proc/11/fd': ['5'],
            '/proc/12/fd': ['6']}
opening = lambda name, *a, **kw: io.StringIO({'/proc/10/comm': 'kwin\n', '/proc/11/comm': 'seeddesk\n', '/proc/12/comm': 'x\n'}[name])
with patch.object(s, 'devices', return_value=({'/dev/dri/card0': 'drm', '/dev/input/event2': 'input'}, True)), \
     patch.object(s.os, 'listdir', side_effect=listings.__getitem__), \
     patch.object(s.os, 'readlink', side_effect=links.__getitem__), \
     patch.object(s.os, 'stat', side_effect=lambda name: SimpleNamespace(st_uid=1000 if name.endswith('11') else 0)), \
     patch('builtins.open', side_effect=opening):
    found, complete = s.holders(c.Deadline())
assert complete
assert found == [{"pid": 10, "uid": 0, "name": "kwin", "device_kind": "drm"},
                 {"pid": 11, "uid": 1000, "name": "seeddesk", "device_kind": "input"}], found
""")

    def test_operation_discovery_skips_directories_without_a_package_entry(self):
        self.check('server', r"""
with tempfile.TemporaryDirectory() as temporary:
    root = Path(temporary)
    directory = root / 'operations'
    directory.mkdir()
    for name in ['probe', 'leftover', '_private', 'invalid-name']:
        (directory / name).mkdir()
    for name in ['probe', '_private', 'invalid-name']:
        publish(directory / name / '__init__.py', '')
    operation = s.Operation(1, lambda request: (1, b''))
    with patch.object(s, '__file__', str(root / 'server.py')), patch.object(s.importlib, 'import_module', return_value=SimpleNamespace(OPERATION=operation)) as imported:
        assert s.load_operations() == {1: operation}
        imported.assert_called_once_with('privileged_service.operations.probe')
""")

    def test_dispatch_finishes_mask_payloads_before_claiming_the_mutation_lock(self):
        self.check('server', r"""
from privileged_service import core as c
operations = s.load_operations()
for code in [30, 31, 34, 40, 41]:
    assert operations[code].prepare is not None, code
assert operations[2].peer_identity
waits, released = [], []
lock, workers = make_lock(waits=waits), make_workers(released)
def guard_read():
    assert not waits, 'client payload read after acquiring mutation lock'
for code in [30, 31, 34]:
    stream = FakeStream(b'', on_recv=guard_read)  # header-only client; framing refuses before lock
    with patch.object(s, 'receive', return_value=(code, 0, 0, [])):
        s.answer(stream, 1000, (42, 1000, 1000), {}, lock, workers, c.Deadline(clock=lambda: 0), operations)
    assert stream.sent == [bytes([c.MALFORMED])] and not waits
seen = []
operation = c.Operation(34, lambda request: (seen.append(request) or c.APPLIED, b''), mutation=True, prepare=operations[34].prepare)
stream = FakeStream(struct.pack('<IIII', 1, 3, 0, 0), on_recv=guard_read)
with patch.object(s, 'receive', return_value=(34, 0, 0, [])):
    s.answer(stream, 1000, (42, 1000, 1000), {}, lock, workers, c.Deadline(clock=lambda: 0), {34: operation})
assert seen[0].prepared == [{3}, set(), set()] and seen[0].stream is None and len(waits) == 1
with patch.object(s.importlib, 'import_module', return_value=SimpleNamespace(OPERATION=c.Operation(99, lambda request: request.stream.recv(1), mutation=True))):
    expect_raises(ValueError, s.load_operations)
""")

    def test_prepared_enrollment_peer_identity_closes_on_refusal_and_error(self):
        self.check('server', r"""
from privileged_service import core as c
source = os.open('/dev/null', os.O_RDONLY)
lock, workers = make_lock(), make_workers()
try:
    before = set(os.listdir('/proc/self/fd'))
    for error in [c.Refused(c.NOT_YOURS), OSError('mutation failed')]:
        def handler(request, err=error):
            assert request.stream is None and request.peer_fd is not None
            os.fstat(request.peer_fd)
            raise err
        operation = c.Operation(2, handler, descriptors=(1,), mutation=True, peer_identity=True)
        with patch.object(s, 'receive', return_value=(2, 0, 0, [os.dup(source)])), \
             patch.object(s, 'peer_pidfd', side_effect=lambda stream: os.dup(source)):
            s.answer(FakeStream(), 1000, (42, 1000, 1000), {}, lock, workers, c.Deadline(clock=lambda: 0), {2: operation})
        assert set(os.listdir('/proc/self/fd')) == before
finally:
    os.close(source)
""")

    def test_root_state_ready_verifies_peer_cgroup_and_updates_heartbeats_atomically(self):
        self.check('operations.root_state_ready', r"""
import json
from privileged_service import core as c, server

ops = server.load_operations()
assert 8 in ops
op = ops[8]
assert op.descriptors == (0,) and op.peer_identity and not op.mutation and op.seconds == 10 and op.prepare is s.prepare

valid_id = 'a' * 64
assert s.prepare(SimpleNamespace(stream=FakeStream(valid_id.encode('ascii')), deadline=c.Deadline())) == valid_id
for bad in (b'a' * 63, b'A' * 64, b'z' * 64, b'\xff' * 64):
    expect_refused(lambda b=bad: s.prepare(SimpleNamespace(stream=FakeStream(b), deadline=c.Deadline())), c.MALFORMED, repr(bad))

with tempfile.TemporaryDirectory() as temporary:
    root = Path(temporary)
    uid = os.geteuid()
    root.chmod(0o755)
    var_seeddesk = root / 'var/lib/seeddesk'
    states_dir = var_seeddesk / 'root-states'
    state_dir = states_dir / valid_id
    hb_dir = var_seeddesk / 'root-state-heartbeats'
    for directory in (root / 'var', root / 'var/lib', var_seeddesk, states_dir, state_dir):
        directory.mkdir()
        directory.chmod(0o755)
    hb_dir.mkdir()
    hb_dir.chmod(0o700)
    current_path = var_seeddesk / 'current-root-state-id'
    def write_protected(path, text):
        var_seeddesk.chmod(0o755)
        publish(path, text)
        path.chmod(0o644)
        var_seeddesk.chmod(0o111)
    publish(current_path, valid_id + '\n')
    current_path.chmod(0o644)
    publish(state_dir / 'state.json', '{"version":1}\n')
    (state_dir / 'state.json').chmod(0o644)
    # Exercise real O_PATH traversal through execute-only /var/lib/seeddesk.
    var_seeddesk.chmod(0o111)
    try:
        proc_dir = root / 'proc_peer'
        proc_dir.mkdir(mode=0o755)
        publish(proc_dir / 'cgroup', '0::/user.slice/user-1000.slice/session-7.scope/seeddesk/seeddesk-saved-build-recorder\n')

        real_open_dir = s._open_protected_dir
        with patch.object(s, 'CURRENT_ROOT_STATE_ID', str(current_path)), \
                patch.object(s, 'ROOT_STATES', str(states_dir)), \
                patch.object(s, 'HEARTBEATS_DIR', str(hb_dir)), \
                patch.object(s, '_open_protected_dir', side_effect=lambda path, *, owner=0, private=False, anchor=Path('/'): real_open_dir(path, owner=0, private=private, anchor=root)), \
                patch.object(s.os, 'fstat', side_effect=root_fstat(uid_override=uid)), \
                patch.object(s, 'lives', return_value=True), \
                patch.object(s, 'target', side_effect=lambda fd, u, st: (4242, os.open(proc_dir, os.O_RDONLY | os.O_DIRECTORY))), \
                patch.object(s, 'login_scope', return_value='/user.slice/user-1000.slice/session-7.scope'):
            req = SimpleNamespace(uid=1000, peer_uid=1000, peer_pid=4242, peer_fd=9, prepared=valid_id, deadline=c.Deadline())
            assert s.handle(req) == (c.APPLIED, b'')
            hb_path = hb_dir / 'heartbeats-v1.json'
            first_doc = json.loads(hb_path.read_text())
            assert first_doc['version'] == 1 and list(first_doc['states']) == [valid_id]
            first_ran = first_doc['states'][valid_id]['first_ran_at']
            assert stat.S_IMODE(hb_path.stat().st_mode) == 0o600

            # Second call preserves first_ran_at and updates last_ran_at.
            assert s.handle(req) == (c.APPLIED, b'')
            assert json.loads(hb_path.read_text())['states'][valid_id]['first_ran_at'] == first_ran

            # Peer outside adopted login scope is refused with NOT_YOURS.
            publish(proc_dir / 'cgroup', '0::/user.slice/user-1000.slice/user@1000.service/app.scope\n')
            expect_refused(lambda: s.handle(req), c.NOT_YOURS)
            publish(proc_dir / 'cgroup', '0::/user.slice/user-1000.slice/session-7.scope/seeddesk/seeddesk-saved-build-recorder\n')

            # Pending, different valid ID, or missing state.json returns GONE (concurrent change).
            for replacement in ('pending\n', ('b' * 64) + '\n'):
                write_protected(current_path, replacement)
                expect_refused(lambda: s.handle(req), c.GONE)

            # Damaged/unsafe current-root-state-id returns FAILED.
            write_protected(current_path, 'corrupt\n')
            expect_refused(lambda: s.handle(req), c.FAILED)

            # Missing archived state.json returns GONE.
            var_seeddesk.chmod(0o755)
            publish(current_path, valid_id + '\n')
            current_path.chmod(0o644)
            (state_dir / 'state.json').unlink()
            var_seeddesk.chmod(0o111)
            expect_refused(lambda: s.handle(req), c.GONE)
            write_protected(state_dir / 'state.json', '{"version":1}\n')

            # MAX_STATES cap refuses adding a 65th state.
            full = {'version': 1, 'states': {f'{i:064x}': {'first_ran_at': '2026-01-01T00:00:00Z', 'last_ran_at': '2026-01-01T00:00:00Z'} for i in range(s.MAX_STATES)}}
            publish(hb_path, json.dumps(full) + '\n')
            hb_path.chmod(0o600)
            expect_refused(lambda: s.handle(req), c.FAILED)
    finally:
        var_seeddesk.chmod(0o755)
""")
