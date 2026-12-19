"""Real-process lifetime races and actual fresh Cargo observation in isolated stores."""
import contextlib
import fcntl
import hashlib
import json
import math
import os
import re
from pathlib import Path
import select
import shlex
import shutil
import signal
import subprocess
import sys
import tempfile
import time
import unittest
from unittest import mock

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / 'scripts'))
if os.fspath(ROOT / 'tests/vm') not in sys.path:
    sys.path.insert(0, os.fspath(ROOT / 'tests/vm'))
import build_cache as build  # noqa: E402
import cache_collectors as collectors  # noqa: E402
import cache_maintenance as cache  # noqa: E402
import background_maintenance as maintenance  # noqa: E402
import compiler_cache as compiler  # noqa: E402
from diagnostic_lifetime import Keep  # noqa: E402
import lock_context  # noqa: E402
from diagnostic_summary import bounded_summary  # noqa: E402
import atomic_file  # noqa: E402
import rust_toolchain  # noqa: E402
from repo_test_support import (  # noqa: E402
    add_worktree, capture_streams, git, init_git_repo, load_script_module,
    patch_attrs, read_json, read_jsonl, retire_process, temp_dir,
    write_file, write_json, write_script,
)

TOOLCHAIN = rust_toolchain.read_pin(ROOT).release


def _register_target(root, target):
    with build.target_use(root, target):
        return build.register(root, target)


def _write_storage_marker(storage, common):
    info = common.stat()
    return write_json(storage / '.seeddesk-storage-v1',
                      dict(schema=1, git_device=info.st_dev, git_inode=info.st_ino))


def _write_placement(common, identity, worktree):
    return write_json(common / f'seeddesk/mutator-storage/{identity}.json',
                      dict(schema=1, worktree=str(worktree), placed=True))


def _make_cargo_target(root, relative, linked=None, *, crate='controller'):
    """A Cargo target at `relative` holding one library, a link to
    `linked` when that is given, and where its build lease lives."""
    target = root / relative
    # What Cargo writes at the top of every target it builds in.
    write_file(target / '.rustc_info.json', '{}')
    write_file(target / 'release/.cargo-lock', b'')
    write_file(target / f'release/deps/lib{crate}-0123456789abcdef.rlib', b'x' * 65536)
    if linked is not None:
        (target / 'release/deps/liblinked-0123456789abcdef.rlib').symlink_to(linked)
    build.lock_path(root, target).parent.mkdir(parents=True, exist_ok=True)
    return target


def _make_library(target, name, metadata, linked=None, *, profile='release', content=b'library'):
    deps = target / profile / 'deps'
    deps.mkdir(parents=True, exist_ok=True)
    (target / profile / '.cargo-lock').touch()
    rlib = deps / f'lib{name}-{metadata}.rlib'
    if linked is None:
        write_file(rlib, content)
    else:
        rlib.symlink_to(linked)
    unit = target / profile / f'.fingerprint/{name}-{metadata}'
    write_file(unit / f'lib-{name}', metadata)
    write_file(unit / f'dep-lib-{name}', b'fingerprint')
    (unit / 'invoked.timestamp').touch()
    write_json(unit / f'lib-{name}.json', dict(
        rustc=1, features=[], target=1, profile=1, path=1, deps=[], local=[], rustflags=[]))
    return rlib


