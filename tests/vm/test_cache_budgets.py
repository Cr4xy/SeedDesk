"""Pressure changes cache retention, never required-output lifetimes."""
import hashlib
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import time
import unittest
from unittest import mock

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / 'scripts'))
import cache_budget as budget
import build_cache as build
import cache_collectors as collectors
import cache_maintenance as maintenance
import compiler_cache as compiler
from diagnostic_lifetime import Keep
import test_cache_maintenance as fixtures
import atomic_file


class BudgetTests(unittest.TestCase):
    def setUp(self):
        parent = ROOT / '.artifacts/cache-budget-tests'
        parent.mkdir(parents=True, exist_ok=True)
        self.temp = tempfile.TemporaryDirectory(dir=parent)
        self.addCleanup(self.temp.cleanup)
        self.root = Path(self.temp.name) / 'repository with spaces'
        self.root.mkdir()
        subprocess.run(['git', 'init', '-q', str(self.root)], check=True)
        self.common = self.root / '.git'
        (self.common / 'seeddesk').mkdir()

    unit = fixtures.MaintenanceTests.unit
    child = fixtures.MaintenanceTests.child
    ready = fixtures.MaintenanceTests.ready

    def limits(self, **values):
        cache = self.common / 'seeddesk/compiler-cache'
        cache.mkdir(parents=True, exist_ok=True)
        atomic_file.write_text(cache / 'budgets.json', json.dumps(dict(schema=1, **values)))
        return cache

    def test_pressure_retires_idle_old_configuration_but_keeps_recent_and_executables(self):
        target, old = self.unit('old-abc')
        _, recent = self.unit('recent-abc')
        with build.target_use(self.root, target):
            store = build.register(self.root, target)
        now = time.time()
        build.promote(store, target, 'old-flags', [dict(target=dict(name='old'), filenames=[])], [], False, now=now-2*86400)
        build.promote(store, target, 'current-flags', [dict(target=dict(name='recent'), filenames=[])], [], False)
        binary = target / 'debug/accepted-app'
        atomic_file.write_bytes(binary, b'accepted' * 4096)
        self.limits(private_bytes=1)
        before = budget.allocated([target])
        report = maintenance.Report(True)
        collectors.collect_targets(self.root, self.common, report)
        self.assertFalse(old.exists())
        self.assertTrue(recent.exists())
        self.assertTrue(binary.exists())
        self.assertLess(budget.allocated([target]), before)
        self.assertGreater(report.budgets[0]['protected_or_unknown_over_budget_bytes'], 0)
        self.assertEqual(report.removed, 1)

    def test_recent_superseded_work_and_unknown_legacy_survive_pressure(self):
        target, recent = self.unit('recent-abc')
        _, unknown = self.unit('unknown-abc')
        with build.target_use(self.root, target):
            store = build.register(self.root, target)
        build.promote(store, target, 'same', [dict(target=dict(name='recent'), filenames=[])], [], False)
        build.promote(store, target, 'same', [], [], False)
        self.limits(private_bytes=0)
        report = maintenance.Report(True)
        collectors.collect_targets(self.root, self.common, report)
        self.assertTrue(recent.exists())
        self.assertTrue(unknown.exists())
        self.assertEqual(report.removed, 0)

    def test_a_checkout_target_is_measured_without_the_targets_nested_in_it(self):
        def files(directory, count):
            directory.mkdir(parents=True)
            for number in range(count):
                atomic_file.write_bytes(directory / f'{number}.bin', b'x' * 8192)
        def own(tree, *excluded):
            return sum(path.lstat().st_blocks * 512 for path in [tree, *tree.rglob('*')]
                       if not any(path == other or other in path.parents for other in excluded))
        target, _ = self.unit()
        checked = target / 'seeddesk-checked-tests/root'
        files(checked / 'release/deps', 30)
        files(target / 'seeddesk-vm-runtimes/runtime', 30)
        for layout in (target, checked):
            with build.target_use(self.root, layout):
                build.register(self.root, layout)
        self.limits(private_bytes=1024 ** 3)
        # A root target walked into every nested target used to exceed the
        # inventory bound, leaving the whole checkout's allocation unknown.
        with mock.patch.object(budget, 'MAX_FILES', 50):
            with self.assertRaisesRegex(Keep, 'inventory limit'):
                budget.allocated([target])
            report = maintenance.Report(False)
            collectors.collect_targets(self.root, self.common, report)
            self.assertNotIn('cache budget inventory limit; allocation unknown', report.reasons)
            nested = (target / 'seeddesk-checked-tests', target / 'seeddesk-vm-runtimes')
            self.assertEqual(report.budgets[0]['before_bytes'], own(target, *nested) + own(checked))
            self.assertEqual(collectors.checkout_allocation(self.root, [target]), own(target, *nested))
            self.assertEqual(collectors.checkout_allocation(self.root, [checked]), own(checked))
        # One genuinely huge target still fails closed on its own.
        with mock.patch.object(budget, 'MAX_FILES', 20):
            with self.assertRaisesRegex(Keep, 'inventory limit'):
                collectors.checkout_allocation(self.root, [checked])
            self.assertEqual(collectors.checkout_allocation(self.root, [target]), own(target, *nested))

    def test_budget_counts_hardlinks_once_and_never_follows_shared_aliases(self):
        source = self.root / 'source'; atomic_file.write_bytes(source, b'x' * 8192)
        alias = self.root / 'hard'; os.link(source, alias)
        linked = self.root / 'linked'; linked.symlink_to(source)
        self.assertEqual(budget.allocated([source, alias, linked]),
                         source.stat().st_blocks*512 + linked.lstat().st_blocks*512)
        # The fixed shared byte cap is gone; a policy still naming it is unknown.
        for field in (dict(pressure_free_percent=-1), dict(pressure_free_percent=101), dict(shared_bytes=1)):
            self.limits(**field)
            with self.assertRaises(Keep):
                budget.policy(self.common / 'seeddesk/compiler-cache')

    def test_publication_is_refused_only_for_the_gates_reserved_space(self):
        """A fixed 128 GiB cap refused 5,142 publications in one Full Repository
        profile while every refused output was written anyway,
        privately, in each target that compiled it."""
        cache = self.common / 'seeddesk/compiler-cache'
        cache.mkdir(parents=True)
        # What the cap's own accounting said of the live store that day.
        atomic_file.write_text(cache / 'budget-usage.json', json.dumps(dict(schema=1, charged_bytes=181679419392)))
        source = self.root / 'library.rlib'
        atomic_file.write_bytes(source.with_suffix('.rmeta'), b'metadata')
        atomic_file.write_bytes(source, b'payload' * 4096)
        checksum = compiler.install_object(cache, source, share_library=True)
        self.assertEqual(os.readlink(source), str(compiler.object_path(cache, checksum)))
        other = self.root / 'other.rlib'
        atomic_file.write_bytes(other, b'other payload' * 4096)
        free = os.statvfs(cache)
        short = os.statvfs_result((free.f_bsize, free.f_frsize, free.f_blocks, free.f_bfree,
                                   (compiler.BOOKKEEPING_BYTES + 4096) // free.f_frsize, *tuple(free)[5:]))
        with mock.patch.object(compiler.os, 'statvfs', return_value=short), \
                self.assertRaisesRegex(compiler.Miss, 'preserve free space'):
            compiler.install_object(cache, other)
        self.assertFalse(other.is_symlink())

    def test_shared_pressure_reclaims_only_unreferenced_payload_and_keeps_live_alias(self):
        source = self.root / 'library.rlib'
        atomic_file.write_bytes(source.with_suffix('.rmeta'), b'metadata')
        atomic_file.write_bytes(source, b'live' * 4096)
        cache = self.limits(pressure_free_percent=0)
        checksum = compiler.install_object(cache, source, share_library=True)
        dead = self.root / 'dead'; atomic_file.write_bytes(dead, b'dead' * 4096)
        unused = compiler.install_object(cache, dead)
        dead.unlink()
        # Without pressure an unreferenced object waits out its grace period.
        report = maintenance.Report(True)
        collectors.collect_objects(self.root, self.common, report)
        self.assertTrue(compiler.object_path(cache, unused).exists())
        self.assertFalse(report.budgets[0]['under_pressure'])
        # A filesystem short of free space collects it at once.
        self.limits(pressure_free_percent=100)
        report = maintenance.Report(True)
        collectors.collect_objects(self.root, self.common, report)
        self.assertEqual(source.read_bytes(), b'live'*4096)
        self.assertTrue(compiler.object_path(cache, checksum).exists())
        self.assertFalse(compiler.object_path(cache, unused).exists())
        shared = report.budgets[0]
        self.assertTrue(shared['under_pressure'])
        self.assertEqual((shared['object_count'], shared['unreferenced_objects']), (2, 1))
        self.assertEqual(shared['filesystem_bytes'], os.statvfs(cache).f_blocks * os.statvfs(cache).f_frsize)

    def test_pressure_cannot_retire_a_target_held_by_a_live_descendant(self):
        target, old = self.unit()
        with build.target_use(self.root, target):
            store = build.register(self.root, target)
        build.promote(store, target, 'complete', [], [], True, now=time.time()-3*maintenance.GRACE)
        self.limits(private_bytes=0)
        child = self.child("""import os,sys,subprocess
from pathlib import Path
sys.path.insert(0, sys.argv[1])
from build_cache import target_use
with target_use(Path(sys.argv[2]), Path(sys.argv[3])) as fd:
 child = subprocess.Popen([sys.executable, '-c', 'import sys; print("ready", flush=True); sys.stdin.read(1)'], pass_fds=(fd,))
 child.wait()
""", ROOT / 'scripts', self.root, target)
        self.ready(child)
        report = maintenance.Report(True)
        collectors.collect_targets(self.root, self.common, report)
        self.assertTrue(old.exists())
        self.assertTrue(any('busy lock' in value for value in report.reasons))
        child.stdin.write(b'x'); child.stdin.flush()
        child.communicate(timeout=30)
        collectors.collect_targets(self.root, self.common, maintenance.Report(True))
        self.assertFalse(old.exists())

    def test_shared_inventory_exceeds_one_command_limit_without_inventing_use(self):
        cache = self.limits()
        source = self.root / 'library.rlib'
        atomic_file.write_bytes(source.with_suffix('.rmeta'), b'metadata')
        atomic_file.write_bytes(source, b'payload')
        checksum = compiler.install_object(cache, source, share_library=True)
        refs = cache / 'references'
        record = json.dumps(dict(schema=1, path=str(source), object=checksum))
        # A real inventory beyond the old global 20k limit. Each bounded file
        # points at one live alias, so there is no payload-size stress workload.
        for number in range(20001):
            atomic_file.write_text(refs / (f'{number:064x}.json'), record)
        units = cache / 'units'; units.mkdir()
        used = time.time()-86400
        row = dict(schema=1, objects={'lib.rlib':checksum}, last_use=used)
        entry = units / ('f'*64+'.json'); atomic_file.write_text(entry, json.dumps(row))
        report = maintenance.Report(True)
        collectors.collect_objects(self.root, self.common, report)
        self.assertTrue(source.is_file())
        self.assertEqual(json.loads(entry.read_text())['last_use'], used)
        self.assertEqual(json.loads((cache / 'gc-legacy-units.json').read_text()), {})
        self.assertEqual(report.reasons['durable reference'], 1)

    def test_idle_compilation_records_and_their_objects_take_no_removal_cap(self):
        cache = self.limits(pressure_free_percent=100)
        units = cache / 'units'; units.mkdir()
        objects = []
        count = max(maintenance.MAX_REMOVALS, maintenance.MAX_OUTCOMES) + 1
        for number in range(count):
            content = f'unreferenced {number}'.encode()
            checksum = hashlib.sha256(content).hexdigest()
            path = compiler.object_path(cache, checksum)
            path.parent.mkdir(parents=True, exist_ok=True)
            atomic_file.write_bytes(path, content); path.chmod(0o444)
            objects.append(path)
            atomic_file.write_text(units / (f'{number:064x}.json'), json.dumps(dict(
                schema=1, objects={'lib.rlib': checksum}, last_use=time.time()-2*86400)))
        recent = units / ('f'*64+'.json')
        atomic_file.write_text(recent, json.dumps(dict(schema=1, objects={'lib.rlib': 'a'*64}, last_use=time.time())))
        report = maintenance.Report(True)
        collectors.collect_objects(self.root, self.common, report)
        # Idle records are retired whatever their number, and so are objects:
        # a hundred a pass left 45,528 objects of ~182 GiB waiting.
        self.assertEqual(report.retired['idle compilation records'], count)
        self.assertEqual([path.name for path in units.iterdir()], [recent.name])
        self.assertEqual(report.removed, count)
        self.assertIsNone(report.unfinished)
        self.assertFalse(any(path.exists() for path in objects))
        # The result the scheduler reads back stays bounded; the audit names
        # every removal.
        self.assertEqual(len(report.outcomes), maintenance.MAX_OUTCOMES)
        self.assertEqual(report.omitted_outcomes, count - maintenance.MAX_OUTCOMES)
        # A runtime or targets pass still stops at the cap.
        other = maintenance.Report(True)
        other.removed = maintenance.MAX_REMOVALS
        with self.assertRaisesRegex(Keep, 'pass budget reached'):
            other.check()

    def test_disk_report_separates_macro_backing_from_private_allocation(self):
        from cargo_disk_usage import measure
        target = self.root / 'target'; (target / 'release/deps').mkdir(parents=True)
        backing = self.root / 'macro'; atomic_file.write_bytes(backing, b'x'*8192)
        (target / 'release/deps/libmacro.so').symlink_to(backing)
        result = measure(target)
        self.assertEqual(result['shared_library_links'], 1)
        self.assertEqual(result['referenced_shared_library_bytes'], backing.stat().st_blocks*512)
        self.assertEqual(result['private_by_profile_and_kind']['release/libraries'],
                         (target / 'release/deps/libmacro.so').lstat().st_blocks*512)
