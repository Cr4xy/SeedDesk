"""Deterministic source lifetime and retirement fixtures, never the live catalog."""
import contextlib
import json
import os
from pathlib import Path
import socket
import sys
import tempfile
import threading
import unittest
from unittest import mock

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / 'scripts'))
import atomic_file
import background_maintenance as maintenance
import cache_maintenance as cache
import generation_bundle_cleanup as bundles
from diagnostic_lifetime import Keep
from lock_context import LockMode, LockPurpose, held_flock
from seeddesk_locations import RuntimeLocations, resolve


class BundleCleanupTests(unittest.TestCase):
    def setUp(self):
        self.temporary = tempfile.TemporaryDirectory()
        self.addCleanup(self.temporary.cleanup)
        self.home = Path(self.temporary.name)
        self.layout = RuntimeLocations(os.geteuid(), self.home)
        self.catalog = Path(self.layout.resolve('GENERATION_CATALOG_DIRECTORY'))
        self.catalog.mkdir(parents=True)
        self.staged = self.catalog.parent
        self.install = Path(self.layout.resolve('PRIVATE_ROOT')) / resolve('ACCOUNT_INSTALLATION_LOCK_NAME')
        self.install.touch()
        self.operation = self.home / 'operation.lock'
        self.operation.touch()
        (self.catalog / bundles.LIFETIME_LOCK).touch(mode=0o600)
        self.canonical('b' * 64)
        # Leave no sealed fixture directories for tempfile's reaper.
        def thaw():
            for root, directories, _files in os.walk(self.home, followlinks=False):
                Path(root).chmod(0o700)
        self.addCleanup(thaw)

    def canonical(self, candidate):
        atomic_file.write_text(self.staged / 'canonical', candidate + '\n')

    def publish(self, candidate='a' * 64, *, include_renderer=True):
        bundle = self.catalog / candidate
        (bundle / 'applications').mkdir(parents=True)
        members = ['seeddesk-desktop']
        if include_renderer:
            members.append('seeddesk-renderer')
        members.extend(['applications/app-catalog', 'applications/test_app'])
        for name in members:
            atomic_file.write_bytes(bundle / name, b'fixture executable' * 512)
            (bundle / name).chmod(0o500)
        (bundle / 'applications').chmod(0o500)
        bundle.chmod(0o500)
        return bundle

    def collect(self, report=None, readiness=lambda _: None):
        report = report or cache.Report(True)
        bundles.collect_bundles(report, self.layout, self.operation, readiness)
        return report

    @contextlib.contextmanager
    def lock(self, path, mode=LockMode.EXCLUSIVE):
        with path.open('rb') as stream:
            with held_flock(stream.fileno(), mode, blocking=True, purpose=LockPurpose.GENERATION_BUNDLE_CLEANUP) as held:
                self.assertTrue(held)
                yield

    def test_canonical_and_independent_installed_active_and_accepted_copies(self):
        candidate = self.publish()
        canonical = self.publish('b' * 64)
        copies = []
        for name in ['installed', 'active-snapshot', 'retained-installation', 'accepted-gate']:
            copy = self.home / name
            atomic_file.write_bytes(copy, (candidate / 'seeddesk-desktop').read_bytes())
            copies.append(copy)
        allocated = sum(p.stat().st_blocks * 512 for p in candidate.rglob('*') if p.is_file())
        result = self.collect()
        self.assertEqual(result.removed, 1)
        self.assertEqual(result.bytes['reclaimed'], allocated)
        self.assertFalse(candidate.exists())
        self.assertEqual(canonical.joinpath('seeddesk-desktop').read_bytes(), b'fixture executable' * 512)
        self.assertTrue(all(copy.read_bytes() == b'fixture executable' * 512 for copy in copies))

    def test_publication_installation_and_queued_reader_holds_defer_collection(self):
        candidate = self.publish()
        for path, mode in [(self.operation, LockMode.EXCLUSIVE), (self.install, LockMode.EXCLUSIVE),
                           (self.catalog / bundles.LIFETIME_LOCK, LockMode.SHARED)]:
            with self.subTest(path=path.name), self.lock(path, mode):
                result = self.collect()
                self.assertEqual(result.removed, 0)
                self.assertEqual(result.unfinished, 'busy')
                self.assertTrue(candidate.exists())
        self.assertEqual(self.collect().removed, 1)

    def test_old_or_unavailable_broker_retains_every_source_before_restart(self):
        candidate = self.publish()
        def unavailable(_layout):
            raise Keep('running broker does not support bundle source leases')
        self.assertEqual(self.collect(readiness=unavailable).removed, 0)
        result = self.collect(readiness=unavailable)
        self.assertEqual(result.unfinished, 'retry')
        self.assertEqual(maintenance.next_due('bundles', dict(output=json.dumps(result.result())), 1000,
                                              maintenance.CADENCE['bundles']), 1000 + maintenance.RETRY)
        self.assertTrue(candidate.exists())
        self.assertFalse((self.staged / bundles.RETIREMENTS).exists())

    def test_malformed_canonical_linked_ancestors_and_linked_payloads_are_kept(self):
        candidate = self.publish()
        canonical = self.staged / 'canonical'
        atomic_file.write_text(canonical, 'unknown')
        self.assertEqual(self.collect().removed, 0)
        self.canonical('b' * 64)
        with self.subTest(kind='hard link'):
            os.link(candidate / 'seeddesk-desktop', self.home / 'linked')
            self.assertEqual(self.collect().removed, 0)
            (self.home / 'linked').unlink()
        candidate.chmod(0o700)
        desktop = candidate / 'seeddesk-desktop'
        desktop.unlink()
        outside = self.home / 'outside'
        atomic_file.write_text(outside, 'preserve me')
        desktop.symlink_to(outside)
        candidate.chmod(0o500)
        self.assertEqual(self.collect().removed, 0)
        self.assertEqual(outside.read_text(), 'preserve me')
        # A catalog reached through an alias is not an owned store.
        moved = self.staged / 'moved'
        self.catalog.rename(moved)
        self.catalog.symlink_to(moved, target_is_directory=True)
        self.assertEqual(self.collect().removed, 0)
        self.assertTrue(moved.joinpath(candidate.name).exists())

    def test_renderer_payload_validation_and_legacy_two_entry_bundle_cleanup(self):
        # A hard-linked, symlinked, or unsealed seeddesk-renderer is kept, never deleted.
        candidate = self.publish('d' * 64)
        with self.subTest(kind='renderer hard link'):
            os.link(candidate / 'seeddesk-renderer', self.home / 'linked-renderer')
            self.assertEqual(self.collect().removed, 0)
            (self.home / 'linked-renderer').unlink()
        with self.subTest(kind='renderer unsealed'):
            candidate.chmod(0o700)
            (candidate / 'seeddesk-renderer').chmod(0o755)
            candidate.chmod(0o500)
            self.assertEqual(self.collect().removed, 0)
            candidate.chmod(0o700)
            (candidate / 'seeddesk-renderer').chmod(0o500)
            candidate.chmod(0o500)
        with self.subTest(kind='renderer symlink'):
            candidate.chmod(0o700)
            (candidate / 'seeddesk-renderer').unlink()
            outside = self.home / 'outside-renderer'
            atomic_file.write_text(outside, 'preserve renderer')
            (candidate / 'seeddesk-renderer').symlink_to(outside)
            candidate.chmod(0o500)
            self.assertEqual(self.collect().removed, 0)
            self.assertEqual(outside.read_text(), 'preserve renderer')
        # A legacy two-entry bundle (before seeddesk-renderer existed) still retires cleanly.
        legacy = self.publish('e' * 64, include_renderer=False)
        result = self.collect()
        self.assertEqual(result.removed, 1)
        self.assertFalse(legacy.exists())
        self.assertTrue(candidate.exists())

    def test_canonical_change_and_inode_replacement_after_intent_are_rechecked(self):
        candidate = self.publish()
        report = cache.Report(True)
        original = report.intent
        def changed(*args):
            intent = original(*args)
            self.canonical(candidate.name)
            return intent
        report.intent = changed
        self.assertEqual(self.collect(report).removed, 0)
        self.assertTrue(candidate.exists())
        self.canonical('b' * 64)
        report = cache.Report(True)
        def replaced(*_args):
            candidate.rename(self.home / 'old')
            self.publish()
            return 'a' * 32
        report.intent = replaced
        self.assertEqual(self.collect(report).removed, 0)
        self.assertTrue(candidate.exists())

    def test_interrupted_retirement_recovers_at_rename_chmod_and_each_unlink(self):
        # Each prefix of destructive steps is recoverable; no age, byte rehash
        # or process-liveness test decides when a prefix can be completed.
        for cut in range(8):
            with self.subTest(cut=cut):
                candidate = self.publish()
                real_remove = bundles.remove_retired
                count = 0
                unlink = os.unlink
                chmod = os.fchmod
                def interrupt(operation, *args, **kwargs):
                    nonlocal count
                    count += 1
                    if count == cut:
                        raise InterruptedError('fixture interruption')
                    return operation(*args, **kwargs)
                def partial(*args):
                    if cut == 0:
                        raise InterruptedError('after rename')
                    with mock.patch.object(os, 'unlink', side_effect=lambda *a, **k: interrupt(unlink, *a, **k)), \
                         mock.patch.object(os, 'fchmod', side_effect=lambda *a, **k: interrupt(chmod, *a, **k)):
                        return real_remove(*args)
                with mock.patch.object(bundles, 'remove_retired', side_effect=partial):
                    self.collect()
                self.assertFalse(candidate.exists())
                self.collect()
                self.assertEqual(list((self.staged / bundles.RETIREMENTS).iterdir()), [])

    def test_changed_or_new_retirement_members_and_unrecorded_directories_survive(self):
        candidate = self.publish()
        with mock.patch.object(bundles, 'remove_retired', side_effect=InterruptedError('after rename')):
            self.collect()
        payload = next(self.catalog.glob(bundles.RETIRED_PREFIX + '*'))
        payload.chmod(0o700)
        atomic_file.write_text(payload / 'unknown', 'keep')
        result = self.collect()
        self.assertEqual(result.removed, 0)
        self.assertEqual((payload / 'unknown').read_text(), 'keep')
        self.assertFalse(candidate.exists())

    def test_dry_run_and_budgeted_pass_continuation(self):
        self.publish()
        self.publish('c' * 64)
        dry = self.collect(cache.Report(False))
        self.assertEqual(dry.removed, 0)
        self.assertGreater(dry.bytes['eligible'], 0)
        report = cache.Report(True)
        report.removal_cap = 1
        self.collect(report)
        self.assertEqual(report.removed, 1)
        self.assertEqual(report.unfinished, 'budget')
        self.assertEqual(maintenance.next_due('bundles', dict(output=json.dumps(report.result())), 1000,
                                              maintenance.CADENCE['bundles']), 1000 + maintenance.FOLLOW_UP)
        self.assertEqual(self.collect().removed, 1)

    def test_readiness_is_authenticated_and_bound_to_the_brokers_catalog(self):
        runtime = self.home / 'runtime'
        runtime.mkdir()
        path = runtime / 'control'
        class Layout:
            def resolve(_self, name):
                return path if name == 'GENERATION_CONTROL_PATH' else self.layout.resolve(name)
        for compatible in [False, True]:
            if path.exists():
                path.unlink()
            with socket.socket(socket.AF_UNIX) as listener:
                listener.bind(str(path))
                listener.listen()
                errors = []
                def serve():
                    try:
                        for _ in range(2):
                            with listener.accept()[0] as peer:
                                request = json.loads(peer.makefile('rb').read())
                                if request['version'] == 0:
                                    response = dict(status='rejected', version=7, reason='version')
                                else:
                                    info = self.catalog.stat()
                                    response = dict(status='bundle_lifetime', version=7, lifetime_version=1,
                                                    catalog_device=info.st_dev, catalog_inode=info.st_ino + (not compatible))
                                peer.sendall(json.dumps(response).encode())
                    except BaseException as error:
                        errors.append(error)
                worker = threading.Thread(target=serve)
                worker.start()
                try:
                    if compatible:
                        bundles.broker_supports_lifetimes(Layout())
                    else:
                        with self.assertRaises(Keep):
                            bundles.broker_supports_lifetimes(Layout())
                finally:
                    worker.join(timeout=10)
                self.assertFalse(worker.is_alive())
                self.assertEqual(errors, [])


if __name__ == '__main__':
    unittest.main()
