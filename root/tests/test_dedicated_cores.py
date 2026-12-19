"""Independent fixtures for the installed privileged implementation."""
from pathlib import Path
import sys
import unittest

# The broker's Rust test runs this file directly under `python3 -I`, which
# leaves the script's own directory off the import path; run.py adds it too.
_TESTS = str(Path(__file__).resolve().parent)
if _TESTS not in sys.path:
    sys.path.insert(0, _TESTS)

from privileged_service_fixture import run_isolated_check  # noqa: E402

_PRELUDE = r"""
from privileged_service import core
def request(masks=((), (), ()), handle=777):
    payload = b''.join(struct.pack('<I', len(mask)) + b''.join(struct.pack('<I', cpu) for cpu in sorted(mask)) for mask in masks)
    return SimpleNamespace(uid=1000, fds=[1000000], start=handle, stream=FakeStream(payload, check_timeout=True),
                           prepared=tuple(set(mask) for mask in masks), deadline=core.Deadline(clock=lambda: 0.0))
"""


class ComponentTests(unittest.TestCase):
    def check(self, module, program):
        run_isolated_check(self, "privileged_service.operations.dedicated_cores.engine", _PRELUDE + program)

    def test_fixed_masks_and_service_handles_have_bounded_unambiguous_encodings(self):
        self.check('', r"""
from privileged_service.server import load_operations
assert {30, 31, 32, 33, 34} <= set(load_operations())
assert s.masks(request(({0, 3}, {1}, {1, 2}))) == [{0, 3}, {1}, {1, 2}]
for payload in [struct.pack('<I', 4097), struct.pack('<III', 2, 1, 1), struct.pack('<III', 2, 2, 1), b'']:
    req = request()
    req.stream = FakeStream(payload, check_timeout=True)
    expect_refused(lambda r=req: s.masks(r), core.MALFORMED)
for document in ['0-4096', '3-1', '1,,2', '-2', '4294967296']:
    expect_raises(ValueError, lambda doc=document: s.cpu_list(doc))
assert s.cpu_list('0-3,7') == {0, 1, 2, 3, 7}
with patch.object(s, 'read_cpus', return_value={0, 1, 2, 3}), patch.object(s, 'partitions', return_value={2: {2}}), \
     patch.object(s, 'topology', return_value=({frozenset({cpu}) for cpu in range(4)}, 1)):
    for masks in [({0, 1, 2, 3}, {1}, {1}), ({0}, set(), {1}), ({0}, {0}, {1}), ({0}, {1}, {0})]:
        expect_refused(lambda m=masks: s.division(*m, None, request().deadline))
with patch.object(s, 'read_cpus', return_value={0, 1}), patch.object(s, 'directory', side_effect=AssertionError('wrote before validation')):
    for cpus in [set(), {2}, {0, 2}]:
        expect_refused(lambda c=cpus: s.confine(c, request().deadline))
clock = [0.0]; deadline = core.Deadline(clock=lambda: clock[0]); clock[0] = 1.0
with patch.object(s.os, 'open', side_effect=AssertionError('expired mutation opened a file')):
    expect_refused(lambda: s.write(7, 'cpuset.cpus', '0', deadline))
""")

    def test_origins_outside_the_account_slice_stay_put_because_the_unit_mounts_them_read_only(self):
        self.check('', r"""
scope = '/user.slice/user-1000.slice/session-2.scope'
def follow(origin):
    moved = []
    with patch.object(s.os, 'pidfd_open', return_value=9), patch.object(s, 'target', return_value=(43, 8)), \
         patch.object(s, 'read_at', return_value='0::' + origin + '\n'), patch.object(s.os, 'close'), \
         patch.object(s, 'move', side_effect=lambda *arguments, **keywords: moved.append(arguments)):
        s.follow(43, 1000, '/seeddesk-dedicated-cores-1', request().deadline)
    return moved
for origin in ['/system.slice/cron.service', '/init.scope', '/machine.slice/vm.scope',
               '/user.slice/user-1001.slice/session-3.scope', '/user.slice/user-10000.slice/session-3.scope']:
    with patch.object(s, 'login_scope', return_value=scope), patch.object(s, 'target', return_value=(42, 7)), \
         patch.object(s, 'read_at', return_value='0::' + origin + '\n'), patch.object(s.os, 'close'), \
         patch.object(s, 'records', side_effect=AssertionError('read records')), \
         patch.object(s, 'directory', side_effect=AssertionError('opened a group')):
        expect_refused(lambda: s.apply(request(({1}, {2, 3}, {2, 3}))), core.NOT_YOURS, origin)
    assert follow(origin) == [], origin
assert len(follow('/user.slice/user-1000.slice/user@1000.service/app.slice/app.scope')) == 1
assert len(follow(scope + '/seeddesk-applications/launch-7')) == 1
""")

    def test_service_partitions_moves_resizes_and_releases_with_persistent_origin_and_rollback(self):
        self.check('', r"""
with tempfile.TemporaryDirectory() as temporary:
    root = Path(temporary); cg = root / 'cgroup'; cg.mkdir(); state = root / 'state'; state.mkdir(mode=0o700)
    s.CGROUP, s.STATE, s.PROCS, s.CPU_SYSFS = str(cg), str(state), str(root / 'proc'), str(root / 'cpu')
    for cpu in range(4): publish(root / 'cpu' / f'cpu{cpu}' / 'topology/thread_siblings_list', str(cpu))
    scope = '/user.slice/user-1000.slice/session-2.scope'
    origin = scope + '/seeddesk-applications/launch-7'
    for group in [scope, origin, core.BACKGROUND]:
        publish(cg / group[1:] / 'cgroup.procs', '')
    publish(cg / 'cpuset.cpus.effective', '0-3')
    publish(cg / core.BACKGROUND[1:] / 'cpuset.cpus', '1-3')
    publish(cg / core.BACKGROUND[1:] / 'cpuset.cpus.effective', '1-3')
    processes = {}
    def add(pid, group, uid=1000):
        proc = root / 'proc' / str(pid)
        publish(proc / 'stat', stat_line(proc='42 (app (worker))'))
        publish(proc / 'status', f'Uid: {uid} {uid} {uid} {uid}')
        publish(proc / 'cgroup', '0::' + group)
        processes[pid] = proc
        path = cg / group[1:] / 'cgroup.procs'
        publish(path, path.read_text() + str(pid) + '\n')
    add(42, origin); add(43, origin); add(44, origin, 0); add(45, core.BACKGROUND)
    handles, calls = {1000000: 42}, []
    def pin(pid, flags):
        fd = os.open(processes[pid], os.O_RDONLY | os.O_DIRECTORY); handles[fd] = pid; return fd
    def target(fd, uid, start):
        pid = handles[fd]; proc = processes[pid]
        if not core.own_uids((proc / 'status').read_text(), uid): raise core.Refused(core.NOT_YOURS)
        return pid, os.open(proc, os.O_RDONLY | os.O_DIRECTORY)
    def kernel_write(fd, name, value, deadline):
        deadline.remaining(); path = Path(os.readlink(f'/proc/self/fd/{fd}'))
        group = '/' + str(path.relative_to(cg)); calls.append((group, name, value))
        if name == 'cgroup.procs':
            pid = int(value); proc = processes[pid]; old = core.unified_group((proc / 'cgroup').read_text())
            oldpath = cg / old[1:] / name
            publish(oldpath, ''.join(line + '\n' for line in oldpath.read_text().splitlines() if int(line) != pid))
            dest = path / name
            publish(dest, (dest.read_text() if dest.exists() else '') + str(pid) + '\n')
            publish(proc / 'cgroup', '0::' + group)
        else:
            publish(path / name, value)
            if name == 'cpuset.cpus': publish(path / 'cpuset.cpus.effective', value)
    def partition(fd, cpus, deadline):
        kernel_write(fd, 'cpuset.cpus', s.format_cpus(cpus), deadline)
        kernel_write(fd, 'cpuset.cpus.partition', 'root', deadline)
        path = Path(os.readlink(f'/proc/self/fd/{fd}'))
        publish(path / 'cgroup.procs', (path / 'cgroup.procs').read_text() if (path / 'cgroup.procs').exists() else '')
        publish(path / 'cgroup.events', 'populated 0\n')
        occupied = set()
        for child in cg.glob(s.PREFIX + '*'):
            if (child / 'cpuset.cpus.partition').exists() and (child / 'cpuset.cpus.partition').read_text() == 'root':
                occupied |= s.cpu_list((child / 'cpuset.cpus').read_text())
        publish(cg / 'cpuset.cpus.effective', s.format_cpus(set(range(4)) - occupied))
    real_rmdir = os.rmdir
    def remove(name, *, dir_fd):
        path = cg / name
        for entry in path.iterdir(): entry.unlink()
        real_rmdir(path)
        occupied = set()
        for child in cg.glob(s.PREFIX + '*'): occupied |= s.cpu_list((child / 'cpuset.cpus').read_text())
        publish(cg / 'cpuset.cpus.effective', s.format_cpus(set(range(4)) - occupied))
    with patch.object(s, 'root_owned', return_value=True), patch.object(s, 'login_scope', return_value=scope), \
         patch.object(s, 'target', side_effect=target), patch.object(s, 'lives', return_value=True), \
         patch.object(core, 'pidfd_pid', side_effect=handles.__getitem__), patch.object(s.os, 'pidfd_open', side_effect=pin), \
         patch.object(s, 'descendants', return_value=[43, 44, 45]), patch.object(s, 'write', side_effect=kernel_write), \
         patch.object(s, 'set_partition', side_effect=partition), patch.object(s.os, 'rmdir', side_effect=remove):
        previous_mask = os.umask(0o077)
        try:
            outcome, payload = s.apply(request(({1}, {2, 3}, {2, 3}))); assert outcome == core.APPLIED
        finally:
            os.umask(previous_mask)
        handle, = struct.unpack('<Q', payload); group = s.group_name(handle)
        assert (cg / group[1:]).stat().st_mode & 0o777 == 0o755, 'the account needs read-only kernel readback under the real unit umask'
        assert (state / str(handle)).with_suffix('.json').stat().st_mode & 0o777 == 0o600
        assert handle == 1 and s.records(1000, request().deadline)[1]['origin'] == origin
        for pid, expected_group in [(42, group), (43, group), (44, origin), (45, core.BACKGROUND)]:
            assert core.unified_group((processes[pid] / 'cgroup').read_text()) == expected_group
        assert calls[:3] == [(core.BACKGROUND, 'cpuset.cpus', '2,3'), (group, 'cpuset.cpus', '1'), (group, 'cpuset.cpus.partition', 'root')]
        # The service independently refuses all CPUs even if a caller bypasses broker policy.
        expect_refused(lambda: s.apply(request(({0, 1, 2, 3}, {2}, {2}))))
        outcome, payload = s.apply(request(({1, 2}, {3}, {3}))); assert outcome == core.APPLIED and struct.unpack('<Q', payload)[0] == handle
        # Simulate a root child born after sudo inside the validated group.
        add(46, group, 0)
        assert s.release(request(((), {3}, {1, 2, 3}), handle))[0] == core.APPLIED
        assert not s.records(1000, request().deadline) and not (cg / group[1:]).exists()
        # Missing-handle release cannot bypass the settled background bound.
        with patch.object(s, 'confine') as confine:
            expect_refused(lambda: s.release(request(((), {3}, {3}), 999)), core.MALFORMED)
            confine.assert_not_called()
            assert s.release(request(((), {1, 2, 3}, {1, 2, 3}), 999))[0] == core.APPLIED
            confine.assert_called_once()
        for pid in [42, 43, 46]: assert core.unified_group((processes[pid] / 'cgroup').read_text()) == origin
        assert s.read_cpus(core.BACKGROUND) == {1, 2, 3}
        # A refused partition restores background and removes the new empty group.
        def refuse_partition(fd, cpus, deadline):
            path = Path(os.readlink(f'/proc/self/fd/{fd}'))
            publish(path / 'cgroup.procs', ''); publish(path / 'cgroup.events', 'populated 0\n')
            publish(path / 'cpuset.cpus.partition', 'member'); publish(path / 'cpuset.cpus', '')
            raise core.Refused(core.FAILED)
        with patch.object(s, 'set_partition', side_effect=refuse_partition):
            expect_refused(lambda: s.apply(request(({1}, {2, 3}, {2, 3}))))
        assert not s.records(1000, request().deadline) and s.read_cpus(core.BACKGROUND) == {1, 2, 3}
        # Rollback gets its own budget after expiry and leaves another standing
        # dedication intact while returning the interrupted new target.
        s.apply(request(({1}, {2, 3}, {2, 3})))
        other = s.group_name(1)
        add(50, origin); handles[1000001] = 50
        clock = [0.0]; interrupted = request(({2}, {3}, {3})); interrupted.fds = [1000001]
        interrupted.deadline = core.Deadline(clock=lambda: clock[0])
        real_move = s.move
        def expire_after_move(*args, **kwargs):
            real_move(*args, **kwargs)
            if handles[args[0]] == 50: clock[0] = 1.0
        with patch.object(s, 'move', side_effect=expire_after_move):
            expect_refused(lambda: s.apply(interrupted), core.FAILED)
        assert core.unified_group((processes[50] / 'cgroup').read_text()) == origin
        assert not (cg / s.group_name(2)[1:]).exists() and 2 not in s.records(1000, request().deadline)
        assert s.return_group(request(handle=2))[0] == core.APPLIED
        s.background(request(({2, 3}, (), ())))
        assert core.unified_group((processes[50] / 'cgroup').read_text()) == origin
        assert core.unified_group((processes[42] / 'cgroup').read_text()) == other
        assert s.read_cpus(other) == {1} and 1 in s.records(1000, request().deadline)
        # Recreated origins cannot retarget the recorded inode; fallback stays within this account.
        record = dict(origin=origin, origin_identity=[-1, -1])
        with s.destination(record, 1000) as (group, fd): assert group == scope + '/seeddesk-applications'
        system = '/system.slice/account.service'; (cg / system[1:]).mkdir(parents=True)
        with s.directory(system) as fd: record = dict(origin=system, origin_identity=s.identity(fd))
        with s.destination(record, 1000) as (group, fd): assert group == system
        record['origin_identity'] = [-1, -1]
        with s.destination(record, 1000) as (group, fd): assert group == scope
        # Replacing an origin after validation cannot retarget the held descriptor.
        with s.directory(system) as fd: record = dict(origin=system, origin_identity=s.identity(fd))
        dedication = s.records(1000, request().deadline)[1]
        dedication.update(record); s.publish(dedication, request().deadline)
        replaced = [False]
        def race_write(fd, name, value, deadline):
            if name == 'cgroup.procs' and not replaced[0]:
                old = cg / system[1:]; old.rename(old.with_name('retired.service')); old.mkdir()
                assert s.identity(fd) == record['origin_identity']
                with s.directory(system) as replacement: assert s.identity(replacement) != s.identity(fd)
                replaced[0] = True
            kernel_write(fd, name, value, deadline)
        with patch.object(s, 'write', side_effect=race_write):
            assert s.release(request(((), {2, 3}, {1, 2, 3}), 1))[0] == core.APPLIED
        assert replaced[0]
        for pid in [42, 43]: assert core.unified_group((processes[pid] / 'cgroup').read_text()) == '/system.slice/retired.service'
        assert not (cg / system[1:] / 'cgroup.procs').exists(), 'the replacement never receives members'
        # One crash leftover is overwritten, not accumulated or allowed to block publication.
        publish(state / '.pending', 'unfinished')
        with s.directory(scope) as fd: origin_identity = s.identity(fd)
        with s.directory(system) as fd: group_identity = s.identity(fd)
        record = dict(version=1, uid=1000, handle=99, origin=scope, origin_identity=origin_identity, group_identity=group_identity)
        s.publish(record, request().deadline)
        assert not (state / '.pending').exists() and s.records(1000, request().deadline)[99] == record
        with patch.object(s, 'MAX_STATE_BYTES', 1):
            expect_raises(ValueError, lambda: s.publish(dict(record, handle=100), request().deadline))
""")

    def test_service_enforces_the_whole_core_ceiling_and_exact_background_reserve(self):
        self.check('', r"""
cores = {frozenset({cpu, cpu + 8}) for cpu in range(8)}
all_cpus = set().union(*cores)
clock = core.Deadline(clock=lambda: 0)
with patch.object(s, 'topology', return_value=(cores, 2)), patch.object(s, 'partitions', return_value={}), \
     patch.object(s, 'read_cpus', return_value=all_cpus):
    dedicated, background = {0, 1, 2, 3, 8, 9, 10, 11}, {6, 7, 14, 15}
    s.division(dedicated, background, background, None, clock)
    for cpus in [{0}, dedicated | {4, 12}, all_cpus - {7, 15}]:
        expect_refused(lambda c=cpus: s.division(c, background, background, None, clock), core.MALFORMED)
    for mask in [{7, 15}, all_cpus, {0, 1, 2, 3, 4, 5, 6}]:
        expect_refused(lambda m=mask: s.background_plan(m, all_cpus, {}, clock))
    s.background_plan(all_cpus - {0, 1, 8, 9}, all_cpus, {}, clock)
    with patch.object(s, 'login_scope'), patch.object(s, 'confine') as write:
        expect_refused(lambda: s.background(request(({7, 15}, (), ()))))
        write.assert_not_called()
# On two single-thread cores the desktop reserve plus one background core
# leaves no menu dedication; an account protocol caller gets the same rule.
with patch.object(s, 'topology', return_value=({frozenset({0}), frozenset({1})}, 1)), \
     patch.object(s, 'partitions', return_value={}), patch.object(s, 'read_cpus', return_value={0, 1}):
    expect_refused(lambda: s.division({0}, {1}, {1}, None, clock))
""")

    def test_descendant_post_write_mismatch_aborts_instead_of_being_swallowed(self):
        self.check('', r"""
with tempfile.TemporaryDirectory() as temporary:
    path = Path(temporary)
    publish(path / 'stat', stat_line(proc='42 (app (worker))'))
    publish(path / 'cgroup', '0::/user.slice/user-1000.slice/origin')
    fd = os.open(path, os.O_RDONLY | os.O_DIRECTORY)
    try:
        def uncertain(*args, **kwargs):
            kwargs['written']()
            raise core.Refused(core.GONE)
        with patch.object(s.os, 'pidfd_open', side_effect=lambda pid, flags: os.dup(fd)), \
             patch.object(s, 'target', side_effect=lambda *args: (42, os.dup(fd))), \
             patch.object(s, 'move', side_effect=uncertain) as move:
            expect_refused(lambda: s.follow(42, 1000, '/dedicated', request().deadline), core.GONE)
            move.assert_called_once()
        # A child refused during pre-write checks remains ignorable too.
        with patch.object(s.os, 'pidfd_open', side_effect=lambda pid, flags: os.dup(fd)), \
             patch.object(s, 'target', side_effect=lambda *args: (42, os.dup(fd))), \
             patch.object(s, 'move', side_effect=core.Refused(core.NOT_YOURS)):
            s.follow(42, 1000, '/dedicated', request().deadline)
        # A child already gone before mutation still remains ignorable.
        with patch.object(s.os, 'pidfd_open', side_effect=ProcessLookupError), patch.object(s, 'move') as move:
            s.follow(42, 1000, '/dedicated', request().deadline)
            move.assert_not_called()
    finally:
        os.close(fd)
""")


if __name__ == "__main__":
    import argparse
    parser = argparse.ArgumentParser()
    parser.add_argument("--case", required=True, choices=unittest.defaultTestLoader.getTestCaseNames(ComponentTests))
    selected = parser.parse_args().case
    result = unittest.TextTestRunner(verbosity=2).run(ComponentTests(selected))
    raise SystemExit(0 if result.wasSuccessful() else 1)
