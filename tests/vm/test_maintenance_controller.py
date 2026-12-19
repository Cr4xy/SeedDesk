import hashlib
import contextlib
import io
import json
import os
from pathlib import Path
import sys
import tempfile
import unittest
from unittest.mock import patch

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / 'scripts'))
import atomic_file
import build_identity
from test_build_identity import image_with_slots
import maintenance_controller as maintenance
import root_work_status as status


class MaintenanceControllerTests(unittest.TestCase):
    def setUp(self):
        self.scratch = tempfile.TemporaryDirectory()
        self.addCleanup(self.scratch.cleanup)
        self.root = Path(self.scratch.name)

    def compiled_controller(self, build_id, target_directory=None):
        target = target_directory or self.root / maintenance.RETAINED_DIRECTORY / 'cargo'
        source = target / 'release/seeddeskctl'
        source.parent.mkdir(parents=True, exist_ok=True)
        atomic_file.write_bytes(source, image_with_slots(1))
        source.chmod(0o755)
        build_identity.stamp_build_id(source, build_id)
        return source

    def select_controller(self, *, dirty='', compile_action=None):
        with patch.object(maintenance.subprocess, 'check_output', side_effect=['f' * 40 + '\n', dirty, 'f' * 40 + '\n', dirty]), \
                patch.object(maintenance.subprocess, 'run', side_effect=compile_action) as compile_run:
            path = maintenance.controller_for_setup(self.root)
        return path, compile_run

    def test_matching_clean_retained_controller_needs_no_cargo(self):
        source = self.compiled_controller('f' * 40)
        kept = maintenance.retain_controller(self.root, source, 'f' * 40)
        source.unlink()
        path, compile_run = self.select_controller()
        self.assertEqual(path, kept)
        compile_run.assert_not_called()
        self.assertEqual(build_identity.read_build_id(path), 'f' * 40)

    def test_preparation_warms_the_exact_commit_then_setup_only_selects_and_sends(self):
        output = io.StringIO()
        with contextlib.redirect_stderr(output):
            kept, compile_run = self.select_controller(
                compile_action=lambda *args, **kwargs: self.compiled_controller('f' * 40))
        compile_run.assert_called_once()
        (self.root / maintenance.RETAINED_DIRECTORY / 'cargo/release/seeddeskctl').unlink()
        output = io.StringIO()
        with contextlib.redirect_stderr(output):
            selected, compile_run = self.select_controller()
        compile_run.assert_not_called()
        self.assertEqual(selected, kept)
        self.assertEqual(output.getvalue(), 'Taking the setup controller from the matching clean build.\n')
        transfer = io.BytesIO()
        maintenance.send(selected, transfer)
        header, data = transfer.getvalue().split(b'\n', 1)
        self.assertEqual(header, f'{len(data)} {hashlib.sha256(data).hexdigest()}'.encode())
        self.assertEqual(data, kept.read_bytes())

    def test_only_the_persons_choice_lets_the_setup_controller_build_past_a_known_advisory(self):
        # The wrapper reads SEEDDESK_ACCEPT_KNOWN_ADVISORIES; only the explicit
        # option sets it, and an inherited value never reaches the build.
        for accepting, expected in ((False, None), (True, '1')):
            with self.subTest(accepting=accepting), \
                    patch.dict(os.environ, {'SEEDDESK_ACCEPT_KNOWN_ADVISORIES': '1'}), \
                    contextlib.redirect_stderr(io.StringIO()), \
                    patch.object(maintenance.subprocess, 'check_output', side_effect=['f' * 40, ' M x', 'f' * 40, ' M x']), \
                    patch.object(maintenance.subprocess, 'run',
                                 side_effect=lambda *args, **kwargs: self.compiled_controller('f' * 40 + '-dirty')) as build:
                maintenance.controller_for_setup(self.root, accept_known_advisories=accepting)
                self.assertEqual(build.call_args.kwargs['env'].get('SEEDDESK_ACCEPT_KNOWN_ADVISORIES'), expected)
                self.assertNotIn('--accept-known-advisories', build.call_args.args[0])

    def test_a_known_advisory_refusal_keeps_its_status_for_root_setup(self):
        # Root setup names ACCEPT_KNOWN_ADVISORIES=1 for exactly this status
        # (root/scripts/root_setup_account.py); any other failure stays one.
        import dependency_security
        for status in (dependency_security.KNOWN_ADVISORY_STATUS, 101):
            failure = maintenance.subprocess.CalledProcessError(status, ['./scripts/cargo.sh'])
            with self.subTest(status=status), \
                    patch.object(maintenance.os, 'geteuid', return_value=1000), \
                    patch.object(maintenance, 'ensure_account_toolchain'), \
                    patch.object(maintenance, 'controller_for_setup', side_effect=failure), \
                    contextlib.redirect_stdout(io.StringIO()) as output:
                if status == dependency_security.KNOWN_ADVISORY_STATUS:
                    self.assertEqual(maintenance.main(['--root', str(self.root), 'prepare']), status)
                else:
                    with self.assertRaises(maintenance.subprocess.CalledProcessError):
                        maintenance.main(['--root', str(self.root), 'prepare'])
                self.assertEqual(output.getvalue(), '')

    def test_vm_target_preparation_is_reused_by_ordinary_setup(self):
        target = self.root / 'fixture-target'
        with patch.object(maintenance.subprocess, 'check_output', side_effect=['f' * 40, '', 'f' * 40, '']), \
                patch.object(maintenance.subprocess, 'run',
                             side_effect=lambda *args, **kwargs: self.compiled_controller('f' * 40, target)) as compile_run:
            kept = maintenance.controller_for_setup(self.root, target_directory=target)
        self.assertEqual(compile_run.call_args.args[0],
                         ['./scripts/cargo.sh', '--build-id', 'f' * 40, '--target-dir', str(target),
                          *maintenance.CONTROLLER_ARGUMENTS])
        selected, compile_run = self.select_controller()
        self.assertEqual(selected, kept)
        compile_run.assert_not_called()

    def test_source_change_during_preparation_publishes_no_receipt(self):
        for final_head, final_status in (('e' * 40, ''), ('f' * 40, ' M src/lib.rs')):
            with self.subTest(head=final_head, status=final_status), \
                    patch.object(maintenance.subprocess, 'check_output',
                                 side_effect=['f' * 40, '', final_head, final_status]), \
                    patch.object(maintenance.subprocess, 'run',
                                 side_effect=lambda *args, **kwargs: self.compiled_controller('f' * 40)):
                with self.assertRaisesRegex(ValueError, 'checkout changed'):
                    maintenance.controller_for_setup(self.root)
                self.assertFalse((self.root / maintenance.RETAINED_DIRECTORY / maintenance.RETAINED_RECEIPT).exists())

    def test_dirty_source_always_compiles_even_with_a_matching_retained_controller(self):
        source = self.compiled_controller('f' * 40)
        kept = maintenance.retain_controller(self.root, source, 'f' * 40)
        for dirty in (' M scripts/fixture.py\n', '?? new-fixture\n'):
            with self.subTest(dirty=dirty):
                path, compile_run = self.select_controller(dirty=dirty,
                    compile_action=lambda *args, **kwargs: self.compiled_controller('f' * 40 + '-dirty'))
                self.assertEqual(path, source)
                self.assertEqual(compile_run.call_args.args[0],
                    ['./scripts/cargo.sh', '--build-id', 'f' * 40 + '-dirty', '--target-dir',
                     str(self.root / maintenance.RETAINED_DIRECTORY / 'cargo'), *maintenance.CONTROLLER_ARGUMENTS])
        self.assertEqual(build_identity.read_build_id(kept), 'f' * 40)

    def test_missing_mismatched_or_corrupt_retained_controller_compiles(self):
        for change in ('missing', 'features', 'receipt-build', 'binary-build', 'digest', 'invalid-receipt'):
            with self.subTest(change=change):
                source = self.compiled_controller('f' * 40)
                kept = maintenance.retain_controller(self.root, source, 'f' * 40)
                receipt_path = self.root / maintenance.RETAINED_DIRECTORY / maintenance.RETAINED_RECEIPT
                receipt = json.loads(receipt_path.read_bytes())
                if change == 'missing':
                    kept.unlink()
                elif change == 'features':
                    receipt['arguments'].remove('--no-default-features')
                elif change == 'receipt-build':
                    receipt['build_id'] = 'e' * 40
                elif change == 'binary-build':
                    build_identity.stamp_build_id(kept, 'e' * 40)
                    receipt['sha256'] = hashlib.sha256(kept.read_bytes()).hexdigest()
                elif change == 'digest':
                    receipt['sha256'] = '0' * 64
                else:
                    receipt = []
                atomic_file.write_text(receipt_path, json.dumps(receipt))
                path, compile_run = self.select_controller()
                compile_run.assert_called_once()
                self.assertEqual(path, kept)
                self.assertEqual(build_identity.read_build_id(path), 'f' * 40)

    def test_missing_copy_is_repair_work_but_build_revision_is_not_compared(self):
        with patch.object(status.packages, 'main', return_value=0), \
                patch.object(status, 'protected_record', return_value=None), \
                patch.object(status, 'account_selected', return_value=True), \
                patch.object(status, 'maintenance_ready', return_value=False), \
                patch.object(status, 'installed_query', side_effect=AssertionError('no build or helper query')):
            answer = status.status(ROOT, 'install')
        self.assertTrue(answer.due)
        self.assertFalse(answer.package_due)
        self.assertIn('sudo make run-fast', answer.reason)

    def test_ensure_account_toolchain_installs_only_when_pinned_release_is_missing(self):
        import rust_toolchain
        pin = rust_toolchain.Pin('1.100.0', 'minimal', ('clippy', 'rustfmt', 'llvm-tools'))
        with patch.dict(os.environ, {'SEEDDESK_MERGE_TOOLCHAIN_ROOT': '/protected/toolchain'}, clear=False), \
                patch.object(maintenance.subprocess, 'run') as run_cmd:
            maintenance.ensure_account_toolchain(self.root)
        run_cmd.assert_not_called()

        with patch.dict(os.environ, {}, clear=True), \
                patch.object(rust_toolchain, 'read_pin', return_value=pin), \
                patch.object(rust_toolchain, 'trusted_home', return_value=self.root), \
                patch.object(rust_toolchain, 'has_toolchain_store', return_value=True), \
                patch.object(rust_toolchain, 'installed_release', return_value='1.100.0'), \
                patch.object(maintenance.subprocess, 'run') as run_cmd:
            maintenance.ensure_account_toolchain(self.root)
        run_cmd.assert_not_called()

        for has_store, installed in ((False, None), (True, None), (True, '1.99.1')):
            output = io.StringIO()
            with self.subTest(has_store=has_store, installed=installed), \
                    patch.dict(os.environ, {}, clear=True), \
                    patch.object(rust_toolchain, 'read_pin', return_value=pin), \
                    patch.object(rust_toolchain, 'trusted_home', return_value=self.root), \
                    patch.object(rust_toolchain, 'has_toolchain_store', return_value=has_store), \
                    patch.object(rust_toolchain, 'installed_release', return_value=installed), \
                    patch.object(maintenance.subprocess, 'run') as run_cmd, \
                    contextlib.redirect_stderr(output):
                maintenance.ensure_account_toolchain(self.root)
            run_cmd.assert_called_once_with(
                ['./scripts/cargo.sh', 'install-toolchain'],
                cwd=self.root, stdout=output, check=True,
            )
            self.assertIn('1.100.0', output.getvalue())