class MaintenanceTests(unittest.TestCase):
    def setUp(self):
        self.temp = temp_dir(self)
        self.root = self.temp / 'repository with spaces'
        init_git_repo(self.root, user_name=None, user_email=None)
        # Synthetic projects are observed by the gate's exact compiler, even
        # when the host has no `stable` or default toolchain installed.
        write_file(self.root / 'rust-toolchain.toml', (ROOT / 'rust-toolchain.toml').read_text())
        self.common = self.root / '.git'
        (self.common / 'seeddesk').mkdir()
        self.store = self.common / 'seeddesk/compiler-cache'

    def collect_targets(self, apply=True, **kwargs):
        report = cache.Report(apply, **kwargs)
        collectors.collect_targets(self.root, self.common, report)
        return report

    def collect_objects(self, apply=True, **kwargs):
        report = cache.Report(apply, **kwargs)
        collectors.collect_objects(self.root, self.common, report)
        return report

    def collect_runtime(self, apply=True, **kwargs):
        report = cache.Report(apply, **kwargs)
        cache.collect_runtime(self.common, report)
        return report

    @contextlib.contextmanager
    def before_exclusive(self, callback, *, target=collectors.ObjectCollection, on_call=None):
        exclusive = target.exclusive
        calls = []

        @contextlib.contextmanager
        def wrapped(*args, **kwargs):
            if on_call is None or len(calls) == on_call:
                callback()
            calls.append(True)
            with exclusive(*args, **kwargs):
                yield

        with mock.patch.object(target, 'exclusive', wrapped):
            yield calls

    def hold_shared_lock(self, lock_path):
        lock_path.touch()
        child = self.child(
            "import fcntl, sys\nwith open(sys.argv[1], 'r+') as f:\n"
            " fcntl.flock(f, fcntl.LOCK_SH); print('ready', flush=True); sys.stdin.read(1)\n",
            lock_path)
        self.ready(child)
        return child

    @staticmethod
    def link_consumer(store, consumer, checksum, obj):
        consumer.parent.mkdir(parents=True, exist_ok=True)
        build.object_reference(store, consumer, checksum)
        consumer.symlink_to(obj)
        return consumer

    def fake_cargo(self, name, filenames=(), *, fresh=False):
        lines = [
            dict(reason='compiler-artifact', target=dict(name=name), filenames=list(map(str, filenames)), fresh=fresh),
            dict(reason='build-finished', success=True),
        ]
        return write_file(self.root / 'fake-cargo.py', ''.join(f'print({json.dumps(line)!r})\n' for line in lines))

    def run_maintenance_cli(self, *args):
        finished = subprocess.run(
            [sys.executable, '-B', str(ROOT / 'scripts/cache_maintenance.py'), '--root', str(self.root), *args],
            capture_output=True, text=True, timeout=120)
        self.assertEqual(finished.returncode, 0, finished.stderr)
        return json.loads(finished.stdout)

    def test_synthetic_project_observation_never_asks_for_an_uninstalled_default(self):
        environment = dict(os.environ)
        environment.pop('RUSTUP_TOOLCHAIN', None)
        def compiler(command, **_kwargs):
            self.assertEqual(command, [*rust_toolchain.rustup_command(), 'run', TOOLCHAIN, 'rustc', '-vV'])
            return 'fixture pinned compiler'
        with mock.patch.object(build.subprocess, 'check_output', side_effect=compiler):
            identity = build.configuration(self.root, self.root / 'target', ['cargo', 'test'], environment)
        self.assertTrue(identity)

    def child(self, code, *args, pass_fds=()):
        child = subprocess.Popen([sys.executable, '-B', '-c', code, *map(str, args)],
                                 stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.PIPE,
                                 pass_fds=pass_fds, start_new_session=True)
        self.addCleanup(retire_process, child, group=True, terminate=False)
        return child

    def ready(self, child):
        self.assertTrue(select.select([child.stdout], [], [], 30)[0], 'child did not publish readiness')
        self.assertEqual(child.stdout.readline(), b'ready\n')

    def shared_policy(self, **values):
        """The shared store's owner policy; pressure_free_percent=100 always
        finds the filesystem short of space and 0 never does, whatever disk
        the test runs on."""
        write_json(self.store / 'budgets.json', dict(schema=1, **values))
        return self.store

    @staticmethod
    def stored(store, content):
        checksum = hashlib.sha256(content).hexdigest()
        path = write_file(store / 'objects' / checksum[:2] / checksum, content)
        path.chmod(0o444)
        return checksum, path

    def pool(self):
        storage = self.root / 'registered-storage'
        _write_storage_marker(storage, self.common)
        root = storage / '.seeddesk-private'
        pool = root / 'runtime-pool'
        pool.mkdir(parents=True)
        (pool / '.lock').touch()
        write_json(self.common / f'seeddesk/runtime-pools/{root.stat().st_dev}.json', str(root))
        content = b'protected runtime\n' * 2048
        path = write_file(pool / hashlib.sha256(content).hexdigest(), content)
        path.chmod(0o500)
        return pool, path

    def test_pool_publisher_keeps_lock_through_link_and_running_consumer(self):
        pool, path = self.pool()
        consumer = self.root / 'consumer'
        child = self.child('''import fcntl,os,sys
with open(sys.argv[1], 'r+') as lock:
 fcntl.flock(lock, fcntl.LOCK_EX)
 print('ready', flush=True)
 sys.stdin.read(1)
 os.link(sys.argv[2], sys.argv[3])
''', pool / '.lock', path, consumer)
        self.ready(child)
        report = self.collect_runtime()
        self.assertTrue(path.exists())
        self.assertTrue(any('busy lock' in reason for reason in report.reasons))
        child.communicate(b'x', timeout=30)
        report = self.collect_runtime()
        self.assertEqual(report.reasons['live hard link'], 1)
        self.assertEqual(report.removed, 0)
        consumer.unlink()
        before = path.stat().st_blocks * 512
        report = self.collect_runtime()
        self.assertEqual(report.bytes['reclaimed'], before)
        self.assertFalse(path.exists())
        self.assertTrue(pool.is_dir())
        self.assertTrue((pool / '.lock').exists())

    def test_pool_keeps_unknown_symlink_digest_mismatch_and_unowned_routing(self):
        pool, path = self.pool()
        (pool / (64 * 'f')).symlink_to(path)
        unknown = write_file(pool / (64 * 'a'), 'not digest bytes')
        unknown.chmod(0o500)
        temporary = write_file(pool / '.interrupted', 'unknown publication')
        self.collect_runtime()
        self.assertTrue(unknown.exists())
        self.assertTrue(temporary.exists())
        self.assertTrue((pool / (64 * 'f')).is_symlink())
        write_file(pool.parent.parent / '.seeddesk-storage-v1', '{}')
        with self.assertRaises(Keep):
            self.collect_runtime()

    def unit(self, name='oldcrate-abc', *, relative='target'):
        target = self.root / relative
        crate = target / 'debug/incremental' / name
        write_file(crate / 's-abc-xyz/data.bin', b'x' * 8192)
        (target / 'debug/.cargo-lock').touch()
        return target, crate

    def test_only_complete_observation_bootstraps_legacy_and_idle_units_expire(self):
        target, crate = self.unit()
        store = _register_target(self.root, target)
        now = time.time()
        build.promote(store, target, 'focused', [], [], False, now=now - 3 * cache.GRACE)
        report = self.collect_targets()
        self.assertTrue(crate.exists())
        self.assertTrue(any('no complete observed' in r for r in report.reasons))
        build.promote(store, target, 'complete', [], [], True, now=now - cache.GRACE - 10)
        report = self.collect_targets()
        self.assertFalse(crate.exists())
        self.assertEqual(report.removed, 1)

    def test_active_target_and_recent_use_survive_other_focused_configuration(self):
        target, crate = self.unit('current-abc')
        store = _register_target(self.root, target)
        artifact = dict(target=dict(name='current'), filenames=[])
        build.promote(store, target, 'current-features', [artifact], [], True)
        build.promote(store, target, 'different-package', [], [], False)
        report = self.collect_targets()
        self.assertTrue(crate.exists())
        self.assertEqual(report.reasons['recent reuse'], 1)
        self.hold_shared_lock(build.lock_path(self.root, target))
        report = self.collect_targets()
        self.assertTrue(any('busy lock' in r for r in report.reasons))

    def test_target_relocation_requires_new_validated_registration(self):
        target, crate = self.registered_unit('target')
        moved = self.root / 'moved-target'
        target.rename(moved)
        target.mkdir()
        report = self.collect_targets()
        self.assertTrue((moved / crate.relative_to(target)).exists())
        self.assertEqual(report.removed, 0)
        # The directory now at the pathname registers itself when it is built.
        self.assertEqual(report.retired['registrations of replaced targets'], 1)

    def registered_unit(self, relative):
        target, crate = self.unit(relative=relative)
        store = _register_target(self.root, target)
        build.promote(store, target, 'complete', [], [], True, now=time.time() - cache.GRACE - 10)
        return target, crate

    def test_a_recreated_target_withholds_only_its_own_units(self):
        """Previously, one directory the merge manager's integration
        checkout had deleted and made again refused every targets pass."""
        target, crate = self.registered_unit('target')
        _, other = self.registered_unit('.artifacts/fault-target')
        moved = self.root / 'moved-target'
        target.rename(moved)
        target.mkdir()
        report = self.collect_targets()
        self.assertFalse(other.exists())
        self.assertEqual(report.removed, 1)
        self.assertTrue((moved / crate.relative_to(target)).exists())

    def test_registrations_of_removed_targets_retire_however_many_there_are(self):
        """Previously, the registry held 13,107 records, 12,598 of them naming
        deleted worktrees, and grew by up to 3,800 a day towards the 20,000 at
        which its listing refused every pass."""
        target, crate = self.registered_unit('target')
        registry = self.common / 'seeddesk/compiler-cache/build-targets'
        gone = self.root / 'deleted-worktree'
        record = json.dumps(dict(schema=1, root=str(gone), target=str(gone / 'target'),
                                 owner=dict(schema=1, git=[0, 0], target=[0, 0], relative='target')))
        for number in range(20_001):
            atomic_file.write_text(registry / f'{number:064x}.json', record)
        report = self.collect_targets(False, seconds=math.inf)
        self.assertEqual(report.reasons['eligible registrations of removed targets'], 20_001)
        self.assertEqual(len(list(registry.iterdir())), 20_002)
        report = self.collect_targets(True, seconds=math.inf)
        self.assertFalse(crate.exists())
        self.assertEqual(report.retired['registrations of removed targets'], 20_001)
        self.assertEqual(collectors.declared_targets(self.root, self.common), [(self.root.absolute(), target.absolute())])

    def test_a_registration_written_again_since_it_was_listed_stays(self):
        target, _ = self.registered_unit('target')
        target.rename(self.root / 'elsewhere')
        registry = self.common / 'seeddesk/compiler-cache/build-targets'
        registered = collectors.registered_target

        def written_meanwhile(path, *args):
            described = registered(path, *args)
            # What `register` does to the record of a target it finds there.
            cache.atomic(path, cache.document(path))
            return described

        report = cache.Report(True)
        with mock.patch.object(collectors, 'registered_target', written_meanwhile):
            self.assertEqual(collectors.declared_targets(self.root, self.common, report), [])
        self.assertEqual(report.retired['registrations of removed targets'], 0)
        self.assertEqual(len(list(registry.iterdir())), 1)
        report = cache.Report(True)
        self.assertEqual(collectors.declared_targets(self.root, self.common, report), [])
        self.assertEqual(report.retired['registrations of removed targets'], 1)
        self.assertEqual(list(registry.iterdir()), [])

    def test_registered_target_replaced_by_another_repository_is_kept_without_running_marker(self):
        worktree = add_worktree(self.root, self.temp / 'chat-wt', branch='mutator/chat/replaced-target')
        target = _make_cargo_target(worktree, 'target')
        _register_target(worktree, target)
        registry = self.common / 'seeddesk/compiler-cache/build-targets'
        [record] = list(registry.iterdir())
        marker = self.temp / 'fsmonitor.ran'
        hook = self.temp / 'fsmonitor.sh'
        write_script(hook, f'#!/bin/sh\necho ran > "{marker}.new" && mv -- "{marker}.new" "{marker}"\nexit 0\n')
        saved_target = self.temp / 'saved-target'
        target.rename(saved_target)
        shutil.rmtree(worktree)
        init_git_repo(worktree, user_name=None, user_email=None)
        git(worktree, 'config', 'core.fsmonitor', os.fspath(hook))
        saved_target.rename(worktree / 'target')
        git_info = collectors.owned(self.common, directory=True)
        with self.assertRaises(Keep) as raised:
            collectors.registered_target(record, self.common, git_info, {})
        self.assertEqual(str(raised.exception), 'unknown evidence: target repository changed')
        self.assertFalse(marker.exists(), 'registered_target must not start fsmonitor')

    def test_due_times_survive_restarts_and_collectors_are_independent(self):
        calls = []
        def run(name, _command):
            calls.append(name)
            return dict(status=1 if name == 'runtime' else 0)
        maintenance.tick(self.root, now=1000, run=run)
        maintenance.tick(self.root, now=1899, run=run)
        self.assertEqual(calls, [])
        maintenance.tick(self.root, now=1900, run=run)
        self.assertEqual(calls, list(maintenance.CADENCE))
        maintenance.tick(self.root, now=2000, run=run)
        self.assertEqual(len(calls), len(maintenance.CADENCE))
        maintenance.tick(self.root, now=1900 + 6 * 3600, run=run)
        self.assertEqual(calls[len(maintenance.CADENCE):], ['runtime', 'targets', 'objects', 'bundles'])

    def test_the_objects_pass_runs_every_hour(self):
        """Gates published about 8 GiB of compilation records an hour;
        six hours between passes let the store outgrow its record
        bound by about 48 GiB before the next one."""
        calls = []
        def run(name, _command):
            calls.append(name)
            return dict(status=0)
        maintenance.tick(self.root, now=1000, run=run)
        maintenance.tick(self.root, now=1900, run=run)
        self.assertEqual(calls, list(maintenance.CADENCE))
        maintenance.tick(self.root, now=1900 + 3599, run=run)
        maintenance.tick(self.root, now=1900 + 3600, run=run)
        self.assertEqual(calls[len(maintenance.CADENCE):], ['objects'])

    def test_a_shorter_cadence_applies_from_the_first_tick_after_it_lands(self):
        """The last objects pass before the hourly cadence landed
        had set its next due time six hours ahead."""
        maintenance.tick(self.root, now=1000, run=lambda *_: dict(status=0))
        maintenance.tick(self.root, now=1900, run=lambda *_: dict(status=0))
        path = self.common / 'seeddesk/maintenance/objects.json'
        cache.atomic(path, dict(cache.document(path), due=1900 + 6 * 3600))
        calls = []
        maintenance.tick(self.root, now=1900 + 3600, run=lambda name, _: calls.append(name) or dict(status=0))
        self.assertEqual(calls, ['objects'])
        self.assertEqual(cache.document(path)['due'], 1900 + 2 * 3600)

    def test_interrupted_schedule_resumes_without_another_start_delay(self):
        maintenance.tick(self.root, now=1000, run=lambda *_: None)
        path = self.common / 'seeddesk/maintenance/targets.json'
        cache.atomic(path, dict(schema=1, due=1000, running=True, started=1000))
        calls = []
        maintenance.tick(self.root, now=1900, run=lambda name, _: calls.append(name) or {})
        self.assertIn('targets', calls)

    def test_malformed_schedule_and_failed_child_do_not_suppress_other_collectors(self):
        maintenance.tick(self.root, now=1000, run=lambda *_: None)
        # A schedule that decodes but says something unknown; one a power cut
        # emptied or cut short is only a missing schedule.
        write_file(self.common / 'seeddesk/maintenance/runtime.json', '{"schema": 2, "due": 1}')
        calls = []
        def run(name, _):
            calls.append(name)
            if name == 'targets':
                raise OSError('fixture cannot launch')
            return dict(status=0)
        result = maintenance.tick(self.root, now=1900, run=run)
        self.assertEqual(calls, ['targets', 'objects', 'diagnostics', 'bundles'])
        self.assertIn('retained', result['runtime'])
        self.assertEqual(result['targets']['status'], 1)
        self.assertEqual(result['diagnostics']['status'], 0)

    def test_bounded_summary_keeps_all_aggregate_outcomes_and_exact_worst_examples(self):
        rows = [dict(purpose='wait', call_site_id='fixed', outcome='passed' if i else 'failed',
                     wall_seconds=1000-i, timing=dict(command_timeouts=1, recovery_barriers=2)) for i in range(1000)]
        summary = bounded_summary(dict(schema=1, operations=rows))
        self.assertEqual(len(summary['operations']), 512)
        self.assertEqual(summary['operations'][0], rows[0])
        self.assertEqual(summary['outcomes'], dict(passed=999, failed=1))
        self.assertEqual(sum(g['count'] for g in summary['groups']), 1000)
        self.assertEqual(sum(g['command_timeouts'] for g in summary['groups']), 1000)
        self.assertEqual(summary['omitted_operations'], 488)

    def test_a_record_a_power_cut_emptied_or_cut_short_reads_as_missing(self):
        # Records are written without fsync, so a power cut can leave one
        # empty or cut short; a record that decodes but says something
        # unexpected is still unknown evidence.
        record = self.root / 'record.json'
        self.assertEqual(cache.recorded(record, 'default'), 'default')
        for damaged in ('', '{"schema": 1, "objec'):
            write_file(record, damaged)
            self.assertEqual(cache.recorded(record, 'default'), 'default')
        write_file(record, '{"schema": 1}')
        self.assertEqual(cache.recorded(record, 'default'), {'schema': 1})

    def test_a_damaged_target_marker_is_rewritten_and_collection_goes_on_without_it(self):
        target, _ = self.unit()
        store = _register_target(self.root, target)
        marker = store / 'owner.json'
        expected = cache.document(marker)
        write_file(marker, '')
        # Collection leaves a target whose marker it cannot read alone...
        self.assertEqual(collectors.declared_targets(self.root, self.common), [])
        # ...and the next build registers it again.
        _register_target(self.root, target)
        self.assertEqual(cache.document(marker), expected)
        self.assertEqual(collectors.declared_targets(self.root, self.common), [(self.root.absolute(), target.absolute())])

    def test_a_target_marker_that_reads_null_is_refused_not_rewritten(self):
        """A record that decodes but says something unexpected is refused, and
        JSON `null` is one: a `None` default would read it as missing."""
        target, _ = self.unit()
        store = _register_target(self.root, target)
        marker = store / 'owner.json'
        write_file(marker, 'null')
        with self.assertRaisesRegex(Keep, 'target ownership changed'):
            _register_target(self.root, target)
        self.assertEqual(marker.read_text(), 'null')

    def test_an_unreadable_object_reference_protects_nothing_and_stops_nothing(self):
        (self.store / 'objects').mkdir(parents=True)
        build.object_reference(self.store, self.root / 'target/debug/deps/libexample.rlib',
                               hashlib.sha256(b'object').hexdigest())
        (reference,) = (self.store / 'references').iterdir()
        write_file(reference, '{"schema": 1, "pa')
        report = self.collect_objects()
        self.assertEqual(report.reasons['unreadable compiler object reference'], 1)
        self.assertTrue(reference.exists(), 'a damaged record is kept for the next build to replace')

    def test_an_unchanged_object_reference_is_not_written_again(self):
        # Every rewrite cost an fsync, a commit of the root filesystem's
        # journal, once per cached library of every build.
        consumer = self.root / 'target/debug/deps/libexample.rlib'
        first = hashlib.sha256(b'first').hexdigest()
        second = hashlib.sha256(b'second').hexdigest()
        writes = []
        real_atomic = build.atomic
        with mock.patch.object(build, 'atomic', side_effect=lambda path, value: (
                writes.append(value['object']), real_atomic(path, value))):
            build.object_reference(self.store, consumer, first)
            build.object_reference(self.store, consumer, first)
            build.object_reference(self.store, consumer, second)
            build.object_reference(self.store, consumer, second)
        self.assertEqual(writes, [first, second])
        (record,) = (self.store / 'references').iterdir()
        self.assertEqual(cache.document(record)['object'], second)
        # A record that cannot be read as one is written again.
        write_file(record, '{')
        with mock.patch.object(build, 'atomic', side_effect=lambda path, value: (
                writes.append(value['object']), real_atomic(path, value))):
            build.object_reference(self.store, consumer, second)
        self.assertEqual(writes, [first, second, second])
        self.assertEqual(cache.document(record)['object'], second)

    def test_symlink_object_reference_is_not_a_hard_link_lifetime(self):
        target, _ = self.unit()
        checksum, obj = self.stored(self.store, b'object')
        write_file(self.root / '.artifacts/fault-target/release/seeddesk', b'published executable without a Cargo lock')
        (target / 'debug/deps').mkdir()
        link = target / 'debug/deps/libexample.rlib'
        link.symlink_to(obj)
        self.assertEqual(obj.stat().st_nlink, 1)
        cache.atomic(self.store / 'gc-unclaimed.json', {checksum: time.time() - 2 * cache.GRACE})
        report = self.collect_objects()
        self.assertTrue(link.exists())
        self.assertEqual(report.reasons['durable reference'], 1)
        link.unlink()
        cache.atomic(self.store / 'gc-unclaimed.json', {checksum: time.time() - 2 * cache.GRACE})
        self.collect_objects()
        self.assertFalse(obj.exists())

    def test_fresh_cargo_reuse_refreshes_evidence_and_preserves_inherited_descriptors(self):
        write_file(self.root / 'Cargo.toml', '[package]\nname="observed"\nversion="0.1.0"\nedition="2021"\n')
        write_file(self.root / 'build.rs', 'fn main() { println!("cargo:rerun-if-changed=build.rs"); std::fs::write(std::path::Path::new(&std::env::var("OUT_DIR").unwrap()).join("retained"), "build output").unwrap(); }')
        write_file(self.root / 'src/lib.rs', '''pub fn value() -> u32 { 7 }
#[test] fn inherited() {
 let path = format!("/proc/self/fd/{}", std::env::var("OBSERVED_FD").unwrap());
 assert_eq!(std::fs::read(path).unwrap(), b"inherited");
}
''')
        target = self.root / 'target'
        calls = self.root / 'calls'
        shim = write_script(
            self.root / 'compiler-wrapper',
            '#!/usr/bin/python3\nimport os,sys\n'
            f'if "--crate-name" in sys.argv:\n with open({str(calls)!r}, "a") as f: f.write("compile\\n")\n'
            f'os.execv({str(ROOT / "scripts/dependency_rustc.py")!r}, [{str(ROOT / "scripts/dependency_rustc.py")!r}, *sys.argv[1:]])\n')
        command = [sys.executable, '-B', str(ROOT / 'scripts/build_cache.py'), '--root', str(self.root),
                   '--target', str(target), '--', *rust_toolchain.rustup_command(), 'run', TOOLCHAIN, 'cargo', 'test',
                   '--offline', '--workspace', '--all-targets', '--manifest-path', str(self.root / 'Cargo.toml')]
        with tempfile.TemporaryFile() as inherited:
            inherited.write(b'inherited'); inherited.flush()
            env = dict(os.environ, CARGO_TARGET_DIR=str(target), SEEDDESK_COMPILER_CACHE=str(self.store), RUSTUP_TOOLCHAIN=TOOLCHAIN,
                       RUSTC_WRAPPER=str(shim), OBSERVED_FD=str(inherited.fileno()))
            for _ in range(2):
                result = subprocess.run(command, cwd=self.root, env=env, capture_output=True,
                                        text=True, pass_fds=(inherited.fileno(),), timeout=120)
                self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
                self.assertNotIn('"reason":"compiler-artifact"', result.stdout)
                manifest = cache.document(target / build.STORE / 'use.json')
                self.assertEqual(len(manifest['configurations']), 1)
                self.assertGreaterEqual(len(manifest['outputs']), 3, manifest['outputs'])
                self.assertTrue(next(iter(manifest['configurations'].values()))['output_inventory_complete'])
                if _ == 0:
                    count = calls.read_text()
                    first = manifest
                else:
                    self.assertEqual(calls.read_text(), count, 'fresh Cargo unexpectedly invoked rustc')
                    current = next(iter(manifest['configurations'].values()))
                    self.assertGreater(current['last_success'], next(iter(first['configurations'].values()))['last_success'])
                    self.assertTrue(current['units'])
                    self.assertGreater(current['fresh_artifacts'], 0)
                    self.assertTrue(current['build_scripts'])
                    for directory in current['build_scripts']:
                        self.assertTrue((Path(directory) / 'retained').is_file())

    def test_package_bootstrap_cannot_claim_an_unobserved_package(self):
        target, known = self.unit('known-abc')
        _, unknown = self.unit('unknown-xyz')
        store = _register_target(self.root, target)
        # Record this package's complete target selection; its still-used
        # unit stays pinned and unrelated old units remain unknown.
        build.promote(store, target, 'known', [dict(target=dict(name='known'), filenames=[])], [],
                      False, complete_packages=True, now=time.time() - 2 * cache.GRACE)
        state = cache.document(store / 'use.json')
        self.assertNotIn('unclaimed_since', state['units'][str(unknown.relative_to(target))])
        self.collect_targets()
        self.assertTrue(known.exists())
        self.assertTrue(unknown.exists())

    def test_compilation_records_retain_objects_until_actual_use_grace_expires(self):
        store = self.shared_policy(pressure_free_percent=0)
        checksum, obj = self.stored(store, b'reusable')
        (store / 'units').mkdir()
        record = store / 'units' / ('e' * 64 + '.json')
        value = dict(schema=1, objects={'libexample.rlib':checksum})
        cache.atomic(record, value)  # Legacy timestamps never count as use.
        report = self.collect_objects()
        self.assertTrue(obj.exists())
        self.assertEqual(report.reasons['durable reference'], 1)
        value['last_use'] = time.time() - 2 * cache.GRACE
        cache.atomic(record, value)
        self.collect_objects()
        self.assertFalse(record.exists())
        self.assertTrue(obj.exists(), 'object absence has its own grace period')
        cache.atomic(store / 'gc-unclaimed.json', {checksum:time.time() - 2 * cache.GRACE})
        self.collect_objects()
        self.assertFalse(obj.exists())

    def test_an_input_set_goes_with_the_compilation_record_it_restores(self):
        store = self.shared_policy(pressure_free_percent=0)
        (store / 'units').mkdir()
        recipe, kept, retired = 'a' * 64, 'b' * 64, 'c' * 64
        (store / 'inputs' / recipe).mkdir(parents=True)
        cache.atomic(store / 'units' / (kept + '.json'),
                     dict(schema=1, objects={}, last_use=time.time()))
        for unit in (kept, retired):
            cache.atomic(store / 'inputs' / recipe / (unit + '.json'), dict(schema=1, unit=unit, inputs=[]))
        dry = self.collect_objects(False)
        self.assertEqual(dry.reasons['eligible input set of a retired record'], 1)
        self.assertTrue((store / 'inputs' / recipe / (retired + '.json')).exists())
        report = self.collect_objects()
        self.assertEqual(report.retired['input sets of retired records'], 1)
        self.assertTrue((store / 'inputs' / recipe / (kept + '.json')).exists())
        self.assertFalse((store / 'inputs' / recipe / (retired + '.json')).exists())
        (store / 'units' / (kept + '.json')).unlink()
        self.collect_objects()
        self.assertFalse((store / 'inputs' / recipe).exists())

    def test_interrupted_retirement_resumes_only_the_recorded_inode(self):
        target, crate = self.registered_unit('target')
        store = target / build.STORE
        with mock.patch.object(collectors.shutil, 'rmtree', side_effect=OSError('interrupted removal')):
            self.collect_targets()
        self.assertFalse(crate.exists())
        self.assertTrue(list((store / 'retired').glob('*.json')))
        report = self.collect_targets()
        self.assertFalse(list((store / 'retired').iterdir()))
        self.assertGreater(report.bytes['reclaimed'], 0)

    def pool_job(self):
        """Simulates a pool job's bind mount (<workspace>/data/target -> worktree/target) without a
        mount namespace: job view and host target have distinct realpaths, so writes are mirrored to
        both; the checked test alias points back to the job's checkout.
        """
        workspace = temp_dir(self, prefix='pool-workspace-')
        host_target = workspace / 'data/target'
        host_target.mkdir(parents=True)
        view = workspace / 'job-view'
        sandbox_target = view / 'worktree/target'
        sandbox_target.mkdir(parents=True)
        alias = sandbox_target / 'seeddesk-checked-tests/.relocatable' / ('r' * 40)
        alias.parent.mkdir(parents=True)
        alias.symlink_to(view / 'worktree')
        library = 'seeddesk-checked-tests/root-merge-manager-fault/release/build/libsqlite3-sys/c8cc/out/liblibsqlite3_sys-c8cc.rlib'
        through_alias = alias / 'target' / library
        through_alias.parent.mkdir(parents=True)
        (host_target / library).parent.mkdir(parents=True)
        self.assertNotEqual(os.path.realpath(sandbox_target), os.path.realpath(host_target))
        return dict(workspace=workspace, host_target=host_target, view=view, sandbox_target=sandbox_target,
                    through_alias=through_alias, on_host=host_target / library,
                    in_sandbox=sandbox_target / library)

    def test_a_pool_jobs_library_stays_while_its_workspace_links_it_under_pressure(self):
        """Guards against build-rust-merge-manager-fault link failures: a pool job's
        /mnt/sds/worktree isn't visible outside the job, so references must record
        SEEDDESK_HOST_TARGET_DIRECTORY (unresolvable inside the job) to prevent deletion under
        pressure.
        """
        store = self.shared_policy(pressure_free_percent=100)
        checksum, obj = self.stored(store, b'library a running job links')
        job = self.pool_job()
        with mock.patch.object(build, 'SANDBOX_TARGET', job['sandbox_target']), \
                mock.patch.dict(os.environ, {build.HOST_TARGET_ENVIRONMENT: str(job['host_target'])}):
            build.object_reference(store, job['through_alias'], checksum)
        job['through_alias'].symlink_to(obj)
        job['on_host'].symlink_to(obj)
        (reference,) = (store / 'references').iterdir()
        self.assertEqual(cache.document(reference)['path'], str(job['on_host']))
        # The collector sees no job's view of its workspace.
        shutil.rmtree(job['view'])
        self.collect_objects()
        self.assertTrue(obj.exists(), 'a library a running job links is never deleted under it')
        self.assertEqual(os.readlink(job['on_host']), str(obj))
        shutil.rmtree(job['workspace'] / 'data')
        report = self.collect_objects()
        self.assertFalse(obj.exists())
        self.assertEqual(report.retired['stale references'], 1)

    def app_run(self):
        """Simulates a pool job's app-targets/<app> -> worktree/apps/<app>/target bind mount without
        a mount namespace: distinct realpaths, mirroring writes to both host and job view.
        """
        run = temp_dir(self, prefix='pool-run-')
        host_app_targets = run / 'app-targets'
        view = run / 'job-view'
        sandbox_apps = view / 'worktree' / build.APPS_DIRECTORY
        library = 'release/deps/libapp_dependency-1234.rlib'
        in_sandbox = sandbox_apps / 'calculator/target' / library
        on_host = host_app_targets / 'calculator' / library
        in_sandbox.parent.mkdir(parents=True)
        on_host.parent.mkdir(parents=True)
        self.assertNotEqual(os.path.realpath(sandbox_apps / 'calculator/target'),
                            os.path.realpath(host_app_targets / 'calculator'))
        return dict(run=run, host_app_targets=host_app_targets, view=view, sandbox_apps=sandbox_apps,
                    in_sandbox=in_sandbox, on_host=on_host)

    def test_a_pool_jobs_app_target_library_stays_while_its_run_links_it_under_pressure(self):
        """Because an app's target inside a pool job isn't readable by the job's path from outside,
        references must record the host path under SEEDDESK_HOST_APP_TARGETS_DIRECTORY.
        """
        store = self.shared_policy(pressure_free_percent=100)
        checksum, obj = self.stored(store, b'library a running app build links')
        run = self.app_run()
        with mock.patch.object(build, 'SANDBOX_APPS', run['sandbox_apps']), \
                mock.patch.dict(os.environ, {build.HOST_APP_TARGETS_ENVIRONMENT: str(run['host_app_targets'])}):
            build.object_reference(store, run['in_sandbox'], checksum)
        run['in_sandbox'].symlink_to(obj)
        run['on_host'].symlink_to(obj)
        (reference,) = (store / 'references').iterdir()
        self.assertEqual(cache.document(reference)['path'], str(run['on_host']))
        shutil.rmtree(run['view'])
        self.collect_objects()
        self.assertTrue(obj.exists(), 'a library a running app build links is never deleted under it')
        shutil.rmtree(run['host_app_targets'])
        report = self.collect_objects()
        self.assertFalse(obj.exists())
        self.assertEqual(report.retired['stale references'], 1)

    def test_only_an_apps_own_target_is_named_by_its_runs_folder(self):
        run = self.app_run()
        environment = {build.HOST_APP_TARGETS_ENVIRONMENT: str(run['host_app_targets'])}
        with mock.patch.object(build, 'SANDBOX_APPS', run['sandbox_apps']):
            self.assertEqual(build.consumer_path(run['in_sandbox'], environment), run['on_host'])
            # Not yet made, it is named on its machine too.
            missing = run['sandbox_apps'] / 'calculator/target/later/libx.rlib'
            self.assertEqual(build.consumer_path(missing, environment),
                             run['host_app_targets'] / 'calculator/later/libx.rlib')
            source = run['sandbox_apps'] / 'calculator/src/lib.rs'
            source.parent.mkdir(parents=True)
            self.assertEqual(build.consumer_path(source, environment), source)
            self.assertEqual(build.consumer_path(run['sandbox_apps'] / 'loose', environment),
                             run['sandbox_apps'] / 'loose')
            for other in ({build.HOST_APP_TARGETS_ENVIRONMENT: 'relative'}, {}):
                self.assertEqual(build.consumer_path(run['in_sandbox'], other), run['in_sandbox'])
            job = self.pool_job()
            with mock.patch.object(build, 'SANDBOX_TARGET', job['sandbox_target']):
                both = dict(environment, **{build.HOST_TARGET_ENVIRONMENT: str(job['host_target'])})
                self.assertEqual(build.consumer_path(job['in_sandbox'], both), job['on_host'])
                self.assertEqual(build.consumer_path(run['in_sandbox'], both), run['on_host'])

    def test_a_server_pass_keeps_references_recorded_since_its_workspaces_were_listed(self):
        """A server's pass sees only the workspace targets its machine listed
        before it began: a workspace made since is out of its view, and the
        library its job links must not look unlinked. A reference recorded
        before the listing whose consumer is gone protects nothing."""
        store = self.temp / 'server/stores/compiler-cache'
        write_json(store / 'budgets.json', dict(schema=1, pressure_free_percent=100))
        old, old_path = self.stored(store, b'linked by a workspace removed before the listing')
        new, new_path = self.stored(store, b'linked by a workspace made after the listing')
        workspaces = self.temp / 'server/workspaces'
        removed = workspaces / 'sds-execution-old/data/target/release/deps/libold.rlib'
        unseen = workspaces / 'sds-execution-new/data/target/release/deps/libnew.rlib'
        listed = 1_700_000_000
        build.object_reference(store, removed, old)
        (old_record,) = (store / 'references').iterdir()
        before = listed - collectors.LISTING_CLOCK_MARGIN - 1
        os.utime(old_record, (before, before))
        build.object_reference(store, unseen, new)
        (new_record,) = set((store / 'references').iterdir()) - {old_record}
        since = listed - collectors.LISTING_CLOCK_MARGIN + 1
        os.utime(new_record, (since, since))
        arguments = ['--collector', 'objects', '--apply', '--compiler-cache', str(store)]
        with capture_streams():
            cache.main([*arguments, '--workspaces-listed-at', str(listed)])
        self.assertTrue(new_path.exists(), 'a library linked by a workspace made after the listing stays')
        self.assertFalse(old_path.exists())
        (kept,) = (store / 'references').iterdir()
        self.assertEqual(cache.document(kept)['path'], str(unseen))
        with capture_streams():
            cache.main([*arguments, '--workspaces-listed-at', str(listed + collectors.LISTING_CLOCK_MARGIN + 60)])
        self.assertFalse(new_path.exists())
        self.assertFalse(list((store / 'references').iterdir()))
        # The listing time names a server store's pass, and a time.
        for wrong in (['--collector', 'objects', '--root', str(self.root), '--workspaces-listed-at', '1'],
                      [*arguments, '--workspaces-listed-at', 'nan'], [*arguments, '--workspaces-listed-at', 'soon']):
            with self.assertRaises(SystemExit), capture_streams():
                cache.main(wrong)

    def test_a_reference_recorded_since_the_listing_while_retirement_waited_stays(self):
        """A record surveyed as stale is read again under the exclusive lock:
        one stamped since the workspaces were listed in the meantime, by a
        build that recorded the same consumer again, stays with its object."""
        store = self.shared_policy(pressure_free_percent=100)
        checksum, obj = self.stored(store, b'linked by a workspace made while the pass waited')
        listed = 1_700_000_000
        consumer = self.temp / 'server/workspaces/sds-execution-late/data/target/libx.rlib'
        build.object_reference(store, consumer, checksum)
        (record,) = (store / 'references').iterdir()
        before = listed - collectors.LISTING_CLOCK_MARGIN - 1
        os.utime(record, (before, before))
        report = cache.Report(True)
        collection = collectors.ObjectCollection(store, report, listed)
        with self.before_exclusive(lambda: os.utime(record, (listed, listed)), target=collection):
            collection.survey_references()
        self.assertTrue(record.exists())
        self.assertEqual(report.retired['stale references'], 0)
        # Without the listing, the same record stamped as recently is retired.
        report = cache.Report(True)
        collectors.ObjectCollection(store, report).survey_references()
        self.assertFalse(record.exists())
        self.assertEqual(report.retired['stale references'], 1)
        self.assertTrue(obj.exists())

    def test_a_consumer_outside_a_pool_jobs_target_keeps_its_name(self):
        job = self.pool_job()
        elsewhere = self.root / 'target/release/deps/libexample.rlib'
        with mock.patch.object(build, 'SANDBOX_TARGET', job['sandbox_target']):
            with mock.patch.dict(os.environ, {build.HOST_TARGET_ENVIRONMENT: ''}):
                self.assertEqual(build.consumer_path(job['through_alias']), job['through_alias'])
            environment = {build.HOST_TARGET_ENVIRONMENT: str(job['host_target'])}
            self.assertEqual(build.consumer_path(elsewhere, environment), elsewhere)
            self.assertEqual(build.consumer_path(job['through_alias'], {build.HOST_TARGET_ENVIRONMENT: 'relative'}),
                             job['through_alias'])
            self.assertEqual(build.consumer_path(job['through_alias'], environment), job['on_host'])
            self.assertNotEqual(Path(os.path.realpath(job['through_alias'].parent)) / job['through_alias'].name,
                                job['on_host'], 'resolving the alias alone does not name the host folder')
            # A consumer whose folders are not made yet is named on its machine too.
            missing = job['sandbox_target'] / 'gone/deeper/libx.rlib'
            self.assertEqual(build.consumer_path(missing, environment), job['host_target'] / 'gone/deeper/libx.rlib')

    def test_a_pass_collects_while_a_build_holds_the_store_lifetime_lock_shared(self):
        """Collection does not acquire `lifetime.lock` (which Cargo commands hold shared for their
        whole run), so concurrent builds cannot starve collection.
        """
        store = self.shared_policy(pressure_free_percent=100)
        dead_checksum, dead = self.stored(store, b'unreferenced payload')
        live_checksum, live = self.stored(store, b'linked payload')
        consumer = self.link_consumer(store, self.root / 'target/release/deps/liblive.rlib', live_checksum, live)
        build.object_reference(store, self.root / 'deleted-worktree/target/release/deps/libgone.rlib', dead_checksum)
        self.hold_shared_lock(store / 'lifetime.lock')
        report = self.collect_objects()
        self.assertFalse(dead.exists())
        self.assertTrue(live.exists())
        self.assertEqual(os.readlink(consumer), str(live))
        self.assertEqual(report.removed, 1)
        self.assertEqual(report.retired['stale references'], 1)
        (reference,) = (store / 'references').iterdir()
        self.assertEqual(cache.document(reference)['path'], str(consumer))

    def test_a_pass_never_deletes_while_a_reference_is_being_published(self):
        store = self.shared_policy(pressure_free_percent=100)
        _, dead = self.stored(store, b'unreferenced payload')
        child = self.child('''import sys
sys.path.insert(0, sys.argv[1])
from pathlib import Path
from build_cache import reference_publication
with reference_publication(Path(sys.argv[2])):
 print('ready', flush=True)
 sys.stdin.read(1)
''', ROOT / 'scripts', store)
        self.ready(child)
        report = cache.Report(True)
        with mock.patch.object(collectors, 'REFERENCE_LOCK_WAIT', 0.05), \
                self.assertRaisesRegex(Keep, 'busy lock: dependency_compilation; .*mode=shared'):
            collectors.collect_objects(self.root, self.common, report)
        self.assertTrue(dead.exists())
        self.assertEqual(report.unfinished, 'busy')
        child.communicate(b'x', timeout=30)
        report = self.collect_objects()
        self.assertFalse(dead.exists())
        self.assertIsNone(report.unfinished)

    def test_a_reference_published_after_the_survey_keeps_its_object(self):
        store = self.shared_policy(pressure_free_percent=100)
        checksum, obj = self.stored(store, b'linked before the pass takes the lock')
        consumer = self.root / 'target/release/deps/libadopted.rlib'
        write_file(consumer.with_suffix('.rmeta'), b'private metadata')
        with self.before_exclusive(lambda: compiler.share_object(store, checksum, consumer)):
            report = self.collect_objects()
        self.assertTrue(obj.exists())
        self.assertEqual(os.readlink(consumer), str(obj))
        self.assertEqual(report.reasons['reference published during collection'], 1)
        self.assertEqual(report.removed, 0)

    @staticmethod
    def payload(name, size):
        """`size` bytes no filesystem compresses, the same in every run."""
        return hashlib.shake_256(name).digest(size)

    def test_a_gate_runner_servers_store_is_collected_without_a_checkout_and_paced(self):
        """A server's store belongs to no checkout or maintenance tick; its
        links all have reference records."""
        store = self.temp / 'server/stores/compiler-cache'
        write_json(store / 'budgets.json', dict(schema=1, pressure_free_percent=100))
        linked, linked_path = self.stored(store, b'linked')
        _, loose_path = self.stored(store, b'loose')
        self.link_consumer(store, self.temp / 'server/worktrees/family/target/debug/deps/liblinked.rlib',
                           linked, linked_path)
        arguments = ['--collector', 'objects', '--apply', '--compiler-cache', str(store)]
        with capture_streams():
            cache.main(arguments)
        self.assertTrue(linked_path.exists(), 'a live link keeps its object')
        self.assertFalse(loose_path.exists(), 'under pressure an object nothing names goes')
        schedule = read_json(store / cache.SERVER_SCHEDULE)
        self.assertIsNone(schedule['unfinished'])
        self.assertAlmostEqual(schedule['due'] - schedule['finished'], maintenance.CADENCE['objects'])
        self.assertTrue((store / 'maintenance/objects.jsonl').exists())
        # Another pass holds the store: this one leaves the schedule to it.
        fd = os.open(store / 'collection.lock', os.O_RDWR)
        self.addCleanup(os.close, fd)
        fcntl.flock(fd, fcntl.LOCK_EX)
        with capture_streams() as (output, _):
            cache.main(arguments)
        self.assertEqual(json.loads(output.getvalue())['unfinished'], 'busy')
        self.assertEqual(read_json(store / cache.SERVER_SCHEDULE), schedule)

    def test_a_server_store_takes_no_checkout(self):
        with self.assertRaises(SystemExit), capture_streams():
            cache.main(['--collector', 'targets', '--compiler-cache', '/server/store'])
        with self.assertRaises(SystemExit), capture_streams():
            cache.main(['--collector', 'objects', '--root', str(self.root), '--compiler-cache', '/server/store'])

    def test_under_pressure_the_largest_objects_go_first(self):
        """Oldest unclaimed first spent whole passes on small and empty objects
        while 45,528 objects of ~182 GiB, first seen together,
        waited behind them."""
        store = self.shared_policy(pressure_free_percent=100)
        empty, _ = self.stored(store, b'')
        small, _ = self.stored(store, self.payload(b'small', 16 * 1024))
        medium, _ = self.stored(store, self.payload(b'medium', 64 * 1024))
        large, _ = self.stored(store, self.payload(b'large', 256 * 1024))
        now = time.time()
        cache.atomic(store / 'gc-unclaimed.json', {empty: now - 3 * 86400, small: now - 2 * 86400,
                                                   medium: now - 86400})
        report = self.collect_objects()
        self.assertEqual([outcome['unit'] for outcome in report.outcomes], [large, medium, small, empty])
        self.assertEqual(report.removed, 4)

    def test_objects_go_in_short_holds_that_each_read_what_was_published_since(self):
        """One exclusive hold for a whole pass kept every build publishing a
        link waiting for all of it; an object linked between two holds stays."""
        store = self.shared_policy(pressure_free_percent=100)
        _, first = self.stored(store, self.payload(b'first', 192 * 1024))
        second_checksum, second = self.stored(store, self.payload(b'second', 128 * 1024))
        _, third = self.stored(store, self.payload(b'third', 64 * 1024))
        consumer = self.root / 'target/release/deps/libsecond.rlib'
        write_file(consumer.with_suffix('.rmeta'), b'private metadata')
        pauses = []
        with mock.patch.object(collectors, 'DELETION_HOLD', 0), \
                self.before_exclusive(lambda: compiler.share_object(store, second_checksum, consumer), on_call=1) as holds, \
                mock.patch.object(collectors.time, 'sleep', pauses.append):
            report = self.collect_objects()
        self.assertEqual(len(holds), 3)
        self.assertEqual(len(pauses), 2, 'the lock stays free between two holds')
        self.assertFalse(first.exists())
        self.assertTrue(second.exists())
        self.assertEqual(os.readlink(consumer), str(second))
        self.assertFalse(third.exists())
        self.assertEqual(report.reasons['reference published during collection'], 1)
        self.assertEqual(report.removed, 2)

    def test_publication_protects_a_later_candidate_across_holds(self):
        for kind in ('references', 'units'):
            with self.subTest(kind=kind):
                store = self.shared_policy(pressure_free_percent=100)
                _, first = self.stored(store, self.payload(b'first', 192 * 1024))
                _, second = self.stored(store, self.payload(b'second', 128 * 1024))
                checksum, third = self.stored(store, self.payload(b'third', 64 * 1024))
                consumer = self.root / 'target/release/deps/libthird.rlib'
                write_file(consumer.with_suffix('.rmeta'), b'private metadata')

                def publish():
                    if kind == 'references':
                        compiler.share_object(store, checksum, consumer)
                    else:
                        (store / 'units').mkdir(exist_ok=True)
                        cache.atomic(store / 'units' / ('e' * 64 + '.json'),
                                     dict(schema=1, objects={'libthird.rlib': checksum}))

                with mock.patch.object(collectors, 'DELETION_HOLD', 0), \
                        self.before_exclusive(publish, on_call=1) as holds, \
                        mock.patch.object(collectors.time, 'sleep'):
                    report = self.collect_objects()
                self.assertEqual(len(holds), 3)
                self.assertFalse(first.exists())
                self.assertFalse(second.exists())
                self.assertTrue(third.exists())
                if kind == 'references':
                    self.assertEqual(consumer.resolve(), third)
                    consumer.unlink()
                    for reference in (store / 'references').iterdir():
                        reference.unlink()
                else:
                    (store / 'units' / ('e' * 64 + '.json')).unlink()
                self.assertEqual(report.reasons['reference published during collection'], 1)
                self.assertEqual(report.removed, 2)
                third.unlink()

    def test_a_pass_removes_objects_without_reading_them_and_keeps_one_that_changed(self):
        """Hashing every object before its unlink read each in full, up to
        4.5 GiB; the inode the survey saw, unchanged under the lock, is what
        a removal rests on."""
        store = self.shared_policy(pressure_free_percent=100)
        _, sound = self.stored(store, b'sound payload')
        # Bytes its name does not promise are no reason to keep an object
        # nothing names: a restore checks every digest before it copies.
        promised = hashlib.sha256(b'promised payload').hexdigest()
        corrupt = write_file(store / 'objects' / promised[:2] / promised, b'other bytes')
        corrupt.chmod(0o444)
        _, touched = self.stored(store, b'changed after the survey')
        objects = str(store / 'objects') + os.sep
        real_open = os.open

        def refusing_objects(path, *args, **kwargs):
            if os.fspath(path).startswith(objects) and re.fullmatch('[0-9a-f]{64}', Path(path).name):
                raise AssertionError(f'a pass read the object {path}')
            return real_open(path, *args, **kwargs)

        with mock.patch.object(os, 'open', refusing_objects), \
                self.before_exclusive(lambda: os.utime(touched, ns=(0, 0))):
            report = self.collect_objects()
        self.assertFalse(sound.exists())
        self.assertFalse(corrupt.exists())
        self.assertTrue(touched.exists())
        self.assertEqual(report.reasons['compiler object changed'], 1)
        self.assertEqual(report.removed, 2)

    def test_with_room_an_unreferenced_object_waits_a_day_and_a_used_record_its_month(self):
        """The grace for an object nothing names covers only what the survey
        cannot see; the use a compilation record proves keeps its month."""
        store = self.shared_policy(pressure_free_percent=0)
        now = time.time()
        unclaimed_days_checksum, unclaimed_days = self.stored(store, b'unclaimed for two days')
        unclaimed_hour_checksum, unclaimed_hour = self.stored(store, b'unclaimed for an hour')
        used_checksum, used = self.stored(store, b'named by a record used two days ago')
        (store / 'units').mkdir()
        cache.atomic(store / 'units' / ('e' * 64 + '.json'),
                     dict(schema=1, objects={'libused.rlib': used_checksum}, last_use=now - 2 * 86400))
        cache.atomic(store / 'gc-unclaimed.json', {unclaimed_days_checksum: now - 2 * 86400,
                                                   unclaimed_hour_checksum: now - 3600})
        report = self.collect_objects()
        self.assertFalse(report.budgets[0]['under_pressure'])
        self.assertFalse(unclaimed_days.exists())
        self.assertTrue(unclaimed_hour.exists())
        self.assertTrue(used.exists())
        self.assertEqual(report.reasons['unreferenced grace period'], 1)
        self.assertEqual(report.reasons['durable reference'], 1)
        self.assertEqual(report.removed, 1)

    def records(self, store, **uses):
        """One compilation record per name, naming `<name>.rlib` stored as
        64 KiB no filesystem compresses, last used `uses[name]` seconds ago."""
        (store / 'units').mkdir(exist_ok=True)
        now = time.time()
        made = {}
        for name, age in uses.items():
            checksum, path = self.stored(store, self.payload(name.encode(), 64 * 1024))
            record = store / 'units' / (hashlib.sha256(name.encode()).hexdigest() + '.json')
            cache.atomic(record, dict(schema=1, objects={f'lib{name}.rlib': checksum}, last_use=now - age))
            made[name] = (checksum, path, record)
        return made

    def test_records_keep_objects_no_build_links_within_the_record_bound(self):
        """Beyond the record bound, LRU compilation records are evicted immediately so stale records
        do not pin hundreds of GiB of unlinked objects.
        """
        store = self.shared_policy(pressure_free_percent=0)
        made = self.records(store, newest=60, middle=3600, oldest=7200, linked=10800)
        size = lambda name: made[name][1].stat().st_blocks * 512
        limit = size('newest') + size('middle')
        self.shared_policy(pressure_free_percent=0, record_bytes=limit)
        # A build links the oldest-used record's object: it stays, and costs
        # the bound nothing.
        linked_checksum, linked, linked_record = made['linked']
        consumer = self.link_consumer(store, self.root / 'target/release/deps/liblinked.rlib', linked_checksum, linked)
        # A record naming only what a newer kept record names costs nothing.
        cache.atomic(store / 'units' / ('d' * 64 + '.json'), dict(
            schema=1, objects={'libnewest.rmeta': made['newest'][0]}, last_use=time.time() - 9000))
        # An object nothing names, unclaimed for an hour, keeps its grace.
        stray_checksum, stray = self.stored(store, b'published moments before its record')
        cache.atomic(store / 'gc-unclaimed.json', {stray_checksum: time.time() - 3600})
        dry = self.collect_objects(False)
        self.assertEqual(dry.reasons['eligible compilation record beyond the record bound'], 1)
        self.assertEqual(dry.bytes['eligible'], size('oldest'))
        self.assertTrue(made['oldest'][1].exists())
        report = self.collect_objects()
        self.assertFalse(report.budgets[0]['under_pressure'])
        self.assertEqual(report.budgets[0]['record_bytes'], limit)
        self.assertEqual(report.budgets[0]['record_limit_bytes'], limit)
        self.assertEqual(report.retired['compilation records beyond the record bound'], 1)
        self.assertFalse(made['oldest'][2].exists())
        self.assertFalse(made['oldest'][1].exists())
        self.assertEqual([outcome['unit'] for outcome in report.outcomes], [made['oldest'][0]])
        for name in ('newest', 'middle'):
            self.assertTrue(made[name][1].exists(), name)
            self.assertTrue(made[name][2].exists(), name)
        self.assertTrue(linked.exists())
        self.assertTrue(linked_record.exists())
        self.assertEqual(os.readlink(consumer), str(linked))
        self.assertTrue((store / 'units' / ('d' * 64 + '.json')).exists())
        self.assertTrue(stray.exists())
        self.assertEqual(report.reasons['unreferenced grace period'], 1)

    def test_a_record_restored_during_the_pass_keeps_its_object_beyond_the_bound(self):
        """A restore that read a record before the pass retired it writes it
        back; the pass reads what was written since under the lock."""
        store = self.shared_policy(pressure_free_percent=0, record_bytes=0)
        made = self.records(store, restored=7200)
        checksum, obj, record = made['restored']
        with self.before_exclusive(lambda: cache.atomic(
                record, dict(schema=1, objects={'librestored.rlib': checksum}, last_use=time.time()))):
            report = self.collect_objects()
        self.assertEqual(report.retired['compilation records beyond the record bound'], 1)
        self.assertTrue(obj.exists())
        self.assertEqual(report.reasons['reference published during collection'], 1)
        self.assertEqual(report.removed, 0)

    def test_more_references_than_the_old_bound_are_still_collected(self):
        """The live store held 297,387 references; a fixed
        200,000-record inventory bound refused every pass before it deleted
        anything."""
        dead_checksum, dead = self.stored(self.store, b'unreferenced payload')
        # Unclaimed for longer than its grace, so collected with or without
        # pressure; and, like every live store, holding the lock older
        # wrappers take, so that the old collector reached this inventory.
        cache.atomic(self.store / 'gc-unclaimed.json', {dead_checksum: time.time() - 2 * cache.GRACE})
        (self.store / 'lifetime.lock').touch()
        references = self.store / 'references'
        references.mkdir()
        # Hard links make each record a directory entry rather than a data
        # block. A record with other links reads as unreadable and protects
        # nothing, which is all this inventory needs to be.
        sources = [
            write_json(self.root / f'record-{number}.json', dict(
                schema=1, path=str(self.root / 'deleted/libgone.rlib'), object='0' * 64))
            for number in range(4)
        ]
        for number in range(200_001):
            os.link(sources[number % len(sources)], references / f'{number:064x}.json')
        report = self.collect_objects(seconds=math.inf)
        self.assertFalse(dead.exists())
        self.assertEqual(report.removed, 1)
        self.assertEqual(report.reasons['unreadable compiler object reference'], 200_001)

    def test_a_full_audit_log_is_set_aside_and_never_stops_a_pass(self):
        """Previously, the objects audit had reached its 64 MiB bound,
        and every pass ended in a traceback before it removed anything."""
        store = self.shared_policy(pressure_free_percent=0)
        checksum, dead = self.stored(store, b'unreferenced payload')
        cache.atomic(store / 'gc-unclaimed.json', {checksum: time.time() - 2 * cache.GRACE})
        audits = self.common / 'seeddesk/cache-maintenance'
        audit = write_file(audits / 'objects.jsonl', b'{"event": "before"}\n')
        # Sparse: the length of a full log without its disk.
        os.truncate(audit, 64 * 1024 * 1024 + 1)
        # A child of its own, because a pass lowers its own priority.
        result = self.run_maintenance_cli('--collector', 'objects', '--apply')
        self.assertEqual(result['removed_units'], 1)
        self.assertFalse(dead.exists())
        with (audits / 'objects.jsonl.1').open('rb') as previous:
            self.assertEqual(previous.readline(), b'{"event": "before"}\n')
        events = read_jsonl(audit)
        self.assertEqual([event['event'] for event in events], ['started', 'will_remove', 'removed', 'finished'])
        self.assertEqual(events[-1]['result']['removed_units'], 1)

    def test_an_audit_that_cannot_be_written_never_ends_a_pass_in_a_traceback(self):
        audit = self.common / 'seeddesk/cache-maintenance'
        audit.mkdir()
        (audit / 'objects.jsonl').mkdir()
        result = self.run_maintenance_cli('--collector', 'objects', '--apply')
        self.assertTrue(any(reason.startswith('audit unavailable: ') for reason in result['reasons']))

    def test_stale_references_retire_in_batches_and_a_cut_pass_keeps_its_progress(self):
        store = self.shared_policy(pressure_free_percent=0)
        checksum, obj = self.stored(store, b'linked payload')
        consumer = self.link_consumer(store, self.root / 'target/release/deps/liblive.rlib', checksum, obj)
        for number in range(7):
            build.object_reference(store, self.root / f'deleted/{number}/libgone.rlib', checksum)

        class Cut(cache.Report):
            def check(self):
                if self.retired['stale references'] >= 2:
                    self.unfinished = 'budget'
                    raise Keep('pass budget reached')

        report = Cut(True)
        with mock.patch.object(collectors, 'RETIREMENT_BATCH', 2), \
                self.assertRaisesRegex(Keep, 'pass budget reached'):
            collectors.collect_objects(self.root, self.common, report)
        self.assertEqual(report.retired['stale references'], 2)
        self.assertEqual(len(list((store / 'references').iterdir())), 6)
        report = self.collect_objects()
        self.assertEqual(report.retired['stale references'], 5)
        (remaining,) = (store / 'references').iterdir()
        self.assertEqual(cache.document(remaining)['path'], str(consumer))
        self.assertTrue(obj.exists())

    def test_a_reference_rewritten_or_linked_again_before_retirement_stays(self):
        store = self.shared_policy(pressure_free_percent=0)
        first, first_object = self.stored(store, b'first')
        second, _ = self.stored(store, b'second')
        rewritten = self.root / 'target/release/deps/librewritten.rlib'
        relinked = self.root / 'target/release/deps/librelinked.rlib'
        rewritten.parent.mkdir(parents=True)
        build.object_reference(store, rewritten, first)
        build.object_reference(store, relinked, first)
        def builds_finished_meanwhile():
            build.object_reference(store, rewritten, second)
            relinked.symlink_to(first_object)

        with self.before_exclusive(builds_finished_meanwhile, on_call=0) as holds:
            report = self.collect_objects()
        self.assertTrue(holds)
        self.assertEqual(report.retired['stale references'], 0)
        self.assertEqual(sorted(cache.document(path)['object'] for path in (store / 'references').iterdir()),
                         sorted([first, second]))

    def test_an_unfinished_pass_continues_at_the_next_tick(self):
        stopped = dict(runtime=None, targets='busy', objects='budget', diagnostics='budget', bundles='budget')
        def run(name, _command):
            if name == 'diagnostics':
                # The diagnostic collector prints one indented document.
                return dict(status=0, output=json.dumps(dict(removed_files=100, unfinished='budget'), indent=2) + '\n')
            return dict(status=0, output='an unrelated line\n' + json.dumps(dict(unfinished=stopped[name])) + '\n')
        maintenance.tick(self.root, now=1000, run=run)
        maintenance.tick(self.root, now=1900, run=run)
        due = {name: cache.document(self.common / f'seeddesk/maintenance/{name}.json')['due']
               for name in maintenance.CADENCE}
        # Previously, 9,535 sealed diagnostic traces were eligible: a
        # hundred a day would have taken 95 days.
        self.assertEqual(due, dict(runtime=1900 + 6 * 3600, targets=1900 + maintenance.RETRY,
                                   objects=1900 + maintenance.FOLLOW_UP, diagnostics=1900 + maintenance.FOLLOW_UP,
                                   bundles=1900 + maintenance.FOLLOW_UP))

    def test_tick_records_post_run_finished_and_due_times(self):
        """A ninety-second pass must not schedule its follow-up from before it
        started, or the next due time is already in the past on exit."""
        times = iter([
            # Initial tick seeds START_DELAY for all five collectors.
            1000.0, 1000.0, 1000.0, 1000.0, 1000.0,
            # Second tick: runtime (fast), targets (90s, budget), objects
            # (backward clock step clamped to started), diagnostics & bundles
            # not yet due or run normally.
            1900.0, 1901.0,
            1901.0, 1991.0,
            1991.0, 1985.0,
            1991.0, 1992.0,
            1992.0, 1993.0,
        ])
        stopped = dict(runtime=None, targets='budget', objects=None, diagnostics=None, bundles=None)
        def run(name, _command):
            return dict(status=0, output=json.dumps(dict(unfinished=stopped[name])) + '\n')
        with mock.patch.object(maintenance.time, 'time', side_effect=lambda: next(times)):
            maintenance.tick(self.root, run=run)
            maintenance.tick(self.root, run=run)
        targets = cache.document(self.common / 'seeddesk/maintenance/targets.json')
        self.assertEqual(targets['started'], 1901.0)
        self.assertEqual(targets['finished'], 1991.0)
        self.assertEqual(targets['due'], 1991.0 + maintenance.FOLLOW_UP)
        objects = cache.document(self.common / 'seeddesk/maintenance/objects.json')
        self.assertEqual(objects['started'], 1991.0)
        self.assertEqual(objects['finished'], 1991.0)
        self.assertEqual(objects['due'], 1991.0 + maintenance.CADENCE['objects'])

    def test_a_bounded_exclusive_wait_never_leaves_a_lock_it_reports_busy(self):
        lock = self.root / 'wait.lock'
        before = signal.getsignal(signal.SIGALRM)
        purpose = lock_context.LockPurpose.DEPENDENCY_COMPILATION
        child = self.hold_shared_lock(lock)
        with self.assertRaisesRegex(Keep, 'busy lock: dependency_compilation'):
            with cache.exclusive(lock, purpose, wait=0.05):
                self.fail('held a lock another process holds')
        self.assertEqual(signal.getsignal(signal.SIGALRM), before)
        # The timer can fire just after the kernel granted the lock.
        real = cache.acquire_flock
        def granted_then_expired(fd, mode, *, blocking, purpose):
            if not blocking:
                return False
            real(fd, mode, blocking=True, purpose=purpose)
            raise cache._WaitExpired
        (self.root / 'late.lock').touch()
        with open(self.root / 'late.lock', 'r+') as late, open(self.root / 'late.lock', 'r+') as other:
            with mock.patch.object(cache, 'acquire_flock', granted_then_expired):
                self.assertFalse(cache.acquire_exclusive_within(late.fileno(), purpose, 30))
            self.assertTrue(real(other.fileno(), lock_context.LockMode.EXCLUSIVE, blocking=False, purpose=purpose))
        self.assertEqual(signal.getsignal(signal.SIGALRM), before)
        # Released while the pass waits, or before it asks: either way it holds.
        child.stdin.write(b'x'); child.stdin.flush()
        with cache.exclusive(lock, purpose, wait=60):
            pass
        child.communicate(timeout=30)

    def test_app_target_lease_outlives_its_parent_member(self):
        from app_dependency_cache import target_lease
        target, _ = self.unit()
        with target_lease(target, self.root) as lease:
            child = self.child("import sys; print('ready', flush=True); sys.stdin.read(1)", pass_fds=(lease,))
            self.ready(child)
        with self.assertRaisesRegex(Keep, 'busy lock'):
            with cache.exclusive(build.lock_path(self.root, target), build.LockPurpose.ACCEPTANCE_BUILD_LANE_CLEANUP):
                self.fail('inherited app target lifetime was unlocked')
        child.communicate(b'x', timeout=30)
        with cache.exclusive(build.lock_path(self.root, target), build.LockPurpose.ACCEPTANCE_BUILD_LANE_CLEANUP):
            pass

    def test_failed_and_cancelled_observations_do_not_replace_success(self):
        target, crate = self.unit('retained-abc')
        store = _register_target(self.root, target)
        build.promote(store, target, 'accepted', [dict(target=dict(name='retained'), filenames=[])], [], True)
        before = (store / 'use.json').read_bytes()
        cargo = write_file(self.root / 'fake-cargo.py', "import json,sys; print(json.dumps(dict(reason='build-finished',success=True)), flush=True); sys.exit(19)\n")
        command = [sys.executable, str(cargo), 'cargo', 'test']
        self.assertEqual(build.observe(self.root, target, command), 19)
        self.assertEqual((store / 'use.json').read_bytes(), before)

        write_file(cargo, "import json,sys; print(json.dumps(dict(reason='compiler-artifact',target=dict(name='partial'),filenames=[],fresh=False)), flush=True); print('ready', flush=True); sys.stdin.read()\n")
        child = self.child("import sys; sys.path.insert(0, sys.argv[1]); from process_scope import command_main; import build_cache; from pathlib import Path; raise SystemExit(command_main(lambda: build_cache.observe(Path(sys.argv[2]), Path(sys.argv[3]), [sys.executable, sys.argv[4], 'cargo', 'test'])))",
                           ROOT / 'scripts', self.root, target, cargo)
        self.ready(child)
        child.send_signal(signal.SIGTERM)
        child.communicate(timeout=30)
        self.assertNotEqual(child.returncode, 0)
        self.assertEqual((store / 'use.json').read_bytes(), before)

    def test_runtime_component_targets_are_declared_for_collection(self):
        # scripts/release-builds.py --component compiles each runtime component in its own target,
        # so all must be declared to be bounded. Legacy .artifacts/fault-target dirs are no longer
        # built or declared (superseded by checked builds), so the collector removes them whole.
        module = load_script_module('seeddesk_release_builds_targets', ROOT / 'scripts/release-builds.py')
        targets = [self.root / 'target' / module.COMPONENT_TARGET_LEAF / component
                   for component in module.COMPONENT_ARTIFACTS]
        # Explicit setup compiles its no-default-features controller apart
        # from those runtime components, in this same checkout's cache budget.
        targets.append(self.root / 'target/maintenance-controller/cargo')
        for target in targets:
            with self.subTest(target=target):
                self.assertEqual(build.target_kind(self.root, target), target.relative_to(self.root).as_posix())
        for undeclared in ('target/seeddesk-component-targets', 'target/seeddesk-component-targets/other',
                           *(f'.artifacts/fault-target/.seeddesk-release-cargo-targets/{component}'
                             for component in ('root', 'desktop', 'mutator', 'fault-cache', 'other'))):
            with self.assertRaisesRegex(Keep, 'undeclared build target'):
                build.target_kind(self.root, self.root / undeclared)
            self.assertTrue(build.undeclared_target(self.root, self.root / undeclared))

    def test_checked_test_targets_are_declared_and_register_when_built(self):
        # The layouts `scripts/test_job_rust.py` builds tests in and the
        # Clippy jobs name: before they were declared, `observe` refused to
        # register them, so the collector never saw or bounded them.
        import test_job_rust
        built = [test_job_rust.target_directory(self.root, None),
                 test_job_rust.target_directory(self.root, 'calculator'),
                 test_job_rust.shared_target_directory(self.root, 'seeddesk-app-commons')]
        import test_job_model
        definitions = test_job_model.definitions_document(ROOT)
        named = {relative for job in definitions['jobs'] for relative in re.findall(
            r'--target-dir "\$PWD/(target/seeddesk-checked-tests/[^"]+)"', job.get('command', ''))}
        self.assertIn('target/seeddesk-checked-tests/root-clippy', named)
        # A test build names its target to `test_job_rust.py` instead.
        parser = test_job_rust.argument_parser()
        for job in definitions['jobs']:
            words = shlex.split(job.get('command', ''))
            if 'scripts/test_job_rust.py' in words and 'build' in words:
                arguments = words[words.index('scripts/test_job_rust.py') + 1:]
                arguments = arguments[:next((index for index, word in enumerate(arguments)
                                             if word in ('&&', '||', ';')), len(arguments))]
                parsed = parser.parse_args(arguments)
                directory = (test_job_rust.shared_target_directory(self.root, parsed.shared) if parsed.shared
                             else test_job_rust.target_directory(self.root, parsed.app, parsed.target_name))
                named.add(directory.relative_to(self.root).as_posix())
        for target in [*built, *(self.root / relative for relative in sorted(named))]:
            self.assertEqual(build.target_kind(self.root, target), target.relative_to(self.root).as_posix())
        for undeclared in ('target/seeddesk-checked-tests', 'target/seeddesk-checked-tests/other',
                           'target/seeddesk-checked-tests/app-calculator/nested',
                           'target/seeddesk-checked-tests/rootx', 'target/seeddesk-checked-tests/root-',
                           'target/seeddesk-checked-tests/root-clippy/nested'):
            with self.assertRaisesRegex(Keep, 'undeclared build target'):
                build.target_kind(self.root, self.root / undeclared)
        cargo = self.fake_cargo('checked')
        for target, command in zip(built, ('test', 'clippy', 'test'), strict=True):
            self.assertEqual(build.observe(self.root, target, [sys.executable, str(cargo), 'cargo', command]), 0)
            self.assertEqual(cache.document(target / build.STORE / 'owner.json')['relative'],
                             target.relative_to(self.root).as_posix())
            self.assertEqual(len(cache.document(target / build.STORE / 'use.json')['configurations']), 1)
        self.assertEqual(sorted(target for _, target in collectors.declared_targets(self.root, self.common)), sorted(built))

    def test_a_checked_test_build_through_its_relocatable_link_retires_superseded_libraries(self):
        """Checked test builds pass the checkout via its relocatable alias link; owned-directory
        checks must accept targets reached through that link so use-manifests are created and store
        objects can be collected.
        """
        store = self.shared_policy(private_bytes=0, pressure_idle_seconds=0)
        import checked_test_reuse
        link = self.root / checked_test_reuse.ALIAS_DIRECTORY / ('r' * 40)
        link.parent.mkdir(parents=True)
        link.symlink_to(self.root)
        target = self.root / 'target/seeddesk-checked-tests/root-mutator'
        current = _make_library(target, 'kept', '1111111111111111')
        _, stored = self.stored(store, b'what an earlier configuration compiled')
        superseded = _make_library(target, 'kept', '2222222222222222', linked=stored)
        reported = link / current.relative_to(self.root)
        cargo = self.fake_cargo('kept', [reported], fresh=True)
        command = [sys.executable, str(cargo), 'cargo', 'test', '--release', '--all-targets']
        self.assertEqual(build.observe(link, link / target.relative_to(self.root), command), 0)
        self.assertEqual(cache.document(target / build.STORE / 'owner.json')['relative'],
                         'target/seeddesk-checked-tests/root-mutator')
        self.assertEqual(collectors.declared_targets(self.root, self.common), [(self.root, target)])
        report = self.collect_targets()
        self.assertEqual(report.removed, 1)
        self.assertFalse(os.path.lexists(superseded))
        self.assertTrue(current.exists())
        # The link goes with its library; the object it named is the objects
        # collector's to judge.
        self.assertTrue(stored.exists())
        self.assertEqual(build.RELOCATABLE_DIRECTORY, checked_test_reuse.ALIAS_DIRECTORY)

    def test_paced_cleanup_refuses_a_linked_parent_and_a_replaced_root(self):
        outside = self.root / 'outside'
        payload = outside / 'payload'
        write_file(payload / 'kept', b'unrelated data')
        link = self.root / 'link'
        link.symlink_to(outside)
        for operation in (collectors.remove_paced, collectors.tree_bytes):
            with self.assertRaises(OSError):
                operation(link / 'payload', cache.Report(True))
        info = payload.stat()
        with self.assertRaisesRegex(Keep, 'cleanup tree changed'):
            collectors.remove_paced(payload, cache.Report(True), expected=[info.st_dev, info.st_ino + 1])
        self.assertEqual((payload / 'kept').read_bytes(), b'unrelated data')

    def test_paced_cleanup_pins_renamed_parents_and_unlinks_only_symlink_leaves(self):
        parent = self.root / 'parent'
        outside = self.root / 'outside'
        for directory in (parent, outside):
            write_file(directory / 'payload/nested/kept', b'data')
        (parent / 'payload/link').symlink_to(outside / 'payload')
        real_scandir = collectors.os.scandir
        switched = False
        def replace_after_open(descriptor):
            nonlocal switched
            if not switched:
                switched = True
                parent.rename(self.root / 'displaced')
                parent.symlink_to(outside)
            return real_scandir(descriptor)
        with mock.patch.object(collectors.os, 'scandir', side_effect=replace_after_open):
            collectors.remove_paced(parent / 'payload', cache.Report(True))
        self.assertTrue(switched)
        self.assertFalse((self.root / 'displaced/payload').exists())
        self.assertEqual((outside / 'payload/nested/kept').read_bytes(), b'data')
        leaf = self.root / 'leaf-link'
        leaf.symlink_to(outside / 'payload')
        self.assertEqual(collectors.remove_paced(leaf, cache.Report(True)), 0)
        self.assertFalse(os.path.lexists(leaf))
        self.assertTrue((outside / 'payload/nested/kept').exists())

    def test_paced_cleanup_refuses_a_child_swapped_before_open_and_closes_descriptors(self):
        payload = self.root / 'payload'
        outside = self.root / 'outside'
        (payload / 'child').mkdir(parents=True)
        write_file(outside / 'kept', b'unrelated data')
        real_open = collectors.os.open
        opened = []
        def replace_before_open(name, flags, *args, **kwargs):
            if name == 'child':
                (payload / 'child').rename(payload / 'displaced')
                (payload / 'child').symlink_to(outside)
            descriptor = real_open(name, flags, *args, **kwargs)
            opened.append(descriptor)
            return descriptor
        with mock.patch.object(collectors.os, 'open', side_effect=replace_before_open):
            with self.assertRaises(OSError):
                collectors.remove_paced(payload, cache.Report(True))
        for descriptor in opened:
            with self.assertRaises(OSError):
                os.fstat(descriptor)
        self.assertEqual((outside / 'kept').read_bytes(), b'unrelated data')

    def test_paced_cleanup_preserves_pacing_and_checks_the_pass_budget(self):
        payload = self.root / 'payload'
        write_file(payload / 'file', b'data')
        report = cache.Report(True)
        with mock.patch.object(report, 'check'), \
                mock.patch.object(collectors.time, 'monotonic', side_effect=[0, 1, 1, 1]), \
                mock.patch.object(collectors.time, 'sleep') as rest:
            collectors.remove_paced(payload, report)
        rest.assert_called_once_with(1)
        write_file(payload / 'kept', b'data')
        report = cache.Report(True)
        with mock.patch.object(report, 'check', side_effect=Keep('pass budget reached')):
            with self.assertRaisesRegex(Keep, 'pass budget reached'):
                collectors.remove_paced(payload, report)
        self.assertEqual((payload / 'kept').read_bytes(), b'data')

    def test_verified_tree_cleanup_keeps_its_pinned_parent_and_checks_identity(self):
        parent = self.root / 'parent'
        outside = self.root / 'outside'
        for directory in (parent, outside):
            write_file(directory / 'payload/kept', b'data')
        info = (parent / 'payload').stat()
        expected = [info.st_dev, info.st_ino]
        with self.assertRaisesRegex(Keep, 'cleanup tree changed'):
            collectors.remove_verified_tree(parent / 'payload', [info.st_dev, info.st_ino + 1])
        real_rmtree = collectors.shutil.rmtree
        def replace_before_removal(name, *, dir_fd):
            parent.rename(self.root / 'displaced')
            parent.symlink_to(outside)
            return real_rmtree(name, dir_fd=dir_fd)
        with mock.patch.object(collectors.shutil, 'rmtree', side_effect=replace_before_removal):
            collectors.remove_verified_tree(parent / 'payload', expected)
        self.assertFalse((self.root / 'displaced/payload').exists())
        self.assertEqual((outside / 'payload/kept').read_bytes(), b'data')
        with self.assertRaises(OSError):
            collectors.remove_verified_tree(parent / 'payload', expected)

    def test_a_cargo_target_no_declared_layout_describes_goes_whole(self):
        """Verifies obsolete targets (`target/seeddesk-controller-preflight`,
        `.artifacts/fault-target`) are removed rather than staying unregistered or keeping their
        newest configuration forever.
        """
        _, stored = self.stored(self.store, b'a library the preflight build linked')
        preflight = _make_cargo_target(self.root, 'target/seeddesk-controller-preflight', linked=stored)
        fault = _make_cargo_target(self.root, '.artifacts/fault-target/.seeddesk-release-cargo-targets/root')
        declared = _make_cargo_target(self.root, 'target/seeddesk-component-targets/root')
        elsewhere = _make_cargo_target(self.root, 'target/someone-elses-target')
        catalog = write_file(self.root / 'target/seeddesk-app-catalog/catalog.json', '{}')
        runtime = write_file(self.root / '.artifacts/fault-target/release/seeddesk', b'the composed fault runtime')
        dry = self.collect_targets(False)
        self.assertEqual(dry.reasons['eligible undeclared build targets'], 2)
        self.assertTrue(preflight.exists() and fault.exists())
        report = self.collect_targets()
        self.assertEqual(report.removed, 2)
        self.assertGreaterEqual(report.bytes['reclaimed'], 2 * 65536)
        self.assertFalse(os.path.lexists(preflight))
        self.assertFalse(os.path.lexists(fault))
        for kept in (declared, elsewhere, catalog, runtime, stored):
            self.assertTrue(kept.exists(), kept)
        self.assertEqual([path for path in self.root.rglob('.seeddesk-retired-*')], [])

    def test_an_undeclared_target_stays_while_built_in_or_named_by_a_job_of_its_checkout(self):
        preflight = _make_cargo_target(self.root, 'target/seeddesk-controller-preflight')
        child = self.hold_shared_lock(build.lock_path(self.root, preflight))
        report = self.collect_targets()
        self.assertTrue(any('busy lock' in reason for reason in report.reasons))
        self.assertTrue(preflight.exists())
        retire_process(child, group=True, terminate=False)
        # An older revision's own job may still build there.
        write_json(self.root / 'TestJobDefinitions.json', dict(jobs=[dict(
            id='build-controller-no-default-features',
            command='./scripts/cargo.sh --target-dir "$PWD/target/seeddesk-controller-preflight" build')]))
        report = self.collect_targets()
        self.assertEqual(report.reasons['a job of its checkout builds there'], 1)
        self.assertTrue(preflight.exists())
        (self.root / 'TestJobDefinitions.json').unlink()
        self.collect_targets()
        self.assertFalse(os.path.lexists(preflight))

    def test_a_cut_short_removal_of_an_undeclared_target_is_finished_by_the_next_pass(self):
        preflight = _make_cargo_target(self.root, 'target/seeddesk-controller-preflight')
        def cut_short(path, report, expected=None):
            (path / 'release/deps/libcontroller-0123456789abcdef.rlib').unlink()
            raise Keep('pass budget reached')
        with mock.patch.object(collectors, 'remove_paced', cut_short):
            report = self.collect_targets()
        self.assertEqual(report.removed, 0)
        self.assertFalse(os.path.lexists(preflight))
        retired = list((self.root / 'target').glob('.seeddesk-retired-*'))
        self.assertEqual(len(retired), 2)
        report = self.collect_targets()
        self.assertEqual(report.removed, 1)
        self.assertEqual(list((self.root / 'target').glob('.seeddesk-retired-*')), [])

    def test_a_build_where_seeddesk_keeps_its_targets_needs_a_declared_layout(self):
        ran = self.root / 'cargo-ran'
        cargo = write_file(self.root / 'fake-cargo.py', f'import os\nos.mkdir({str(ran)!r})\n')
        for relative in ('target/seeddesk-controller-preflight',
                         '.artifacts/fault-target/.seeddesk-release-cargo-targets/root',
                         'target/seeddesk-component-targets/other'):
            with self.subTest(relative=relative):
                self.assertEqual(build.observe(self.root, self.root / relative,
                                               [sys.executable, str(cargo), 'cargo', 'build']), 2)
                self.assertFalse(ran.exists())

    def test_every_target_a_job_builds_in_where_seeddesk_keeps_its_own_is_declared(self):
        """`observe` refuses to build where SeedDesk keeps its own targets in a
        place no declared layout describes, and the targets collector removes
        a target there: every job's target there has to be declared."""
        named = set()
        for definitions in [ROOT / 'TestJobDefinitions.json', *(ROOT / 'apps').glob('*/TestJobDefinitions.json')]:
            named.update(relative.replace('{app}', 'calculator') for relative in re.findall(
                r'--target-dir \\"\$PWD/([^"\\]+)\\"', definitions.read_text()))
        self.assertIn('target/seeddesk-checked-tests/root-clippy', named)
        self.assertIn('target/seeddesk-checked-tests/app-calculator', named)
        for relative in sorted(named):
            with self.subTest(relative=relative):
                self.assertFalse(build.undeclared_target(self.root, self.root / relative))

    def test_more_input_sets_than_the_old_bound_are_still_surveyed(self):
        """A listing refused past 20,000 compiler input sets stopped the whole
        objects pass, as the registry's had previously."""
        store = self.shared_policy(pressure_free_percent=0)
        (store / 'units').mkdir()
        (store / 'inputs').mkdir()
        record = write_file(store / 'input-set.json', '{}')
        for number in range(20_001):
            recipe = store / 'inputs' / f'{number:064x}'
            recipe.mkdir()
            os.link(record, recipe / (64 * 'c' + '.json'))
        report = self.collect_objects(False, seconds=math.inf)
        self.assertEqual(report.reasons['eligible input set of a retired record'], 20_001)

    def test_more_chat_placements_than_the_old_bound_still_reach_their_pools(self):
        """A listing refused past 8,192 chat placements stopped the whole
        runtime pass; every chat ever placed keeps one."""
        pool, path = self.pool()
        shutil.rmtree(self.common / 'seeddesk/runtime-pools')
        placements = self.common / 'seeddesk/mutator-storage'
        placements.mkdir()
        storage = pool.parent.parent
        for number in range(8_193):
            identity = f'{number:032x}'
            atomic_file.write_text(placements / f'{identity}.json', json.dumps(dict(
                schema=1, worktree=str(storage / f'chat-{number}-{identity}'), placed=True)))
        report = self.collect_runtime(seconds=math.inf)
        self.assertEqual(report.removed, 1)
        self.assertFalse(path.exists())

    def test_failed_compiler_and_unchanged_sessions_cannot_erase_unit_associations(self):
        target, crate = self.unit('kept-abc')
        store = _register_target(self.root, target)
        args = ['--crate-name', 'kept', '--out-dir', str(target / 'debug/deps'),
                '-C', 'incremental=' + str(target / 'debug/incremental'), '-C', 'extra-filename=-1234']
        with build.rustc_observation(args) as outcome:
            (crate / 's-new-session').mkdir()
            outcome['success'] = True
        path = next((store / 'compiler-units').glob('*.json'))
        before = path.read_bytes()
        with build.rustc_observation(args):
            (crate / 's-failed-session').mkdir()
        self.assertEqual(path.read_bytes(), before)
        with build.rustc_observation(args) as outcome:
            outcome['success'] = True
        self.assertEqual(path.read_bytes(), before)

    def test_project_without_git_still_runs_the_exact_command_and_exit_status(self):
        self.common.rename(self.root / 'unavailable-git')
        cargo = write_file(self.root / 'command.py', "print('ordinary command output'); raise SystemExit(23)\n")
        command = [sys.executable, '-B', str(ROOT / 'scripts/build_cache.py'),
                   '--root', str(self.root), '--target', str(self.root / 'target'), '--',
                   sys.executable, str(cargo), 'cargo', 'test']
        result = subprocess.run(command, capture_output=True, text=True, timeout=30)
        self.assertEqual(result.returncode, 23, result.stderr)
        self.assertEqual(result.stdout, 'ordinary command output\n')
        self.assertIn('observation unavailable', result.stderr)
        self.assertFalse((self.root / 'target' / build.STORE / 'use.json').exists())

    def test_configuration_identity_normalizes_relocation_and_separates_selection(self):
        other = self.root / 'relocated'
        def key(root, flags):
            command = [*rust_toolchain.rustup_command(), 'run', TOOLCHAIN, 'cargo', 'test', '--manifest-path', str(root / 'Cargo.toml'), *flags]
            return build.configuration(root, root / 'target', command, {'RUSTUP_TOOLCHAIN': TOOLCHAIN})
        self.assertEqual(key(self.root, ['-p', 'one']), key(other, ['-p', 'one']))
        self.assertNotEqual(key(self.root, ['-p', 'one']), key(self.root, ['-p', 'two']))
        self.assertNotEqual(key(self.root, ['--features', 'x']), key(self.root, ['--features', 'y']))
        self.assertEqual(key(self.root, ['--', 'first_test']), key(self.root, ['--', 'another_test']))
        self.assertEqual(key(self.root, ['-j8']), key(self.root, ['--jobs=2']))
        self.assertEqual(key(self.root, ['--offline']), key(self.root, []))

    def test_register_succeeds_when_common_git_registry_is_read_only(self):
        target = self.root / 'target'
        seeddesk_dir = self.common / 'seeddesk'
        seeddesk_dir.mkdir(exist_ok=True)
        seeddesk_dir.chmod(0o500)
        try:
            store = _register_target(self.root, target)
            self.assertTrue((store / 'owner.json').is_file())
            self.assertFalse((seeddesk_dir / 'compiler-cache/build-targets').exists())
        finally:
            seeddesk_dir.chmod(0o700)

    def test_objects_collector_retires_idle_legacy_locks_and_keeps_striped_and_held_locks(self):
        locks = self.store / 'locks'
        striped, idle_legacy, fresh_legacy, held_legacy = (
            locks / 'bucket-ab', locks / ('a' * 64), locks / ('b' * 64), locks / ('c' * 64))
        for path in (striped, idle_legacy, fresh_legacy, held_legacy):
            write_file(path, b'')
        old_time = time.time() - (collectors.LEGACY_LOCK_GRACE + 60)
        for path in (striped, idle_legacy, held_legacy):
            os.utime(path, (old_time, old_time))
        held_fd = os.open(held_legacy, os.O_RDWR | os.O_NOFOLLOW)
        try:
            self.assertTrue(lock_context.acquire_flock(
                held_fd, lock_context.LockMode.EXCLUSIVE, blocking=False,
                purpose=lock_context.LockPurpose.DEPENDENCY_COMPILATION))
            report = self.collect_objects(seconds=math.inf)
            self.assertFalse(idle_legacy.exists())
            self.assertTrue(striped.exists())
            self.assertTrue(fresh_legacy.exists())
            self.assertTrue(held_legacy.exists())
            self.assertEqual(report.retired['legacy compiler lock files'], 1)
        finally:
            lock_context.release_flock(held_fd)
            os.close(held_fd)

    def test_preview_executables_stay_retained_while_unused_libraries_retire(self):
        target, _ = self.unit()
        store = _register_target(self.root, target)
        binary = write_file(target / 'debug/preview', b'active executable')
        library = _make_library(target, 'kept', '0123456789abcdef', profile='debug')
        build.promote(store, target, 'complete', [], [], True, now=time.time() - 2 * cache.GRACE)
        self.collect_targets()
        self.assertFalse(library.exists())
        self.assertTrue(binary.exists())


