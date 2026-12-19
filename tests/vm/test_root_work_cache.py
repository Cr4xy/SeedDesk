"""Deterministic invalidation and recovery for the account's probe cache."""
import contextlib
import io
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import call, patch

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / 'scripts'))
import atomic_file
import root_work_cache as cache
import root_work_status as status
from pool_host_stand_in import fixture_run  # noqa: E402


class RootWorkCacheTests(unittest.TestCase):
    def setUp(self):
        self.temporary = tempfile.TemporaryDirectory()
        self.addCleanup(self.temporary.cleanup)
        self.base = Path(self.temporary.name)
        self.root, self.host, self.home = [self.base / name for name in ('checkout', 'host', 'home')]
        for directory in (self.root / 'scripts', self.root / 'root/spawner', self.root / 'config', self.home):
            directory.mkdir(parents=True)
        self.write(self.host / 'etc/nsswitch.conf', 'passwd: files systemd\ngroup: files systemd\n')
        self.write(self.host / 'proc/self/mountinfo', 'fixture mounts\n')
        self.write(self.root / 'scripts/probe.py', 'original\n')
        self.answer = dict(due=False, package_due=False,
                           policy_due=False, pending=False, selected=True,
                           reason='')

    def write(self, path, value):
        path.parent.mkdir(parents=True, exist_ok=True)
        atomic_file.write_text(path, value)

    def probe(self):
        return cache.Probe(self.root, 'install', host=self.host, home=self.home)

    def prime(self, answer=None):
        probe = self.probe()
        probe.path.unlink(missing_ok=True)
        self.assertIsNone(probe.load())
        probe.save(self.answer if answer is None else answer)
        self.assertEqual(self.probe().load(), self.answer if answer is None else answer)
        return probe

    def test_warm_answer_neither_discovers_sources_nor_queries_package_or_spawner(self):
        self.prime()
        with patch.object(cache, 'dependencies', side_effect=AssertionError('warm input list retained')), \
                patch.object(status.packages, 'main', side_effect=AssertionError('no package query')), \
                patch.object(status, 'installed_query', side_effect=AssertionError('no helper query')):
            self.assertEqual(self.probe().load(), self.answer)

    def test_unfinished_root_setup_keeps_its_reason_in_preflight(self):
        def read_record(path, **_limits):
            if path == Path("/var/lib/seeddesk/root-setup-pending-v1"):
                return b"Maintenance publication failed: fixture disk error\n"
            return None

        with patch.object(status.packages, "main", return_value=0), \
                patch.object(status, "account_selected", return_value=True), \
                patch.object(status, "protected_record", side_effect=read_record) as records:
            answer = status.status(self.root, "install")
        self.assertTrue(answer.due)
        self.assertTrue(answer.policy_due)
        self.assertTrue(answer.selected)
        self.assertIn("The last root setup did not finish", answer.reason)
        self.assertIn("fixture disk error", answer.reason)
        self.assertIn("sudo make run-fast", answer.reason)
        self.assertEqual(
            records.call_args_list[0],
            call(Path("/var/lib/seeddesk/root-setup-pending-v1"), limit=4096),
        )

    def test_an_advisory_pending_setup_names_the_override_wherever_status_stops(self):
        # Root setup records this reason when only a known security advisory
        # stopped it; plain sudo make run-fast would stop at it again, so the
        # account launch names the override even before the maintenance
        # controller was ever published.
        def read_record(path, **_limits):
            if path == Path("/var/lib/seeddesk/root-setup-pending-v1"):
                return b"Maintenance publication failed: a dependency has a known security advisory\n"
            return None

        for packages_due, selected in ((3, True), (0, FileNotFoundError()), (0, True)):
            with self.subTest(packages_due=packages_due, selected=selected), \
                    patch.object(status.packages, "main", return_value=packages_due), \
                    patch.object(status, "account_selected", side_effect=[selected]), \
                    patch.object(status, "protected_record", side_effect=read_record):
                answer = status.status(self.root, "development")
            self.assertTrue(answer.due)
            self.assertIn("The last root setup did not finish. Maintenance publication failed: a dependency has a "
                          "known security advisory. Update to the newest SeedDesk commit, or finish it at your own "
                          "risk with sudo make run-fast ACCEPT_KNOWN_ADVISORIES=1. Logins continue.", answer.reason)
            self.assertNotIn("Run sudo make run-fast", answer.reason)

    def test_pending_or_damaged_root_state_marks_package_due_and_policy_only_skips_package_check(self):
        for raw in (b"pending\n", b"corrupt\n", ValueError("unsafe record")):
            def read_record(path, _raw=raw, **_limits):
                if path == Path("/var/lib/seeddesk/current-root-state-id"):
                    if isinstance(_raw, Exception):
                        raise _raw
                    return _raw
                return None

            with self.subTest(raw=raw), \
                    patch.object(status.packages, "main", return_value=0), \
                    patch.object(status, "account_selected", return_value=True), \
                    patch.object(status, "protected_record", side_effect=read_record):
                answer = status.status(self.root, "install")
            self.assertTrue(answer.due)
            self.assertTrue(answer.package_due)
            self.assertIn("sudo make run-fast", answer.reason)

        valid_id = (b"a" * 64) + b"\n"
        def read_valid(path, **_limits):
            if path == Path("/var/lib/seeddesk/current-root-state-id"):
                return valid_id
            return None

        with patch.object(status.packages, "main", side_effect=AssertionError("policy-only must not check packages")), \
                patch.object(status, "protected_record", side_effect=read_valid), \
                patch.object(status, "account_selected", return_value=True), \
                patch.object(status, "maintenance_ready", return_value=True), \
                patch.object(status, "checkout_recorded", return_value=True), \
                patch.object(status, "hardware_fixes_due", return_value=False), \
                patch.object(status, "spawner_versions", return_value=("same", "same")), \
                patch.object(status, "installed_query", return_value=subprocess.CompletedProcess([], 0, b"", b"")):
            answer = status.status(self.root, "install", policy_only=True)
        self.assertFalse(answer.due)
        self.assertFalse(answer.policy_due)
        with patch.object(status, "status", return_value=status.Status(False, "", selected=True)) as preflight, \
                patch.object(sys, "argv", ["probe", "--json", "--fresh", "--policy-only", "--root", str(self.root)]), \
                contextlib.redirect_stdout(io.StringIO()) as output:
            self.assertEqual(status.main(), 0)
        preflight.assert_called_once_with(self.root, "install", policy_only=True)
        self.assertFalse(json.loads(output.getvalue())["due"])

    def test_due_package_does_not_hide_the_unfinished_step(self):
        with patch.object(status.packages, "main", return_value=3), \
                patch.object(status, "protected_record", return_value=b"Maintenance publication failed: fixture disk error\n"):
            answer = status.status(self.root,"install")
        self.assertTrue(answer.due)
        self.assertTrue(answer.package_due)
        self.assertIn("fixture disk error",answer.reason)
        self.assertIn("sudo make run-fast",answer.reason)

    def test_each_real_input_invalidates_and_a_fresh_answer_can_clear_due(self):
        paths = (
            'var/lib/dpkg/status', 'var/lib/dpkg/updates/0001',
            'var/lib/dpkg/info/seeddesk-host-development:fixture.list',
            'var/lib/apt/extended_states',
            'var/lib/pacman/local/seeddesk-host-install-1/desc',
            'usr/lib/seeddesk/spawner/seeddesk-spawner',
            'usr/lib/seeddesk/privileged-census.so',
            'usr/lib/seeddesk/spawner/protocol-v1', 'run/seeddesk/running-v1',
            'var/lib/seeddesk/broker-launch-mode-v1',
            f'var/lib/seeddesk/accounts/{os.getuid()}',
            'var/lib/seeddesk/maintenance/seeddeskctl',
            'var/lib/seeddesk/root-setup-pending-v1',
            'var/lib/seeddesk/current-root-state-id',
            'var/lib/seeddesk/pam/host-policy-v1', 'var/lib/seeddesk/pam/seeddesk-unlock',
            'var/lib/seeddesk/pam/seeddesk-unlock-fingerprint',
            'var/lib/seeddesk/pam/seeddesk-unlock-security-key',
            'usr/lib/seeddesk/unlock/fingerprint-service',
            'usr/lib/seeddesk/unlock/security-key-service',
            'etc/pam.d/common-auth', 'usr/lib/pam.d/vendor-auth', 'etc/passwd',
        )
        for name in paths:
            with self.subTest(name=name):
                path = self.host / name
                self.write(path, 'old\n')
                due = {**self.answer, 'due': True, 'package_due': True}
                self.prime(due)
                self.write(path, 'new\n')
                self.assertIsNone(self.probe().load())
                self.prime()
        for path in (self.root / 'scripts/probe.py', self.root / 'root/spawner/new.rs',
                     self.root / 'config/new-policy', self.home / '.ecryptfs/auto-mount'):
            with self.subTest(path=path):
                self.prime()
                self.write(path, 'changed\n')
                self.assertIsNone(self.probe().load())


    def test_checkout_head_and_ownership_permissions_replacement_and_deletion_invalidate(self):
        git = self.root / '.git'
        self.write(git / 'HEAD', 'ref: refs/heads/main\n')
        self.write(git / 'refs/heads/main', 'a' * 40)
        for mutate in (
            lambda: self.write(git / 'refs/heads/main', 'b' * 40),
            lambda: self.home.chmod(0o500),
            lambda: (self.root / 'scripts/probe.py').chmod(0o700),
            lambda: os.replace(self.root / 'scripts/replacement.py', self.root / 'scripts/probe.py'),
            lambda: (self.root / 'scripts/probe.py').unlink(),
        ):
            self.write(self.root / 'scripts/replacement.py', 'replacement\n')
            self.prime()
            mutate()
            self.assertIsNone(self.probe().load())
        self.home.chmod(0o700)

    def test_symlink_target_policy_writes_and_new_policy_files_invalidate(self):
        outside = self.host / 'policy-target'
        self.write(outside, 'original\n')
        link = self.host / 'etc/pam.d/common-auth'
        link.parent.mkdir(parents=True, exist_ok=True)
        link.symlink_to(outside)
        self.prime()
        self.write(outside, 'changed\n')
        self.assertIsNone(self.probe().load())
        self.prime()
        self.write(self.host / 'etc/pam.d/seeddesk-unlock', 'override\n')
        self.assertIsNone(self.probe().load())

    def test_directory_access_acl_changes_and_nested_source_links_do_not_leave_stale_answers(self):
        self.prime()
        original = cache.os.getxattr
        def changed(path, name):
            return b'changed access' if Path(path) == self.home else original(path, name)
        with patch.object(cache.os, 'getxattr', side_effect=changed):
            self.assertIsNone(self.probe().load())
        outside = self.base / 'outside'
        outside.mkdir()
        (self.root / 'root/nested').symlink_to(outside, target_is_directory=True)
        probe = self.probe()
        self.assertIsNone(probe.load())
        probe.path.unlink(missing_ok=True)
        probe.save(self.answer)
        self.assertFalse(probe.path.exists())

    def test_mount_change_and_process_death_or_reuse_invalidate_but_cpu_counters_do_not(self):
        self.write(self.host / 'run/seeddesk/running-v1', '1\n' + 'a' * 64 + '\n42\n999\n/user.slice/session-1.scope\n')
        process = self.host / 'proc/42/stat'
        self.write(process, '42 (component with spaces) ' + ' '.join(['0'] * 19 + ['999']))
        self.prime()
        self.write(process, '42 (component with spaces) ' + ' '.join(['7'] * 19 + ['999']))
        self.assertEqual(self.probe().load(), self.answer)
        self.write(process, '42 (reused) ' + ' '.join(['7'] * 19 + ['1000']))
        self.assertIsNone(self.probe().load())
        self.prime()
        process.unlink()
        self.assertIsNone(self.probe().load())
        self.prime()
        self.write(self.host / 'proc/self/mountinfo', 'new mount\n')
        self.assertIsNone(self.probe().load())

    def test_errors_refused_policy_pending_capability_remote_nss_and_input_races_are_not_cached(self):
        for flag in ('error', 'policy_due', 'pending'):
            probe = self.probe()
            self.assertIsNone(probe.load())
            probe.save({**self.answer, flag: True})
            self.assertFalse(probe.path.exists())
        probe = self.probe()
        self.assertIsNone(probe.load())
        self.write(self.root / 'scripts/probe.py', 'during the check\n')
        probe.save(self.answer)
        self.assertFalse(probe.path.exists())
        self.prime()
        self.write(self.host / 'etc/nsswitch.conf', 'passwd: files sss\ngroup: files sss\n')
        self.assertIsNone(self.probe().load())

    def test_cache_failure_retries_the_original_check_and_never_refuses_a_login(self):
        probe = self.prime()
        for document in ('damaged', '{}', '[]', json.dumps({'schema': 999})):
            atomic_file.write_text(probe.path, document)
            self.assertIsNone(self.probe().load())
        probe = self.probe()
        self.assertIsNone(probe.load())
        with patch.object(cache.os, 'replace', side_effect=PermissionError('fixture cache unwritable')):
            probe.save(self.answer)
        with patch.object(cache, 'snapshot', side_effect=PermissionError('fixture input unreadable')):
            self.assertIsNone(self.probe().load())
        with patch.object(status, 'status', return_value=status.Status(False, '', selected=True)), \
                patch.object(sys, 'argv', ['probe', '--json']), contextlib.redirect_stdout(io.StringIO()) as output:
            self.assertEqual(status.main(), 0)
        self.assertFalse(json.loads(output.getvalue())['due'])

    def test_errors_explain_the_repair_and_avoid_python_exception_text(self):
        for error in (OSError(2, 'fixture raw path'), subprocess.TimeoutExpired(['fixture argv'], 5),
                      ValueError('The launch record could not be verified.')):
            with patch.object(status, 'status', side_effect=error), \
                    patch.object(sys, 'argv', ['probe', '--json']), contextlib.redirect_stdout(io.StringIO()) as output:
                self.assertEqual(status.main(), 1)
            answer = json.loads(output.getvalue())
            self.assertTrue(answer['error'])
            self.assertIn('sudo make run-fast', answer['reason'])
            self.assertNotIn('Logins continue', answer['reason'])
            self.assertNotIn('fixture raw path', answer['reason'])
            self.assertNotIn('fixture argv', answer['reason'])

    def test_repair_errors_name_one_sudo_command_and_have_no_double_period(self):
        reason = status.error_reason(ValueError("SeedDesk's launch record is unsafe; run " + status.REPAIR + "."))
        self.assertEqual(reason.count(status.REPAIR), 1)
        self.assertNotIn("..", reason)

    def test_custom_pam_include_paths_keep_the_original_check(self):
        for policy in ('auth include /outside/common-auth', 'auth include [../other/policy]',
                       'auth include subdir/policy'):
            self.write(self.host / 'usr/lib/seeddesk/unlock/default-service', policy)
            probe = self.probe()
            self.assertIsNone(probe.load())
            probe.save(self.answer)
            self.assertFalse(probe.path.exists())
        self.write(self.host / 'usr/lib/seeddesk/unlock/default-service', 'auth include common-auth')
        self.write(self.host / 'etc/pam.d/login', 'auth required pam_env.so envfile=/etc/default/locale')
        self.prime()  # module arguments do not redirect the policy fingerprint
        self.write(self.host / 'etc/pam.d/seeddesk-unlock', 'administrator override')
        self.prime()
        # A device service nobody overrode is still published from its template.
        self.write(self.host / 'usr/lib/seeddesk/unlock/fingerprint-service', 'auth include /outside/fingerprint')
        probe = self.probe()
        self.assertIsNone(probe.load())
        probe.path.unlink(missing_ok=True)
        probe.save(self.answer)
        self.assertFalse(probe.path.exists())
        self.write(self.host / 'etc/pam.d/seeddesk-unlock-fingerprint', 'administrator override')
        self.prime()


    def test_documented_setup_has_no_superseded_installation_question(self):
        import re
        paths = [ROOT / 'docs/agents/reference/PRIVILEGED_SERVICE.md', ROOT / 'docs/agents/reference/PRIVILEGED_SUSPEND.md',
                 *sorted((ROOT / 'docs/agents/reference').glob('ROOTLESS_*.md')),
                 ROOT / 'docs/agents/reference/MUTATOR_GATE_RELIABILITY.md', ROOT / 'docs/agents/reference/INSTALL_FOOTPRINT.md',
                 ROOT / 'root/package/maintainers/postinst', ROOT / 'scripts/host_console_login.py',
                 ROOT / 'scripts/host_dependency_packages.py']
        for path in paths:
            with self.subTest(path=path):
                self.assertIsNone(re.search(r'answer(?:ed|ing)?\s+\*{0,2}Y\b|and Y before|one Y\s+answer', path.read_text()))
        readme = (ROOT / 'docs/agents/reference/OVERVIEW.md').read_text()
        self.assertIn('normally run `make run-fast`'.lower(), readme.lower())
        self.assertIn('A launch record that does not select account mode is refused', readme)
        self.assertIn('Root work due never refuses that login', readme)

    def test_plain_terminal_checks_do_not_use_json_cache(self):
        self.assertIsNone(cache.from_arguments(['--root', str(self.root)], self.root))
        for arguments in (['--json', '--tier', 'unknown'], ['--json', '--root'], ['--json', '--help']):
            self.assertIsNone(cache.from_arguments(arguments, self.root))

    def test_fresh_json_checks_bypass_cache_and_run_the_preflight(self):
        with patch.object(cache, 'Probe', side_effect=AssertionError('fresh check must bypass cache')):
            self.assertIsNone(cache.from_arguments(['--json', '--fresh', '--root', str(self.root)], self.root))
        with patch.object(status, 'status', return_value=status.Status(False, '', selected=True)) as preflight, \
                patch.object(sys, 'argv', ['probe', '--json', '--fresh', '--root', str(self.root)]), \
                contextlib.redirect_stdout(io.StringIO()) as output:
            self.assertEqual(status.main(), 0)
        preflight.assert_called_once_with(self.root, 'install')
        self.assertTrue(json.loads(output.getvalue())['selected'])

    def test_terminal_launch_uses_fresh_json_for_both_account_and_sudo_checks(self):
        source = (ROOT / 'scripts/run.sh').read_text()
        function = source[source.index('root_work_status() {'):source.index('status_value() {')]
        program = 'set -eu\nas_user() { printf "%s\\n" "$@" >&2; printf \'{"due":false}\\n\'; }\n'
        program += function + '\nroot_work_status\n'
        for sudo in ('no', 'yes'):
            with self.subTest(sudo=sudo):
                result = subprocess.run(['/bin/sh', '-c', program], env={
                    'ROOT':str(self.root),
                    'REQUIREMENTS_TIER':'install', 'SUDO_STEP':sudo},
                    capture_output=True, text=True, check=True)
                self.assertIn('--json', result.stderr.splitlines())
                self.assertIn('--fresh', result.stderr.splitlines())

    def test_help_describes_account_launches_and_explicit_setup(self):
        result = fixture_run(['make', 'help'], cwd=ROOT, capture_output=True, text=True, check=True)
        self.assertIn('make run         Validate, install and start as the account (the default)', result.stdout)
        self.assertIn('sudo make run-fast / sudo make run  Perform root work', result.stdout)

    def test_account_hardware_fixes_missing_dir_is_empty_but_read_errors_fail_closed(self):
        from types import SimpleNamespace
        account = SimpleNamespace(pw_dir=str(self.home))
        fixes_dir = self.home / status.HARDWARE_FIXES
        with patch.object(status.pwd, 'getpwuid', return_value=account):
            # Missing optional hardware-fixes directory is legitimately empty.
            self.assertEqual(status.account_hardware_fixes(), [])

            # A non-directory at hardware-fixes must fail closed, not return [].
            self.write(fixes_dir, 'not a directory\n')
            with self.assertRaises(NotADirectoryError):
                status.account_hardware_fixes()
            fixes_dir.unlink()

            # An unreadable hardware-fixes directory must fail closed, not return [].
            fixes_dir.mkdir(parents=True)
            self.addCleanup(lambda: fixes_dir.chmod(0o700) if fixes_dir.exists() else None)
            fixes_dir.chmod(0o000)
            with self.assertRaises(PermissionError):
                status.account_hardware_fixes()
            fixes_dir.chmod(0o700)

            # An unreadable fix file must fail closed instead of returning a truncated list.
            good = fixes_dir / 'a-good.json'
            denied = fixes_dir / 'b-denied.json'
            self.write(good, '{"version": 1}\n')
            self.write(denied, '{"version": 1}\n')
            self.addCleanup(lambda: denied.chmod(0o600) if denied.exists() else None)
            denied.chmod(0o000)
            with self.assertRaises(PermissionError):
                status.account_hardware_fixes()
            with self.assertRaises(PermissionError):
                status.hardware_fixes_due()
            with patch.object(status.packages, 'main', return_value=0), \
                    patch.object(status, 'protected_record', return_value=None), \
                    patch.object(status, 'account_selected', return_value=True), \
                    patch.object(status, 'maintenance_ready', return_value=True), \
                    patch.object(status, 'checkout_recorded', return_value=True), \
                    patch.object(status, 'installed_query', return_value=SimpleNamespace(returncode=0, stdout=b'', stderr=b'')), \
                    patch.object(sys, 'argv', ['probe', '--json', '--fresh', '--root', str(self.root)]), \
                    contextlib.redirect_stdout(io.StringIO()) as output:
                self.assertEqual(status.main(), 1)
            answer = json.loads(output.getvalue())
            self.assertTrue(answer['error'])
            self.assertTrue(answer['due'])
            denied.chmod(0o600)
            self.assertEqual([name for name, _ in status.account_hardware_fixes()], ['a-good', 'b-denied'])

            # A broken symlink with a valid fix filename must also fail closed.
            broken = fixes_dir / 'c-broken.json'
            broken.symlink_to(self.home / 'nonexistent-fix.json')
            with self.assertRaises(FileNotFoundError):
                status.account_hardware_fixes()