class CompleteOutputTests(unittest.TestCase):
    def setUp(self):
        self.temp = temp_dir(self)
        self.root = self.temp / 'repository'
        init_git_repo(self.root)
        self.common = self.root / '.git'
        (self.common / 'seeddesk').mkdir()
        self.target = self.root / 'target'
        (self.target / 'release/deps').mkdir(parents=True)
        write_file(self.target / 'release/.cargo-lock', b'')
        self.store = _register_target(self.root, self.target)
        self.cursor = self.common / 'seeddesk/compiler-cache/targets-cursor.json'
        self.now = time.time()

    def executable(self, checksum='0123456789abcdef', kind='test-bin', macro=False):
        unit = self.target / 'release/.fingerprint' / ('fixture-' + checksum)
        stem = ('lib' if macro else kind) + '-fixture'
        write_file(unit / stem, '0123456789abcdef')
        write_json(unit / (stem + '.json'), dict(rustc=1, deps=[], local=[]))
        write_file(unit / ('dep-' + stem), b'fingerprint')
        write_file(unit / 'invoked.timestamp', b'')
        binary = self.target / 'release/deps' / (('lib' if macro else '') + 'fixture-' + checksum + ('.so' if macro else ''))
        write_file(binary, b'executable' * 8192)
        write_file(self.target / 'release/deps' / ('fixture-' + checksum + '.d'), b'depinfo')
        artifact = dict(target=dict(name='fixture', kind=['proc-macro' if macro else 'bin']),
                        profile=dict(test=not macro), filenames=[str(binary)])
        return unit, binary, artifact

    def obsolete(self, artifacts=(), scripts=()):
        build.promote(self.store, self.target, 'old', list(artifacts), list(scripts), False,
                      now=self.now - 4*cache.GRACE)
        build.promote(self.store, self.target, 'current', [], [], False, now=self.now - 2*cache.GRACE)
        return read_json(self.store / 'use.json')

    def collect(self, apply=True, **kwargs):
        report = cache.Report(apply, **kwargs)
        collectors.collect_targets(self.root, self.common, report)
        return report

    def checked_target(self, name):
        other = self.target / f'seeddesk-checked-tests/root-{name}'
        write_file(other / 'release/.cargo-lock', b'')
        store = _register_target(self.root, other)
        build.promote(store, other, 'empty', [], [], False)
        return other

    def bounded_pass(self, visited, limit=2):
        # Time never decides here: the budget is spent at the `limit`-th
        # visit, whatever the clock says.
        real_inventory = collectors.inventory
        report = cache.Report(True, seconds=10**9)
        visits = 0

        def visit(target):
            nonlocal visits
            visits += 1
            visited.append(target)
            if visits == limit:
                report.deadline = 0
            return real_inventory(target)

        with mock.patch.object(collectors, 'inventory', side_effect=visit):
            try:
                collectors.collect_targets(self.root, self.common, report)
            except Keep as error:
                self.assertEqual(str(error), 'pass budget reached')
        return report

    def legacy_observation(self, artifacts):
        state = self.obsolete(artifacts)
        state['outputs'] = {}
        legacy = state['configurations']['old']
        del legacy['output_units']
        del legacy['output_inventory_complete']
        cache.atomic(self.store / 'use.json', state)
        # Exercise the existing pressure policy without changing its idle
        # interval: these successful observations are already months old.
        cache.atomic(self.common / 'seeddesk/compiler-cache/budgets.json', dict(schema=1, private_bytes=0))

    def test_recorded_orphans_retire_without_claiming_unreported_files(self):
        unit, binary, artifact = self.executable()
        macro, dynamic, macro_artifact = self.executable('2222222222222222', macro=True)
        unknown, unknown_binary, _ = self.executable('3333333333333333')
        partial, partial_binary, partial_artifact = self.executable('4444444444444444')
        self.legacy_observation([artifact, macro_artifact, partial_artifact])
        for directory in (unit, macro, unknown):
            shutil.rmtree(directory)
        write_file(partial / 'unrecognized', b'incomplete fingerprint')
        report = self.collect()
        self.assertEqual(report.removed, 2)
        self.assertFalse(binary.exists())
        self.assertFalse(dynamic.exists())
        self.assertTrue(unknown_binary.exists())
        self.assertTrue(partial_binary.exists())
        self.assertTrue(binary.with_suffix('.d').exists())

    def test_recorded_orphans_keep_consumers_aliases_and_recreated_fingerprints(self):
        unit, binary, artifact = self.executable()
        self.legacy_observation([artifact])
        shutil.rmtree(unit)
        record = write_json(self.root / 'target/test-jobs/rust/queued.json',
                            dict(schema=1, executables=[dict(executable=str(binary))]))
        with build.target_use(self.root, self.target):
            self.assertEqual(self.collect().removed, 0)
        self.assertEqual(self.collect().removed, 0)
        record.unlink()
        alias = self.target / 'release/fixture'
        os.link(binary, alias)
        self.assertEqual(self.collect().removed, 0)
        alias.unlink()
        unit.mkdir()
        self.assertEqual(self.collect().removed, 0)
        unit.rmdir()
        self.assertEqual(self.collect().removed, 1)
        self.assertFalse(binary.exists())

    def test_recorded_orphans_with_changed_bytes_stay_protected(self):
        unit, binary, artifact = self.executable()
        self.legacy_observation([artifact])
        shutil.rmtree(unit)
        record = write_json(self.root / 'target/test-jobs/rust/queued.json',
                            dict(schema=1, executables=[dict(executable=str(binary))]))
        self.assertEqual(self.collect().removed, 0)
        write_file(binary, b'replaced since adoption')
        record.unlink()
        self.assertEqual(self.collect().removed, 0)
        self.assertTrue(binary.exists())

    def test_bounded_passes_continue_with_later_targets_and_dry_runs_keep_cursor(self):
        build.promote(self.store, self.target, 'empty', [], [], False)
        other = self.checked_target('later')
        visited = []
        for _ in range(2):
            report = cache.Report(True)
            def exhausted(target):
                visited.append(target)
                report.deadline = 0
                raise Keep('pass budget reached')
            with mock.patch.object(collectors, 'inventory', side_effect=exhausted):
                with self.assertRaisesRegex(Keep, 'pass budget reached'):
                    collectors.collect_targets(self.root, self.common, report)
        self.assertEqual(visited, [self.target, other])
        before = self.cursor.read_bytes()
        self.collect(False)
        self.assertEqual(self.cursor.read_bytes(), before)

    def test_a_round_spread_over_bounded_passes_reaches_the_sweep_of_undeclared_targets(self):
        """A multi-pass round over registered targets must advance without wrapping, sweep
        undeclared targets after the last target, clear the cursor, and leave unfinished empty so
        the 6-hour cadence applies.
        """
        build.promote(self.store, self.target, 'empty', [], [], False)
        registered = [self.target, *(self.checked_target(name) for name in 'abcd')]
        idle = _make_cargo_target(self.root, 'target/seeddesk-controller-preflight', crate='old')
        building = _make_cargo_target(self.root, 'target/seeddesk-old-layout', crate='old')
        visited = []
        with (building / 'release/.cargo-lock').open('rb') as lock:
            fcntl.flock(lock, fcntl.LOCK_EX)
            first = self.bounded_pass(visited)
            second = self.bounded_pass(visited)
            self.assertEqual(first.unfinished, 'budget')
            self.assertEqual(second.unfinished, 'budget')
            self.assertTrue(idle.exists())
            self.assertTrue(self.cursor.exists())
            third = self.bounded_pass(visited)
            self.assertIsNone(third.unfinished)
            self.assertEqual(visited, registered)
            self.assertFalse(os.path.lexists(idle))
            self.assertTrue(building.exists())
            self.assertTrue(any('busy lock: Cargo profile' in reason for reason in third.reasons))
        self.assertTrue((building / 'release/deps/libold-0123456789abcdef.rlib').exists())
        self.assertEqual(list(self.target.glob('.seeddesk-retired-*')), [])
        for target in registered:
            self.assertTrue(target.exists(), target)
        self.assertFalse(self.cursor.exists())

    def test_spilled_sweep_finishes_round_with_empty_remainder_and_clears_cursor(self):
        """When the pass visiting the final target exhausts its budget before
        sweeping, the next pass runs the sweep with its full budget, clears the
        cursor, and returns unfinished=None."""
        build.promote(self.store, self.target, 'empty', [], [], False)
        registered = [self.target, *(self.checked_target(name) for name in 'abcde')]
        idle = _make_cargo_target(self.root, 'target/seeddesk-controller-preflight', crate='old')
        visited = []
        for _ in range(3):
            report = self.bounded_pass(visited)
            self.assertEqual(report.unfinished, 'budget')
        self.assertEqual(visited, registered)
        self.assertTrue(idle.exists())
        self.assertTrue(read_json(self.cursor)['sweep_due'])
        shares = []
        real_sweep = collectors.sweep_undeclared_targets
        def record_sweep(root, report, share=1.0):
            shares.append(share)
            return real_sweep(root, report, share=share)
        with mock.patch.object(collectors, 'sweep_undeclared_targets', side_effect=record_sweep):
            final_pass = self.bounded_pass(visited)
        self.assertEqual(shares, [1.0])
        self.assertIsNone(final_pass.unfinished)
        self.assertEqual(visited, registered)
        self.assertFalse(os.path.lexists(idle))
        self.assertFalse(self.cursor.exists())

    def test_preexisting_cursor_at_final_target_clears_and_dry_run_ignores_cursor(self):
        build.promote(self.store, self.target, 'empty', [], [], False)
        other = self.checked_target('later')
        cache.atomic(self.cursor, dict(schema=1, last_target=[str(self.root), str(other)], sweep_due=False))
        # Dry run must inspect every target even when the apply cursor sits at final.
        seen = []
        real_inventory = collectors.inventory
        def track(target):
            seen.append(target)
            return real_inventory(target)
        with mock.patch.object(collectors, 'inventory', side_effect=track):
            self.collect(False)
        self.assertEqual(seen, [self.target, other])
        self.assertTrue(self.cursor.exists())
        report = self.collect()
        self.assertIsNone(report.unfinished)
        self.assertFalse(self.cursor.exists())
        # Next round starts at the first target rather than skipping everything.
        seen.clear()
        with mock.patch.object(collectors, 'inventory', side_effect=track):
            next_round = self.collect()
        self.assertIsNone(next_round.unfinished)
        self.assertEqual(seen, [self.target, other])

    def test_share_capped_sweep_timeout_does_not_poison_unfinished_on_completion(self):
        build.promote(self.store, self.target, 'empty', [], [], False)
        self.checked_target('later')
        cache.atomic(self.cursor, dict(schema=1, last_target=[str(self.root), str(self.target)], sweep_due=True))
        calls = 0
        real_retire = collectors.retire_undeclared_targets
        def first_times_out_in_share(root, report):
            nonlocal calls
            calls += 1
            if calls == 1:
                # Simulate only the shortened share deadline firing while the
                # pass's real deadline is still far away.
                report.deadline = 0
                report.check()
            return real_retire(root, report)
        with mock.patch.object(collectors, 'retire_undeclared_targets', side_effect=first_times_out_in_share):
            report = self.collect(seconds=10**9)
        self.assertEqual(calls, 2)
        self.assertIsNone(report.unfinished)
        self.assertFalse(self.cursor.exists())

    def test_lazy_checkout_allocation_keeps_full_checkout_budget_across_split_passes(self):
        # Checkout A has two targets whose combined size exceeds private_bytes
        # while the second target alone is below private_bytes.
        first_a = self.target
        second_a = self.target / 'seeddesk-checked-tests/root-second'
        (second_a / 'release/deps').mkdir(parents=True)
        write_file(second_a / 'release/.cargo-lock', b'')
        write_file(first_a / 'release/deps/padding.bin', b'a' * (64 * 1024))
        store_a2 = _register_target(self.root, second_a)
        unit_old = second_a / 'release/incremental/old-0123456789abcdef'
        write_file(unit_old / 's-old-1/payload.bin', b'b' * 8192)
        unit_new = second_a / 'release/incremental/new-fedcba9876543210'
        write_file(unit_new / 's-new-1/payload.bin', b'c' * 8192)
        build.promote(self.store, first_a, 'empty', [], [], False)
        build.promote(store_a2, second_a, 'old', [dict(target=dict(name='old'), filenames=[])], [], False,
                      now=self.now - 2 * 86400)
        build.promote(store_a2, second_a, 'current', [dict(target=dict(name='new'), filenames=[])], [], False,
                      now=self.now)
        # Checkout B is a second linked worktree sorted after checkout A.
        worktree_b = self.temp / 'z-worktree'
        git(self.root, 'commit', '--allow-empty', '-m', 'init')
        add_worktree(self.root, worktree_b, branch='wt-b')
        target_b = worktree_b / 'target'
        write_file(target_b / 'release/.cargo-lock', b'')
        store_b = _register_target(worktree_b, target_b)
        build.promote(store_b, target_b, 'empty', [], [], False)
        size_a2 = collectors.checkout_allocation(self.root, [second_a])
        size_a_total = collectors.checkout_allocation(self.root, [first_a, second_a])
        self.assertLess(size_a2, size_a_total)
        cache.atomic(self.common / 'seeddesk/compiler-cache/budgets.json',
                     dict(schema=1, private_bytes=(size_a2 + size_a_total) // 2))
        measured = []
        real_alloc = collectors.checkout_allocation
        def track_alloc(checkout, targets, check=lambda: None):
            measured.append((checkout, list(targets)))
            return real_alloc(checkout, targets, check)
        # Pass 1 stops after first_a: checkout B must not be walked during Pass 1.
        real_inventory = collectors.inventory
        def stop_after_first(target):
            if target == first_a:
                pass1.deadline = 0
            return real_inventory(target)
        pass1 = cache.Report(True, seconds=10**9)
        with patch_attrs(collectors, checkout_allocation=track_alloc, inventory=stop_after_first):
            with self.assertRaisesRegex(Keep, 'pass budget reached'):
                collectors.collect_targets(self.root, self.common, pass1)
        self.assertEqual([c for c, _ in measured], [self.root])
        self.assertEqual(measured[0][1], [first_a, second_a])
        # Pass 2 continues at second_a and must still measure both of A's targets
        # so pressure retires unit_old even though first_a was visited in Pass 1.
        measured.clear()
        with patch_attrs(collectors, checkout_allocation=track_alloc):
            pass2 = self.collect(seconds=10**9)
        self.assertEqual(measured[0], (self.root, [first_a, second_a]))
        self.assertEqual(measured[1], (worktree_b, [target_b]))
        self.assertFalse(unit_old.exists())
        self.assertTrue(unit_new.exists())
        self.assertIsNone(pass2.unfinished)

    def test_mid_target_budget_exhaustion_persists_use_json_and_retries_target(self):
        libs = [_make_library(self.target, f'crate{idx}', f'{idx + 1:016x}', content=b'library' * 1024)
                for idx in range(2)]
        build.promote(self.store, self.target, 'old',
                      [dict(target=dict(name=f'crate{idx}', kind=['lib']),
                            profile=dict(test=False), filenames=[str(rlib)]) for idx, rlib in enumerate(libs)],
                      [], False, now=self.now - 4 * cache.GRACE)
        build.promote(self.store, self.target, 'current', [], [], False, now=self.now)
        cache.atomic(self.common / 'seeddesk/compiler-cache/budgets.json', dict(schema=1, private_bytes=0))
        pass1 = cache.Report(True)
        pass1.removal_cap = 1
        with self.assertRaisesRegex(Keep, 'pass budget reached'):
            collectors.collect_targets(self.root, self.common, pass1)
        self.assertEqual(pass1.removed, 1)
        self.assertEqual(pass1.unfinished, 'budget')
        state_after_1 = read_json(self.store / 'use.json')
        self.assertEqual(len(state_after_1['libraries']), 1)
        self.assertFalse(self.cursor.exists())
        pass2 = self.collect()
        self.assertEqual(pass2.removed, 1)
        self.assertIsNone(pass2.unfinished)
        self.assertNotIn('unknown library evidence', pass2.reasons)
        self.assertEqual(read_json(self.store / 'use.json')['libraries'], {})
        self.assertTrue(all(not rlib.exists() for rlib in libs))

    def test_targets_pass_without_forward_progress_waits_for_cadence(self):
        build.promote(self.store, self.target, 'empty', [], [], False)
        report = cache.Report(True, seconds=10**9)
        def slow_allocation(_checkout, _targets, check=lambda: None):
            report.deadline = 0
            check()
        with mock.patch.object(collectors, 'checkout_allocation', side_effect=slow_allocation):
            with self.assertRaisesRegex(Keep, 'pass budget reached'):
                collectors.collect_targets(self.root, self.common, report)
        # Zero forward progress clears unfinished so the scheduler waits for
        # the six-hour cadence instead of spinning every minute.
        self.assertIsNone(report.unfinished)

    def test_protected_paths_hoisting_and_reference_index_match_exact_semantics(self):
        import build_units
        storage = self.root / 'storage'
        _write_storage_marker(storage, self.common)
        for idx in range(5):
            ident = f'{idx:032x}'
            _write_placement(self.common, ident, storage / f'chat-{idx}-{ident}')
        with mock.patch.object(build_units, 'storage_marker', wraps=build_units.storage_marker) as marker:
            build_units.protected_paths(self.root, self.common)
        self.assertEqual(marker.call_count, 1)
        refs = {
            str(self.target / 'release/deps/libfoo-1234.rlib'),
            str(self.target / 'release/.fingerprint/crate-abcd/dep-lib-crate'),
            'target/release/deps/bin-9999/nested/file',
            'release/build/pkg/out//double/slash',
            'release/trailing/',
            'release/deps/foo-bar',
        }
        index = build_units.ReferenceIndex(refs)
        cases = [
            dict(trees={'release/.fingerprint/crate-abcd': None}, files={}),
            dict(trees={}, files={'release/deps/libfoo-1234.rlib': None}),
            dict(trees={'release/deps/bin-9999': None}, files={}),
            dict(trees={'release/deps/foo': None}, files={}),
            dict(trees={'release/build/pkg/out': None}, files={}),
            dict(trees={'release/trailing': None}, files={}),
            dict(trees={'./release/.fingerprint/crate-abcd/': None}, files={}),
            dict(trees={'release/deps/unrelated': None}, files={}),
        ]
        for value in cases:
            self.assertEqual(
                build_units.referenced(self.root, self.target, value, index),
                build_units.referenced(self.root, self.target, value, refs),
                value,
            )
        with mock.patch.object(build_units, '_common_protected_paths',
                               wraps=build_units._common_protected_paths) as scan:
            with build_units.reuse_common_protected_paths(self.common):
                build_units.protected_paths(self.root, self.common)
                build_units.protected_paths(self.root, self.common)
                with build_units.fresh_protected_paths():
                    build_units.protected_paths(self.root, self.common)
        self.assertEqual(scan.call_count, 2)

    def test_only_successfully_observed_complete_executables_and_macros_retire(self):
        unit, binary, artifact = self.executable()
        macro, dynamic, macro_artifact = self.executable('2222222222222222', macro=True)
        unknown, unknown_binary, _ = self.executable('3333333333333333')
        self.obsolete([artifact, macro_artifact])
        report = self.collect()
        self.assertFalse(unit.exists())
        self.assertFalse(binary.exists())
        self.assertFalse(macro.exists())
        self.assertFalse(dynamic.exists())
        self.assertTrue(unknown.exists())
        self.assertTrue(unknown_binary.exists())
        self.assertEqual(report.removed, 2)

    def test_queued_record_and_both_legacy_checkpoint_maps_keep_outputs(self):
        unit, binary, artifact = self.executable()
        self.obsolete([artifact])
        for relative, value in (
            ('target/test-jobs/rust/queued.json', dict(schema=1, executables=[dict(executable=str(binary))])),
            ('.artifacts/checkpoints/legacy.json', dict(steps={'step': {'outputs': [str(binary)]}})),
            ('.artifacts/checkpoints/legacy.json', dict(saved_before_failure={'step': {'outputs': [str(binary)]}})),
        ):
            path = write_json(self.root / relative, value)
            self.assertEqual(self.collect().removed, 0)
            self.assertTrue(unit.exists())
            path.unlink()
        self.assertEqual(self.collect().removed, 1)

    def test_incomplete_changed_units_current_alias_and_live_leases_stay(self):
        unit, binary, artifact = self.executable()
        self.obsolete([artifact])
        alias = self.target / 'release/fixture'
        os.link(binary, alias)
        # An alias published later is also a live output. The inventory did
        # not name it, so its external hard link must conservatively retain.
        with build.target_use(self.root, self.target):
            self.assertEqual(self.collect().removed, 0)
        alias.unlink()
        write_file(unit / 'unknown-new-output', b'new')
        self.assertEqual(self.collect().removed, 0)
        self.assertTrue(binary.exists())

    def test_native_output_is_a_complete_observed_directory(self):
        checksum = '4444444444444444'
        unit = self.target / 'release/.fingerprint' / ('fixture-' + checksum)
        stem = 'run-build-script-build-script-build'
        write_file(unit / stem, checksum)
        write_json(unit / (stem + '.json'), dict(rustc=1, deps=[], local=[]))
        directory = self.target / 'release/build' / ('fixture-' + checksum)
        out = directory / 'out'
        write_file(out / 'native.a', b'native' * 8192)
        for name in ('invoked.timestamp', 'output', 'stderr'):
            write_file(directory / name, b'')
        write_file(directory / 'root-output', str(out))
        self.obsolete(scripts=[dict(out_dir=str(out))])
        self.assertEqual(self.collect().removed, 1)
        self.assertFalse(directory.exists())
        self.assertFalse(unit.exists())

    def test_incomplete_inventory_retains_prior_dependency_graph(self):
        unit, binary, artifact = self.executable()
        build.promote(self.store, self.target, 'same', [artifact], [], False, now=self.now - 86400)
        before = read_json(self.store / 'use.json')['configurations']['same']
        unsupported = dict(target=dict(name='unsupported', kind=['bin']), filenames=['/unknown/output'])
        build.promote(self.store, self.target, 'same', [unsupported], [], False, now=self.now)
        after = read_json(self.store / 'use.json')['configurations']['same']
        self.assertFalse(after['output_inventory_complete'])
        self.assertEqual(after['output_units'], before['output_units'])
        self.assertEqual(after['artifacts'], before['artifacts'])
        self.assertTrue(binary.exists())

    def test_current_release_alias_retains_native_dependencies_of_configuration(self):
        unit, binary, artifact = self.executable(kind='bin')
        self.obsolete([artifact])
        alias = self.target / 'release/fixture'
        os.link(binary, alias)
        self.assertEqual(self.collect().removed, 0)
        alias.unlink()
        self.assertEqual(self.collect().removed, 1)

    def test_interrupted_staging_recovers_only_staged_inode(self):
        unit, binary, artifact = self.executable()
        self.obsolete([artifact])
        original = Path.rename
        def interrupted(path, destination):
            if path == binary:
                raise OSError('interrupted after fingerprint staging')
            return original(path, destination)
        with mock.patch.object(Path, 'rename', interrupted):
            self.collect()
        self.assertFalse(unit.exists())
        self.assertTrue(binary.exists())
        # A later Cargo invocation recreates the original fingerprint name.
        write_file(unit / 'new-build', 'new evidence of compilation')
        self.collect()
        self.assertEqual((unit / 'new-build').read_text(), 'new evidence of compilation')
        self.assertTrue(binary.exists())
        self.assertEqual(list((self.store / 'retired').iterdir()), [])

    def test_workspace_lifecycle_fence_prevents_concurrent_retirement(self):
        unit, binary, artifact = self.executable()
        self.obsolete([artifact])
        identity = 'a' * 32
        git(self.root, 'symbolic-ref', 'HEAD', 'refs/heads/mutator/' + identity + '/chat-1')
        store = self.common / 'seeddesk/mutator-chats'
        store.mkdir()
        lifecycle = store / (identity + '.workspace.lock')
        with cache.exclusive(lifecycle, lock_context.LockPurpose.WORKSPACE_REMOVAL, create=True):
            self.assertEqual(self.collect().removed, 0)
            self.assertTrue(binary.exists())
        self.assertEqual(self.collect().removed, 1)

    def test_relocated_checkpoint_ledger_remains_a_durable_consumer(self):
        unit, binary, artifact = self.executable()
        self.obsolete([artifact])
        identity = 'b' * 32
        storage = self.root / 'storage'
        _write_storage_marker(storage, self.common)
        _write_placement(self.common, identity, storage / ('chat-1-' + identity))
        write_json(storage / '.seeddesk-private/gate-checkpoints' / identity / 'ledger.json',
                   dict(saved_before_failure={'compile': {'outputs': [str(binary)]}}))
        self.assertEqual(self.collect().removed, 0)
        self.assertTrue(binary.exists())

    def test_new_record_at_retirement_boundary_preserves_candidate(self):
        import build_units
        unit, binary, artifact = self.executable()
        self.obsolete([artifact])
        original = build_units.protected_paths
        calls = 0
        def publish(checkout, common):
            nonlocal calls
            calls += 1
            return original(checkout, common) | ({str(binary)} if calls > 1 else set())
        with mock.patch.object(build_units, 'protected_paths', publish):
            self.assertEqual(self.collect().removed, 0)
        self.assertTrue(binary.exists())


class ForwardedTargetLeaseTests(unittest.TestCase):
    def test_checked_parent_passes_one_exclusive_lease_through_app_wrapper(self):
        import app_dependency_cache
        root = temp_dir(self)
        target = root / 'target'
        target.mkdir()
        with build.forwarded_target_use(root, target) as fd:
            self.assertGreaterEqual(fd, 10)
            with app_dependency_cache.target_lease(target, root) as nested:
                self.assertEqual(nested, fd)
            with self.assertRaises(Keep):
                with cache.exclusive(build.lock_path(root, target), lock_context.LockPurpose.ACCEPTANCE_BUILD_LANE_CLEANUP):
                    self.fail('collector entered an inherited checked build')
            child = subprocess.run([sys.executable, '-c',
                'import os,sys; import build_cache; from pathlib import Path; '
                'from app_dependency_cache import target_lease; '
                'root=Path(sys.argv[1]); '
                'context=target_lease(root / "target", root); '
                'fd=context.__enter__(); print(os.fstat(fd).st_ino); context.__exit__(None,None,None)', str(root)],
                env={**os.environ, 'PYTHONPATH': str(ROOT / 'scripts')},
                pass_fds=(fd,), capture_output=True, text=True, timeout=30, check=True)
            self.assertEqual(int(child.stdout), os.fstat(fd).st_ino)
        with cache.exclusive(build.lock_path(root, target), lock_context.LockPurpose.ACCEPTANCE_BUILD_LANE_CLEANUP):
            pass
