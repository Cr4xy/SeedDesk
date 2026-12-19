from contextlib import contextmanager, redirect_stdout
import errno
import io
import json
import os
from pathlib import Path
import shlex
import subprocess
import sys
import tarfile
from types import SimpleNamespace
import unittest
from unittest.mock import Mock, call, patch

import atomic_file
import develop_guest
import development_jobs
import development_runner
import development_startup_observer as startup_observer
import execution
import fresh_install
import guest_profiles
import inspect_guest
from fixture_support import (
    FreshInstallTestCase,
    admitted_sds,
    capture_parsed_args,
    make_git_repo,
    make_guest,
    make_kept_run,
    make_sds_cache_parts,
    write_json,
    write_stubs,
    write_tree,
)


def row(cpu=0, read=0, write=0, pid=42, birth=123):
    return {"pid": pid, "start_ticks": birth, "cpu_ticks": cpu, "read_bytes": read, "write_bytes": write}


class DevelopmentInspectionTests(unittest.TestCase):
    def test_development_log_recovery_carries_no_native_gate_verdict(self):
        guest = Mock()
        with patch.object(develop_guest, 'collect') as collect:
            evidence = inspect_guest.development_evidence(guest,
                {'mode': 'develop', 'verdict': 'running', 'native_gate_passed': True})
            collect.assert_called_once_with(guest)
        self.assertEqual(evidence, {'evidence_archive': 'development-evidence.tar.gz', 'native_gate_passed': False})
        with patch.object(develop_guest, 'collect') as collect:
            self.assertEqual(inspect_guest.development_evidence(guest, {'mode': 'run'}), {})
            collect.assert_not_called()


class DevelopmentProgressTests(FreshInstallTestCase):
    def test_native_check_command_and_result_survive_startup_observer_failure(self):
        real_spawn, real_write = subprocess.Popen, atomic_file.write_text
        root = write_stubs(self.temp_dir(), {
            'make': '#!' + sys.executable + '\n'
                    'import os, sys\n'
                    'assert sys.argv[1:] == ["check"]\n'
                    'print("native check output")\n'
                    'raise SystemExit(int(os.environ["FIXTURE_CHECK_STATUS"]))\n',
        })
        for status in (0, 7):
            for failure in ('none', 'spawn', 'exit'):
                with self.subTest(status=status, observer=failure):
                    records, calls = root / f'{status}-{failure}', []

                    def spawn(command, **kwargs):
                        calls.append(command)
                        if command == ['make', 'check']:
                            return real_spawn(command, **kwargs)
                        self.assertIn('development_startup_observer.py', command[2])
                        self.assertEqual(command[-2:], ['--job', 'vm-full-shutdown'])
                        if failure == 'spawn':
                            raise OSError('fixture observer cannot start')
                        return real_spawn([sys.executable, '-c', 'raise SystemExit(9)'], **kwargs)

                    def write(path, text):
                        if path.name.startswith('startup-'):
                            raise OSError('fixture diagnostic storage unavailable')
                        return real_write(path, text)

                    output = SimpleNamespace(buffer=io.BytesIO(), flush=lambda: None)
                    with patch.dict(os.environ, PATH=str(root) + os.pathsep + os.environ['PATH'],
                                    FIXTURE_CHECK_STATUS=str(status)), \
                            patch.object(development_runner.subprocess, 'Popen', side_effect=spawn), \
                            patch.object(development_runner.atomic_file, 'write_text', side_effect=write), \
                            redirect_stdout(output):
                        result = development_runner.observe(['make', 'check'], records, 1800,
                            startup_diagnostics=failure != 'none', startup_job='vm-full-shutdown')
                    self.assertEqual(result, status)
                    self.assertEqual(calls[0], ['make', 'check'])
                    self.assertEqual(len(calls), 1 if failure == 'none' else 2)
                    self.assertEqual(output.buffer.getvalue(), b'native check output\n')
                    evidence = json.loads((records / 'result.json').read_text())
                    self.assertEqual((evidence['command'], evidence['exit_status']), (['make', 'check'], status))

    def test_observer_heartbeat_does_not_keep_silent_wait_alive(self):
        directory = self.temp_dir()
        process = Mock(pid=42)
        process.poll.return_value = None
        self.patch_object(development_runner.subprocess, 'Popen', return_value=process)
        self.patch_object(development_runner, 'inherited_descriptors', return_value=())
        self.patch_object(development_runner, 'process_sample', return_value=[row()])
        self.patch_object(development_runner.select, 'select', return_value=([], [], []))
        self.patch_object(development_runner.time, 'monotonic', side_effect=[0, 0, 1800, 1800])
        self.patch_object(development_runner, 'stop_group')
        observer = self.patch_object(development_runner, 'NestedDiagnostics')
        observer.return_value.publish.side_effect = lambda: print('observer heartbeat')
        with redirect_stdout(io.StringIO()) as output:
            status = development_runner.observe(['waiting'], directory, 1800, nested_vm_diagnostics=True)
        self.assertEqual(status, 124)
        self.assertEqual(output.getvalue(), 'observer heartbeat\n')
        self.assertEqual((directory / 'output.log').read_bytes(), b'')
        self.assertEqual(json.loads((directory / 'stall.json').read_text())['reason'],
                         'No output or owned-process CPU/I/O progress for 1800 seconds.')

    def test_memory_ceiling_observation_is_scoped_bounded_and_crosses_pipe_chunks(self):
        observation = development_runner.MemoryCeilingObservation()
        observation.observe(b'reached its memory ceiling of 2 GiB\n')
        observation.observe(b'kernel ended a different old command\n')
        self.assertFalse(observation.reached)
        observation.observe(b'x' * 65536)
        self.assertLessEqual(len(observation.tail), 2048)
        observation.observe(b'\nTest fixture reached its memory ceiling of 2048 MiB, and the kernel en')
        observation.observe(b'ded it with all of them\n')
        self.assertTrue(observation.reached)
        self.assertFalse(development_runner.MemoryCeilingObservation().reached)

    def test_memory_ceiling_fact_preserves_the_observed_command_and_status(self):
        records = self.temp_dir()
        command = [sys.executable, '-c',
            'print("fixture reached its memory ceiling of 2 GiB, and the kernel ended it"); raise SystemExit(7)']
        output = SimpleNamespace(buffer=io.BytesIO(), flush=lambda: None)
        with redirect_stdout(output):
            self.assertEqual(development_runner.observe(command, records, 1800), 7)
        evidence = json.loads((records / 'result.json').read_text())
        self.assertEqual((evidence['command'], evidence['exit_status']), (command, 7))
        self.assertTrue(evidence['memory_ceiling_reached'])
        self.assertEqual(output.buffer.getvalue(), (records / 'output.log').read_bytes())

    def test_long_cpu_or_io_work_has_no_overall_deadline(self):
        progress = development_runner.Progress(0)
        progress.observe(0, [row()])
        for moment in (1000, 2000, 100000, 10000000):
            progress.observe(moment, [row(cpu=moment)])
            self.assertFalse(progress.stalled(moment, 1800))
        self.assertTrue(progress.stalled(10001800, 1800))
        progress.observe(10001800, [row(cpu=10000000, write=1)])
        self.assertFalse(progress.stalled(10001800, 1800))

    def test_unchanged_waiting_processes_do_not_prove_progress(self):
        progress = development_runner.Progress(0)
        progress.observe(0, [row(cpu=5)])
        self.assertFalse(progress.observe(100, [row(cpu=5)]))
        self.assertTrue(progress.stalled(1800, 1800))
        progress.observe(1801, [row(cpu=5)], output=True)
        self.assertFalse(progress.stalled(1801, 1800))

    def test_pid_reuse_and_exited_children_do_not_lose_progress(self):
        progress = development_runner.Progress(0)
        progress.observe(0, [row(cpu=100)])
        self.assertTrue(progress.observe(100, [row(cpu=1, birth=456)]))
        self.assertFalse(progress.observe(200, []))
        self.assertEqual(progress.last_progress, 100)

    def test_observed_child_keeps_inherited_descriptor_and_exit_status(self):
        root = write_tree(self.temp_dir(), {"payload": "inherited receipt"})
        with (root / "payload").open() as source:
            command = [sys.executable, "-B", str(Path(development_runner.__file__)),
                "--records", str(root / "records"), "--startup-diagnostics", "--", sys.executable, "-c",
                f"import os; print(os.read({source.fileno()}, 100).decode()); raise SystemExit(7)"]
            result = subprocess.run(command, pass_fds=(source.fileno(),), capture_output=True, text=True)
        self.assertEqual(result.returncode, 7, result.stderr)
        self.assertEqual(result.stdout.strip(), "inherited receipt")
        evidence = json.loads((root / "records/result.json").read_text())
        self.assertEqual(evidence["exit_status"], 7)
        self.assertIsNone(evidence["overall_time_limit"])
        self.assertEqual((root / "records/output.log").read_text().strip(), "inherited receipt")
        observer = json.loads((root / 'records/startup-observer-result.json').read_text())
        self.assertTrue(observer['observations_only'])
        self.assertFalse(observer['native_gate_passed'])


class NestedDiagnosticsTests(FreshInstallTestCase):
    def test_live_serial_bounds_regular_files_recent_activity_and_deduplicates(self):
        root = self.temp_dir()
        artifacts, records = root / 'tests/vm/artifacts', root / 'records'
        records.mkdir()
        since = 1000000000
        body = ('old prefix\n' * 5000 +
                '\x1b[31m[ SKIP ] Ordering cycle found, skipping Validate the upgraded SeedDesk guest before sealing\x1b[0m\n' +
                'Traceback (most recent call last):\n  authored stack frame\n' +
                'FileNotFoundError: missing fixture evidence\n' +
                ''.join(f'failed later {number}\n' for number in range(8)))
        for index in range(5):
            path = artifacts / f'cache-build-{index}' / 'serial.log'
            write_tree(artifacts, {f'cache-build-{index}/serial.log': body})
            os.utime(path, ns=(since + index, since + index))
        (artifacts / 'cache-build-link').symlink_to(artifacts / 'cache-build-4', target_is_directory=True)
        (artifacts / 'cache-build-file-link').mkdir()
        (artifacts / 'cache-build-file-link/serial.log').symlink_to(artifacts / 'cache-build-4/serial.log')
        old = artifacts / 'cache-build-old/serial.log'
        write_tree(artifacts, {'cache-build-old/serial.log': 'historical error'})
        os.utime(old, ns=(since - 1, since - 1))
        tails, truncated = development_runner.serial_tails(root, since)
        self.assertFalse(truncated)
        self.assertEqual([tail['path'] for tail in tails],
                         [f'tests/vm/artifacts/cache-build-{index}/serial.log' for index in (4, 3, 2)])
        self.assertTrue(all(tail['truncated'] for tail in tails))
        self.assertTrue(all(len(tail['tail'].encode()) == development_runner.SERIAL_TAIL_BYTES for tail in tails))
        with patch.object(development_runner.os, 'geteuid', return_value=os.geteuid() + 1):
            self.assertEqual(development_runner.serial_tails(root, since), ([], False))
        diagnostic = development_runner.NestedDiagnostics(root, records,
            reader=lambda root: 'published builder observation, not lock ownership', since_ns=since)
        with redirect_stdout(io.StringIO()) as output:
            diagnostic.publish()
            first = output.getvalue()
            diagnostic.publish()
        self.assertEqual(output.getvalue(), first)
        self.assertEqual(first.count('Ordering cycle found'), 3)
        self.assertEqual(first.count('FileNotFoundError: missing fixture evidence'), 3)
        self.assertEqual(first.count('Nested VM serial diagnostic'), 15)
        self.assertNotIn('\x1b', first)
        samples = [json.loads(line) for line in (records / 'nested-vm.jsonl').read_text().splitlines()]
        self.assertEqual(len(samples[0]['serial_tails']), 3)
        self.assertEqual(samples[1]['serial_tails'], [])
        self.assertEqual(samples[1]['serial_coverage'], 'observed')

    def test_missing_and_truncated_artifact_coverage_are_explicit(self):
        root = self.temp_dir()
        records = root / 'records'
        records.mkdir()
        diagnostic = development_runner.NestedDiagnostics(root, records, reader=lambda root: None)
        with redirect_stdout(io.StringIO()):
            diagnostic.publish()
        sample = json.loads((records / 'nested-vm.jsonl').read_text())
        self.assertIsNone(sample['builder_status'])
        self.assertEqual(sample['serial_coverage'], 'no readable builder serial modified during this command')
        artifacts = root / 'tests/vm/artifacts'
        artifacts.mkdir(parents=True)
        for index in range(development_runner.ARTIFACT_SCAN_LIMIT + 1):
            (artifacts / str(index)).mkdir()
        self.assertEqual(development_runner.serial_tails(root, 0), ([], True))


class StartupObserverTests(FreshInstallTestCase):
    def test_job_selection_contacts_only_owned_exact_job_guests(self):
        proc = write_tree(self.temp_dir(), {
            '41/environ': b'SEEDDESK_JOB_ID=vm-full-shutdown\0SECRET=not retained\0',
            '42/environ': b'SEEDDESK_JOB_ID=vm-full-session-chain\0',
            '43/environ': b'PREFIX_SEEDDESK_JOB_ID=vm-full-shutdown\0',
            '44/environ': b'SEEDDESK_JOB_ID=vm-full-shutdown\0',
        })
        guests = [dict(pid=pid, start_ticks=pid) for pid in (41, 42, 43, 44, 45)]
        owned = {41, 42, 43, 45}
        self.assertEqual(startup_observer.selected_guests(guests, owned, 'vm-full-shutdown', proc), [guests[0]])
        self.assertEqual(startup_observer.selected_guests(guests, owned, None, proc),
                         [guests[index] for index in (0, 1, 2, 4)])

    def test_observer_contact_requires_owned_qemu_and_established_host_identity(self):
        root = self.temp_dir()
        proc, work = root / 'proc', root / 'tests/vm/artifacts/full-own'
        words = ['qemu-system-x86_64', '-netdev', 'user,id=net0,hostfwd=tcp:127.0.0.1:22000-:22',
            '-smp', '2', '-m', '3072', '-virtfs',
            f'local,path={work}/staged,mount_tag=seeddesk-artifacts,security_model=none,readonly=on']
        write_tree(proc, {'42/cmdline': ('\0'.join(words) + '\0').encode()})
        path = proc / '42'
        (path / 'exe').symlink_to('/usr/bin/qemu-system-x86_64')
        rows = {41: dict(ppid=1), 42: dict(pid=42, ppid=41, start_ticks=123), 99: dict(pid=99, ppid=1, start_ticks=456)}
        self.assertEqual(startup_observer.descendants(rows, 41), {41, 42})
        facts = startup_observer.qemu_facts(42, rows[42], proc)
        self.assertEqual(facts['work'], str(work))
        self.assertEqual((facts['port'], facts['vcpus'], facts['memory_mib']), (22000, 2, 3072))
        with self.assertRaises(ValueError):
            startup_observer.ssh_command(root, facts, 'print("observation")')
        write_tree(root, {
            'tests/vm/cache/harness_ed25519': 'fixture key is never logged',
            'tests/vm/artifacts/full-own/known_hosts': 'established host identity',
        })
        command = startup_observer.ssh_command(root, facts, 'print("observation")')
        for expected in ('StrictHostKeyChecking=yes', 'IdentityAgent=none', 'HostKeyAlias=seeddesk-vm-guest', 'seedtest@127.0.0.1'):
            self.assertIn(expected, command)
        self.assertTrue(command[-1].startswith('sudo -n python3 -u -B -c '))
        key = root / 'tests/vm/cache/harness_ed25519'
        key.unlink()
        key.symlink_to(work / 'known_hosts')
        with self.assertRaises(ValueError):
            startup_observer.ssh_command(root, facts, '')
        with self.assertRaises(ValueError):
            startup_observer.ssh_command(root, dict(facts, work=str(root / 'foreign')), '')
        (path / 'exe').unlink()
        (path / 'exe').symlink_to('/usr/bin/foreign-qemu')
        self.assertIsNone(startup_observer.qemu_facts(42, rows[42], proc))

    def test_broker_copier_evidence_is_bounded_and_missing_stack_is_explicit(self):
        root = write_tree(self.temp_dir(), {'seeddesk': 'fixture executable, never run'})
        executable = root / 'seeddesk'
        rows = {42: dict(pid=42, ppid=1, state='S', start_ticks=100, cpu_ticks=2),
                43: dict(pid=43, ppid=42, state='D', start_ticks=101, cpu_ticks=1),
                99: dict(pid=99, ppid=1, state='S', start_ticks=1, cpu_ticks=999)}
        for pid in rows:
            files = {'io': 'read_bytes: 1048576\nwrite_bytes: 65536\n', 'cgroup': '0::/fixture', 'schedstat': '2 5000000 3'}
            for tid in range(pid, pid + 3):
                for field, value in (('comm', 'copier'), ('stat', 'bounded stat'), ('wchan', 'io_schedule'), ('syscall', 'read')):
                    files[f'task/{tid}/{field}'] = value
            path = write_tree(root / str(pid), files)
            (path / 'exe').symlink_to(executable if pid == 42 else '/usr/bin/dd')
        with patch.object(startup_observer, 'THREAD_LIMIT', 2), \
                patch.object(startup_observer, 'probe', return_value={'stdout': 'exact build section'}) as probe:
            identities = {}
            values, truncated = startup_observer.guest_processes(rows, identities, root)
            startup_observer.guest_processes(rows, identities, root)
        self.assertFalse(truncated)
        self.assertEqual([value['pid'] for value in values], [42, 43])
        self.assertEqual(values[1]['state'], 'D')
        self.assertIn('1048576', values[1]['io'])
        self.assertTrue(all(value['threads_truncated'] for value in values))
        self.assertEqual(values[1]['threads'][0]['wchan'], 'io_schedule')
        self.assertIn('unavailable', values[1]['threads'][0]['stack'])
        probe.assert_called_once_with(['readelf', '-p', '.seeddesk_build_id', str(root / '42/exe')])

    def test_observer_cleanup_closes_remote_stdin_and_reaps_a_broken_transport(self):
        process = Mock()
        process.wait.side_effect = [subprocess.TimeoutExpired('ssh', 3), subprocess.TimeoutExpired('ssh', 2), 0]
        startup_observer.close(process)
        self.assertEqual(process.mock_calls, [call.stdin.close(), call.wait(timeout=3),
            call.terminate(), call.wait(timeout=2), call.kill(), call.wait()])


class DevelopCommandTests(FreshInstallTestCase):
    @contextmanager
    def patch_dev_jobs(self, popen_kwargs, descriptors=()):
        with patch.object(development_jobs.subprocess, 'Popen', **popen_kwargs) as spawn, \
                patch.object(development_jobs, 'inherited_descriptors', return_value=descriptors), \
                patch.object(development_jobs, 'stop_group') as stop:
            yield spawn, stop

    def overlay_pair(self, files=('guest.qcow2', 'guest.qcow2.vars.fd')):
        root = self.temp_dir()
        source, target = root / 'source', root / 'target'
        source.mkdir()
        target.mkdir()
        write_tree(source, {name: name for name in files})
        return source, target

    def test_cohort_validates_every_job_before_admission_and_never_marks_acceptance(self):
        jobs = ['vm-full-shutdown', 'vm-full-media-reload']
        options = [value for job in jobs for value in ('--diagnostic-job', job)]
        with admitted_sds() as (invoke, _):
            self.assertEqual(fresh_install.main(['--distro', 'arch', 'develop', *options]), 0)
            words = shlex.split(invoke.call_args.args[1])
            self.assertEqual([words[i + 1] for i, word in enumerate(words[:-1]) if word == '--diagnostic-job'], jobs)
        for bad in ('not-a-job', jobs[0]):
            with self.subTest(bad=bad):
                self.assertMainRefusedAdhoc(['--distro', 'arch', 'develop', *options, '--diagnostic-job', bad])
        arguments = SimpleNamespace(diagnostic_job=jobs, discovery=False, stall_seconds=1800)
        guest = Mock()
        with patch.object(develop_guest, 'monitored') as monitored:
            self.assertIs(develop_guest.validation(guest, arguments, lambda label, action: action()), False)
        monitored.assert_called_once_with(guest, arguments, 'gate-info', ['make', 'gate-info'])
        words = shlex.split(guest.run.call_args.args[1])
        self.assertEqual(words[-2:], jobs)
        self.assertIn('tools/fresh-install/development_jobs.py', words)
        self.assertIsNone(guest.run.call_args.kwargs['timeout'])
        self.assertEqual(develop_guest.diagnostic_summary(arguments),
            {'diagnostic': True, 'diagnostic_job': None, 'diagnostic_jobs': jobs, 'native_gate_passed': False})

    @staticmethod
    def record_step(steps):
        def step(name, action):
            steps.append(name)
            action()
        return step

    def test_cohort_starts_independent_original_commands_before_waiting_and_reaps_all(self):
        records = self.temp_dir()
        jobs = ['vm-full-shutdown', 'vm-full-media-reload']
        children = [Mock(pid=42, returncode=7), Mock(pid=43, returncode=0)]
        with self.patch_dev_jobs({'side_effect': children}, descriptors=(8, 9)) as (spawn, stop):
            for child in children:
                def wait(child=child):
                    self.assertEqual(spawn.call_count, 2)
                    return child.returncode
                child.wait.side_effect = wait
            status = development_jobs.run(jobs, records, 1800, Path('/var/tmp/runner.py'), parallelism=2)
        self.assertEqual(status, 7)
        for index, invocation in enumerate(spawn.call_args_list):
            words = invocation.args[0]
            self.assertEqual(words[words.index('--') + 1:], ['make', 'job', 'ID=' + jobs[index]])
            self.assertEqual('--startup-diagnostics' in words, index == 0)
            self.assertEqual(invocation.kwargs['pass_fds'], (8, 9))
            self.assertTrue(invocation.kwargs['start_new_session'])
        self.assertEqual(stop.call_args_list, [call(child) for child in children])
        result = json.loads((records / 'diagnostic-jobs.json').read_text())
        self.assertEqual(result['exit_statuses'], dict(zip(jobs, [7, 0])))
        self.assertEqual(result['startup_observed_job'], jobs[0])
        self.assertTrue(result['diagnostic'])
        self.assertFalse(result['native_gate_passed'])

    def test_keep_going_stops_only_after_a_new_memory_failure_or_killed_launcher(self):
        for reached, status, expected in [(False, 2, None), (True, 2, 'memory-ceiling'),
                                          (False, 137, 'launcher-killed'), (False, -9, 'launcher-killed')]:
            with self.subTest(reached=reached, status=status):
                records = self.temp_dir()
                jobs = ['first', 'next']
                children = [Mock(pid=42, returncode=status), Mock(pid=43, returncode=0)]
                launched = 0

                def launch(command, **kwargs):
                    nonlocal launched
                    launched += 1
                    write_json(Path(command[command.index('--records') + 1]) / 'result.json',
                               {'memory_ceiling_reached': reached and launched == 1})
                    child = children[launched - 1]
                    child.wait.return_value = child.returncode
                    return child

                with self.patch_dev_jobs({'side_effect': launch}) as (spawn, stop):
                    got = development_jobs.run(jobs, records, 1800, Path('/fixture/runner'))
                self.assertEqual(got, status if status >= 0 else 128 - status)
                self.assertEqual(spawn.call_count, 1 if expected else 2)
                self.assertEqual(stop.call_args_list, [call(child) for child in children[:spawn.call_count]])
                result = json.loads((records / 'diagnostic-jobs.json').read_text())
                self.assertEqual(result['stop_reason'], expected)
                self.assertEqual(result['not_started'], jobs[1:] if expected else [])
                self.assertTrue(result['diagnostic'])
                self.assertFalse(result['native_gate_passed'])

    def test_compact_cohort_validates_every_member_and_preserves_order(self):
        jobs = ['tests-root-lib-seeddesk', 'tests-app-calculator', 'py-fresh-install-footprint']
        with capture_parsed_args() as parsed, admitted_sds():
            self.assertEqual(fresh_install.main(['develop', '--diagnostic-job', ','.join(jobs[:2]),
                                                '--diagnostic-job', jobs[2]]), 0)
        self.assertEqual(parsed[0].diagnostic_job, jobs)
        for bad in ('tests-root-lib-seeddesk,unknown-job', 'tests-root-lib-seeddesk,',
                    'tests-root-lib-seeddesk,tests-root-lib-seeddesk'):
            with self.subTest(value=bad):
                self.assertMainRefusedAdhoc(['develop', '--diagnostic-job', bad])

    def test_file_cohort_keeps_the_request_short_and_validates_every_member(self):
        root = self.temp_dir()
        for source in [fresh_install.ROOT / 'TestJobDefinitions.json',
                       *fresh_install.ROOT.glob('apps/*/TestJobDefinitions.json')]:
            target = root / source.relative_to(fresh_install.ROOT)
            target.parent.mkdir(parents=True, exist_ok=True)
            atomic_file.write_bytes(target, source.read_bytes())
        selection = root / 'remaining.jobs'
        jobs = ['tests-root-lib-seeddesk', 'tests-app-calculator']
        atomic_file.write_text(selection, '\n'.join(jobs) + '\n')
        with patch.object(fresh_install, 'ROOT', root), capture_parsed_args() as parsed, admitted_sds() as (invoke, _):
            self.assertEqual(fresh_install.main(['develop', '--diagnostic-job', '@remaining.jobs']), 0)
            self.assertEqual(parsed[-1].diagnostic_job, jobs)
            words = shlex.split(invoke.call_args.args[1])
            self.assertEqual(words[words.index('--diagnostic-job') + 1], '@remaining.jobs')
            self.assertFalse(any(job in words for job in jobs))
            self.assertEqual(develop_guest.diagnostic_summary(parsed[-1]),
                {'diagnostic': True, 'diagnostic_job': None, 'diagnostic_jobs': jobs, 'native_gate_passed': False})
            for contents in ('', 'unknown-job', jobs[0] + '\n' + jobs[0]):
                atomic_file.write_text(selection, contents)
                invoke.reset_mock()
                with self.subTest(contents=contents), self.assertRaises(SystemExit):
                    fresh_install.main(['develop', '--diagnostic-job', '@remaining.jobs'])
                invoke.assert_not_called()

    def test_file_cohort_refuses_external_aliases_and_unbounded_or_invalid_files(self):
        directory = self.temp_dir()
        root, outside = directory / 'worktree', directory / 'outside.jobs'
        root.mkdir()
        atomic_file.write_text(outside, 'tests-root-lib-seeddesk')
        (root / 'escape.jobs').symlink_to(outside)
        file = root / 'invalid.jobs'
        with patch.object(fresh_install, 'ROOT', root):
            for value in ('@', '@../outside.jobs', '@' + str(outside), '@escape.jobs', '@missing.jobs', '@.'):
                with self.subTest(path=value), self.assertRaises((ValueError, OSError)):
                    fresh_install.diagnostic_job_ids([value])
            for contents in (b'x' * 65537, b'\xff', b''):
                atomic_file.write_bytes(file, contents)
                with self.subTest(contents=contents[:8]), self.assertRaises(ValueError):
                    fresh_install.diagnostic_job_ids(['@invalid.jobs'])

    def test_serial_cohort_bounds_waiting_requesters_and_retains_unstarted_jobs_on_failure(self):
        directory = self.temp_dir()
        jobs = ['tests-first', 'tests-second', 'tests-third']
        child = Mock(pid=42, returncode=137)
        with self.patch_dev_jobs({'return_value': child}) as (spawn, stop):
            def wait():
                self.assertEqual(spawn.call_count, 1)
                return 137
            child.wait.side_effect = wait
            status = development_jobs.run(jobs, directory, 1800, Path('/var/tmp/runner.py'), stop_on_failure=True)
        self.assertEqual(status, 137)
        stop.assert_called_once_with(child)
        result = json.loads((directory / 'diagnostic-jobs.json').read_text())
        self.assertEqual((result['parallelism'], result['exit_statuses'], result['not_started']),
                         (1, {'tests-first': 137}, jobs[1:]))
        self.assertFalse(result['native_gate_passed'])

    def test_serial_cohort_runs_each_original_command_and_publishes_incremental_results(self):
        records = self.temp_dir()
        jobs = ['tests-first', 'tests-second']
        children = [Mock(pid=42, returncode=0), Mock(pid=43, returncode=0)]
        with self.patch_dev_jobs({'side_effect': children}) as (spawn, _):
            for index, child in enumerate(children):
                def finished(index=index):
                    self.assertEqual(spawn.call_count, index + 1)
                    self.assertEqual(len(json.loads((records / 'diagnostic-jobs.json').read_text())['exit_statuses']), index)
                    return 0
                child.wait.side_effect = finished
            self.assertEqual(development_jobs.run(jobs, records, 1800, Path('/var/tmp/runner.py')), 0)
        for job, invocation in zip(jobs, spawn.call_args_list):
            words = invocation.args[0]
            self.assertEqual(words[words.index('--') + 1:], ['make', 'job', 'ID=' + job])
        result = json.loads((records / 'diagnostic-jobs.json').read_text())
        self.assertEqual((result['exit_statuses'], result['not_started']), (dict.fromkeys(jobs, 0), []))

    def test_startup_observation_keeps_job_and_check_commands_and_narrows_check_to_conversation(self):
        guest = Mock()
        arguments = SimpleNamespace(stall_seconds=1800)
        for name, command in [('diagnostic-job', ['make', 'job', 'ID=vm-full-shutdown']),
                              ('check', ['make', 'check']), ('discovery', ['make', 'test-all-profile'])]:
            develop_guest.monitored(guest, arguments, name, command)
            words = shlex.split(guest.run.call_args.args[1])
            self.assertEqual(words[words.index('--') + 1:], command)
            self.assertEqual('--startup-diagnostics' in words, name in ('diagnostic-job', 'check'))
            if name == 'check':
                self.assertEqual(words[words.index('--startup-job') + 1], 'vm-mutator-conversation-chain')
            else:
                self.assertNotIn('--startup-job', words)

    def test_only_a_complete_successful_check_establishes_the_native_gate(self):
        guest, steps = Mock(), []
        step = self.record_step(steps)
        for diagnostic_job, discovery, expected, command in (
                (None, False, True, ["make", "check"]),
                (None, True, False, ["make", "test-all-profile", "KEEP_GOING=1", "VM_KEEP_GOING=1"]),
                ("vm-full-media-reload", False, False, ["make", "job", "ID=vm-full-media-reload"])):
            arguments = SimpleNamespace(diagnostic_job=diagnostic_job, discovery=discovery, stall_seconds=1800)
            with self.subTest(job=diagnostic_job, discovery=discovery), patch.object(develop_guest, "monitored") as run:
                self.assertIs(develop_guest.validation(guest, arguments, step), expected)
                self.assertEqual(run.call_count, 2)
                self.assertEqual(run.call_args_list[0].args[3], ["make", "gate-info"])
                self.assertEqual(run.call_args.args[3], command)
                run.side_effect = [None, fresh_install.Failure("failed validation")]
                with self.assertRaisesRegex(fresh_install.Failure, "failed validation"):
                    develop_guest.validation(guest, arguments, step)

    def test_diagnostic_job_is_checked_before_admission_and_forwarded_exactly(self):
        with admitted_sds() as (invoke, _):
            self.assertEqual(fresh_install.main(["--distro", "arch", "develop", "--diagnostic-job", "vm-full-media-reload"]), 0)
            words = shlex.split(invoke.call_args.args[1])
            self.assertEqual(words[words.index("--diagnostic-job") + 1], "vm-full-media-reload")
        for options in (["--diagnostic-job", ""], ["--diagnostic-job", "not-a-job"],
                        ["--diagnostic-job", "vm-full-media-reload", "--discovery"],
                        ["--diagnostic-job", "vm-full-media-reload", "--reverse-distro", "ubuntu"]):
            with self.subTest(options=options):
                self.assertMainRefusedAdhoc(["--distro", "arch", "develop", *options])

    def test_native_vm_job_diagnostics_never_mark_acceptance(self):
        for job in ("vm-full-media-reload", "vm-desktop-sshfs", "vm-desktop-account-session"):
            with self.subTest(job=job), admitted_sds() as (invoke, _):
                self.assertEqual(fresh_install.main(["--distro", "arch", "develop", "--diagnostic-job", job]), 0)
                words = shlex.split(invoke.call_args.args[1])
                self.assertEqual(words[words.index("--diagnostic-job") + 1], job)
        self.assertMainRefusedAdhoc(["--distro", "arch", "develop", "--diagnostic-case", "full/reload-vt"])
        arguments = SimpleNamespace(diagnostic_job="vm-full-media-reload", discovery=False, stall_seconds=1800)
        steps = []
        step = self.record_step(steps)
        with patch.object(develop_guest, "monitored") as run:
            self.assertIs(develop_guest.validation(Mock(), arguments, step), False)
            self.assertEqual(run.call_count, 2)
            self.assertEqual(run.call_args.args[3], ["make", "job", "ID=vm-full-media-reload"])
        self.assertEqual(steps, ["make gate-info", "diagnostic job vm-full-media-reload"])
        self.assertEqual(develop_guest.diagnostic_summary(arguments),
                         {"diagnostic": True, "diagnostic_job": "vm-full-media-reload", "native_gate_passed": False})
        with patch.object(develop_guest, "monitored", side_effect=[None, fresh_install.Failure("job failed")]):
            with self.assertRaisesRegex(fresh_install.Failure, "job failed"):
                develop_guest.validation(Mock(), arguments, step)

    def test_resume_preserves_guest_proofs_and_outputs_and_refuses_dirty_source(self):
        root = self.temp_dir()
        host, guest_root = root / 'host', root / 'guest'
        guest_root.mkdir()
        first, second, third, fourth = make_git_repo(host, [
            {'source': 'first\n'},
            {'source': 'second\n'},
            {'sdscheduler/main.cpp': 'int main() { return 0; }\n'},
            {'sdscheduler/main.cpp': 'int main() { return 1; }\n'},
        ])
        guest, observed = Mock(), {}
        guest.argv.side_effect = lambda command: ['sh', '-c', 'cd ' + str(guest_root) + ' && ' + command]

        def run(label, command, **options):
            result = subprocess.run(guest.argv(command), input=options.get('stdin'), capture_output=True)
            observed[label] = result.stdout.decode()
            if result.returncode:
                raise fresh_install.Failure(result.stderr.decode())

        guest.run.side_effect = run
        context = SimpleNamespace(ROOT=host, host_tool=lambda name: name, Failure=fresh_install.Failure)
        with patch.object(develop_guest, 'RUNNER', str(guest_root / 'runner.py')):
            develop_guest.checkout(context, guest, first)
            canonical = guest_root / 'SeedDesk'
            write_tree(canonical, {'.git/seeddesk/proof': 'guest proof\n', '.artifacts/cache': 'built output\n',
                                   '.git/info/exclude': '.artifacts/\n'})
            subprocess.run(['git', '-C', str(canonical), 'config', 'core.excludesFile', '/dev/null'], check=True)
            develop_guest.checkout(context, guest, second, resume=True)
            self.assertEqual((canonical / 'source').read_text(), 'second\n')
            self.assertEqual((canonical / '.git/seeddesk/proof').read_text(), 'guest proof\n')
            self.assertEqual((canonical / '.artifacts/cache').read_text(), 'built output\n')
            # When sdscheduler/ changes across resumed revisions, stale built scheduler binaries are cleared
            # so sdscheduler-ensure.sh rebuilds them before planning.
            stale_bin = canonical / 'target/sdscheduler-build/SDScheduler'
            write_tree(canonical, {'target/sdscheduler-build/SDScheduler': 'stale-v1\n',
                                   '.git/info/exclude': '.artifacts/\ntarget/\n'})
            develop_guest.checkout(context, guest, third, resume=True)
            self.assertFalse(stale_bin.exists())
            write_tree(canonical, {'target/sdscheduler-build/SDScheduler': 'fresh-v1\n'})
            develop_guest.checkout(context, guest, third, resume=True)
            self.assertEqual(stale_bin.read_text(), 'fresh-v1\n')
            develop_guest.checkout(context, guest, fourth, resume=True)
            self.assertFalse(stale_bin.exists())
            atomic_file.write_text(canonical / 'source', 'uncommitted work\n')
            with self.assertRaises(fresh_install.Failure):
                develop_guest.checkout(context, guest, first, resume=True)
            self.assertEqual((canonical / 'source').read_text(), 'uncommitted work\n')
            refusal = json.loads(observed['resume-checkout-before'])
            self.assertEqual(refusal['commit']['stdout'].strip(), fourth)
            self.assertEqual(refusal['branch']['stdout'], 'refs/heads/main\n')
            self.assertEqual(refusal['status']['stdout'], ' M source\n')
            self.assertEqual(refusal['operation_markers'], [])
            atomic_file.write_text(canonical / 'source', 'second\n')
            atomic_file.write_text(canonical / '.git/index.lock', 'unfinished Git operation')
            with self.assertRaises(fresh_install.Failure):
                develop_guest.checkout(context, guest, first, resume=True)
            self.assertEqual(json.loads(observed['resume-checkout-before'])['operation_markers'], ['index.lock'])
            self.assertEqual((canonical / '.git/index.lock').read_text(), 'unfinished Git operation')

    def test_evidence_collection_does_not_require_a_completed_checkout(self):
        directory = self.temp_dir()
        home = directory / 'account'
        home.mkdir()
        guest = make_guest(directory)
        guest.argv.side_effect = lambda command: ['sh', '-c', 'export HOME=' + shlex.quote(str(home)) + '; ' + command]
        develop_guest.collect(guest)
        with tarfile.open(directory / 'development-evidence.tar.gz') as archive:
            evidence = json.load(archive.extractfile('development-evidence/retained-paths.json'))
        self.assertTrue(evidence)
        self.assertTrue(all(value is False for value in evidence.values()))

    def test_reused_overlay_moves_exact_inodes_under_the_source_lease_without_copying_evidence(self):
        names = ['guest.qcow2', 'guest.qcow2.vars.fd']
        source, target = self.overlay_pair(names)
        atomic_file.write_text(source / 'summary.json', '{"kept evidence":true}\n')
        identities = {name: (source / name).stat().st_ino for name in names}
        with execution.run_lease(target), patch.object(develop_guest.shutil, 'copyfile') as copy, \
                patch.object(develop_guest.subprocess, 'run') as command:
            receipt = develop_guest.transfer_stopped_overlay(execution, source, target, uefi=True)
        copy.assert_not_called()
        command.assert_not_called()
        self.assertEqual(receipt['status'], 'transferred')
        self.assertFalse(receipt['full_copy'])
        self.assertEqual((source / 'summary.json').read_text(), '{"kept evidence":true}\n')
        for name in names:
            self.assertFalse((source / name).exists())
            self.assertEqual((target / name).read_bytes(), name.encode())
            self.assertEqual((target / name).stat().st_ino, identities[name])
            self.assertEqual(receipt['files'][name]['inode'], identities[name])

    def test_reuse_refuses_a_live_source_or_substituted_or_existing_images(self):
        source, target = self.overlay_pair(())
        disk = source / 'guest.qcow2'
        atomic_file.write_text(disk, 'unchanged')
        with execution.run_lease(source), execution.run_lease(target):
            with self.assertRaisesRegex(ValueError, 'still in use'):
                develop_guest.transfer_stopped_overlay(execution, source, target, uefi=False)
        atomic_file.write_text(target / disk.name, 'foreign')
        with execution.run_lease(target), self.assertRaisesRegex(ValueError, 'existing destination'):
            develop_guest.transfer_stopped_overlay(execution, source, target, uefi=False)
        self.assertEqual(disk.read_text(), 'unchanged')
        self.assertEqual((target / disk.name).read_text(), 'foreign')
        (target / disk.name).unlink()
        disk.rename(source / 'original')
        disk.symlink_to('original')
        with execution.run_lease(target), self.assertRaisesRegex(ValueError, 'independent regular'):
            develop_guest.transfer_stopped_overlay(execution, source, target, uefi=False)
        disk.unlink()
        (source / 'original').rename(disk)
        os.link(disk, source / 'hardlink')
        with execution.run_lease(target), self.assertRaisesRegex(ValueError, 'independent regular'):
            develop_guest.transfer_stopped_overlay(execution, source, target, uefi=False)

    def test_partial_firmware_transfer_rolls_the_disk_back_with_its_inode_and_bytes(self):
        source, target = self.overlay_pair()
        original = (source / 'guest.qcow2').stat().st_ino
        rename = os.rename

        def fail_firmware(name, new, **kwargs):
            if name.endswith('vars.fd'):
                raise OSError('fixture firmware transfer refused')
            return rename(name, new, **kwargs)

        with execution.run_lease(target), patch.object(develop_guest.os, 'rename', side_effect=fail_firmware), \
                self.assertRaisesRegex(OSError, 'firmware transfer refused'):
            develop_guest.transfer_stopped_overlay(execution, source, target, uefi=True)
        self.assertEqual((source / 'guest.qcow2').stat().st_ino, original)
        self.assertEqual((source / 'guest.qcow2').read_text(), 'guest.qcow2')
        self.assertEqual((source / 'guest.qcow2.vars.fd').read_text(), 'guest.qcow2.vars.fd')
        self.assertFalse((target / 'guest.qcow2').exists())
        self.assertEqual(json.loads((target / 'disk-transfer.json').read_text())['status'], 'rolled-back')

    def test_reuse_refuses_cross_filesystem_transfer_with_plain_copy_command(self):
        source, target = self.overlay_pair()
        next_cmd = "make fresh-install-test ARGS='--distro arch develop --resume .artifacts/fresh-install/prev --keep'"
        real_fstat = os.fstat
        calls = {'count': 0}

        def distinct_dev_fstat(fd):
            real_fstat(fd)
            calls['count'] += 1
            return SimpleNamespace(st_dev=100 + calls['count'])

        with execution.run_lease(target), patch.object(develop_guest.os, 'fstat', side_effect=distinct_dev_fstat):
            with self.assertRaises(ValueError) as raised:
                develop_guest.transfer_stopped_overlay(execution, source, target, uefi=True, next_command=next_cmd)
        message = str(raised.exception)
        for expected in ('different storage location', '--reuse-stopped-overlay', 'copy it instead', next_cmd):
            self.assertIn(expected, message)
        self.assertTrue((source / 'guest.qcow2').is_file())
        self.assertFalse((target / 'guest.qcow2').exists())
        self.assertFalse((target / 'disk-transfer.json').exists())

        with execution.run_lease(target), \
                patch.object(develop_guest.os, 'rename', side_effect=OSError(errno.EXDEV, 'cross-device link')):
            with self.assertRaises(ValueError) as raised_exdev:
                develop_guest.transfer_stopped_overlay(execution, source, target, uefi=True, next_command=next_cmd)
        self.assertIn(next_cmd, str(raised_exdev.exception))
        self.assertTrue((source / 'guest.qcow2').is_file())
        self.assertEqual(json.loads((target / 'disk-transfer.json').read_text())['status'], 'rolled-back')

    def test_resume_source_finds_kept_working_directory_across_mounted_cache_parts(self):
        profile = guest_profiles.ARCH
        shared_cache, _, disk_a, _, env = make_sds_cache_parts(self.temp_dir())
        kept_run_name = '20261204-120000-arch-develop-prev'
        working_a, artifacts = disk_a / 'working' / kept_run_name, shared_cache / 'artifacts' / kept_run_name
        record = make_kept_run(artifacts, working_a, profile, extra={'durable_shutdown': True})
        with patch.dict(os.environ, env, clear=True):
            found, loaded = develop_guest.resume_source(artifacts, profile)
        self.assertEqual((found, loaded['mode']), (working_a, 'develop'))
        record['working_directory'] = f'/mnt/sds/cache/fresh-install/working/{kept_run_name}'
        write_json(artifacts / 'summary.json', record)
        with patch.dict(os.environ, env, clear=True):
            found, _ = develop_guest.resume_source(artifacts, profile)
        self.assertEqual(found, working_a)

    def test_overlay_reuse_requires_a_resume_source_before_admission(self):
        with patch.object(fresh_install.subprocess, 'call') as launch, redirect_stdout(io.StringIO()):
            with self.assertRaises(SystemExit):
                fresh_install.main(['develop', '--reuse-stopped-overlay'])
        launch.assert_not_called()

    def test_resume_requires_stopped_kept_matching_guest_and_regular_files(self):
        profile = guest_profiles.ARCH
        root = self.temp_dir()
        record = make_kept_run(root, root, profile, verdict='interrupted')
        self.assertEqual(develop_guest.resume_source(root, profile), (root, record))
        for key, value in [('mode', 'run'), ('profile', 'ubuntu'), ('image', 'foreign.qcow2'),
                           ('installer_audio', 'pulseaudio'), ('keep', False), ('verdict', 'running'),
                           ('durable_shutdown', False)]:
            write_json(root / 'summary.json', dict(record, **{key: value}))
            with self.subTest(key=key), self.assertRaises(ValueError):
                develop_guest.resume_source(root, profile)
        write_json(root / 'summary.json', record)
        (root / 'guest.qcow2').unlink()
        (root / 'guest.qcow2').symlink_to('guest.qcow2.vars.fd')
        with self.assertRaises(ValueError):
            develop_guest.resume_source(root, profile)

    def test_kept_guest_flushes_and_powers_off_before_qemu_exits(self):
        guest = Mock()
        develop_guest.shutdown(guest, fresh_install.BOOT_SECONDS)
        self.assertEqual(guest.mock_calls, [
            call.run('development-sync', 'sync'), call.power_off(),
            call.machine.wait_until_off(fresh_install.BOOT_SECONDS)])
        guest.reset_mock()
        guest.run.side_effect = fresh_install.Failure('writeback failed')
        with self.assertRaisesRegex(fresh_install.Failure, 'writeback failed'):
            develop_guest.shutdown(guest, fresh_install.BOOT_SECONDS)
        guest.power_off.assert_not_called()
        guest.machine.wait_until_off.assert_not_called()

    def test_audio_variant_has_independent_disk_firmware_and_installer_answers(self):
        profile = guest_profiles.selected(SimpleNamespace(distro="arch", audio_provider="pulseaudio"))
        self.assertNotEqual(profile.base_name, guest_profiles.ARCH.base_name)
        self.assertNotEqual(Path(profile.base_name).with_suffix(".qcow2.vars.fd"),
                            Path(guest_profiles.ARCH.base_name).with_suffix(".qcow2.vars.fd"))
        files = fresh_install.installer_payloads(profile, b"ssh-ed25519 fixture", 256)
        self.assertEqual(json.loads(files['archinstall.json'])['audio_config'], {'audio': 'pulseaudio'})
        self.assertEqual(guest_profiles.selected(SimpleNamespace(distro="arch")), guest_profiles.ARCH)
        with self.assertRaises(ValueError):
            guest_profiles.selected(SimpleNamespace(distro="ubuntu", audio_provider="pulseaudio"))

    def test_a_directory_hashed_certificate_store_counts_its_hashed_entries(self):
        # Fedora 44: capath /etc/pki/tls/certs, no bundle file; Python lists no
        # loaded certificate before a connection uses one.
        scope = {}
        exec(develop_guest.CERTIFICATE_COUNT, scope)
        store = self.temp_dir()
        with patch("ssl.SSLContext.get_ca_certs", return_value=[]):
            self.assertEqual(scope["certificate_count"](str(store)), 0)
            write_tree(store, dict.fromkeys(("3513523f.0", "3513523f.1", "ca-bundle.crt", "README"), "certificate"))
            self.assertEqual(scope["certificate_count"](str(store)), 2)
            self.assertEqual(scope["certificate_count"](None), 0)
        with patch("ssl.SSLContext.get_ca_certs", return_value=[{}, {}, {}]):
            self.assertEqual(scope["certificate_count"](None), 3)

    def test_audio_facts_read_the_providers_package_with_each_backends_query(self):
        for backend, expected in (("rpm", "rpm -qi pipewire-pulseaudio"), ("pacman", "pacman --color never -Qi pipewire-pulse"),
                                  ("dpkg", "dpkg-query -s pipewire-pulse")):
            with self.subTest(backend=backend):
                tools = self.temp_dir()
                calls = tools / "calls"
                write_stubs(tools, {
                    "pactl": "#!/bin/sh\nprintf 'Server Name: PulseAudio (on PipeWire 1.6.2)\\nServer Version: 15.0.0\\n'\n",
                    **{name: f"#!/bin/sh\necho {name} \"$@\" >> {calls}\necho Name: package\n"  # atomic-write: exempt the recorder is read after its process exits
                       for name in ("rpm", "pacman", "dpkg-query")},
                })
                result = subprocess.run([sys.executable, "-c", develop_guest.AUDIO_FACTS, backend],
                                        env={"PATH": f"{tools}:/usr/bin:/bin"}, capture_output=True, text=True)
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertEqual(json.loads(result.stdout)["provider"], "pipewire-pulse")
                self.assertEqual(calls.read_text().split("\n")[0], expected)

    def test_changed_audio_provider_version_or_metadata_fails(self):
        before = dict(provider="pipewire-pulse", server_name="PulseAudio (on PipeWire 1.6.9)",
                      server_version="15.0.0", package_metadata="pipewire-pulse 1.6.9-1", raw_reply="socket /run/user/1000")
        develop_guest.require_same_audio(before, dict(before, raw_reply="different ephemeral socket"))
        for key in ('provider', 'server_name', 'server_version', 'package_metadata'):
            with self.subTest(key=key), self.assertRaises(ValueError):
                develop_guest.require_same_audio(before, dict(before, **{key: 'changed'}))

    def test_audio_reverse_dependency_allows_only_the_new_development_claim(self):
        before = dict(provider="pipewire-pulse", server_name="PulseAudio (on PipeWire 1.6.9)",
            server_version="15.0.0", package_metadata="Provides        : pulse-native-provider\nRequired By     : plasma-pa\nInstall Reason  : Explicitly installed\n")
        allowed = before['package_metadata'].replace('plasma-pa', 'plasma-pa  seeddesk-host-development')
        develop_guest.require_same_audio(before, dict(before, package_metadata=allowed))
        for changed in (allowed.replace('plasma-pa', 'foreign-consumer'),
                        allowed.replace('pulse-native-provider', 'foreign-provider'),
                        allowed.replace('Explicitly installed', 'Installed as a dependency for another package'),
                        allowed.replace('seeddesk-host-development', 'foreign-consumer')):
            with self.subTest(changed=changed), self.assertRaises(ValueError):
                develop_guest.require_same_audio(before, dict(before, package_metadata=changed))

    def test_monitored_gate_is_account_make_without_time_cap(self):
        guest = Mock()
        arguments = SimpleNamespace(stall_seconds=1800)
        develop_guest.monitored(guest, arguments, "check", ["make", "check"])
        positional, keywords = guest.run.call_args
        self.assertIn("-- make check", positional[1])
        self.assertIn("--nested-vm-diagnostics", positional[1])
        self.assertNotIn("sudo", positional[1])
        self.assertIsNone(keywords["timeout"])
        develop_guest.monitored(guest, arguments, "gate-info", ["make", "gate-info"])
        self.assertNotIn("--nested-vm-diagnostics", guest.run.call_args.args[1])

    def test_manual_admission_declares_guest_memory_and_fixed_harness_headroom(self):
        for command, options in [('base', []), ('develop', []), ('run', []), ('inspect', ['--source-artifacts', '/fixture/source'])]:
            for memory in ((fresh_install.BASE_MEMORY_MIB,) if command == 'base' else (4096, 8192)):
                with self.subTest(command=command, memory=memory), \
                        patch.object(fresh_install.execution.sds, 'inside_scheduler_job', return_value=False), \
                        admitted_sds() as (invoke, _):
                    arguments = [command, *(['--memory-mib', str(memory)] if command != 'base' else []), *options]
                    self.assertEqual(fresh_install.main(arguments), 0)
                self.assertEqual(invoke.call_args.kwargs['memory_mib'], memory + 2048)
                self.assertEqual(invoke.call_args.kwargs['kind'], 'vm')
                self.assertTrue(invoke.call_args.kwargs['local_only'])
                self.assertEqual(invoke.call_args.kwargs['cache'], 'fresh-install')
                words = fresh_install.shlex.split(invoke.call_args.args[1])
                self.assertEqual(words[:5], [sys.executable, '-B', 'tools/fresh-install/fresh_install.py', '--admitted', '--artifacts'])
                self.assertTrue(words[5].startswith('.artifacts/fresh-install/'))
                self.assertEqual(words[6:], arguments)
                self.assertEqual(invoke.call_args.kwargs['export_paths'], [words[5]])
                self.assertEqual(invoke.call_args.kwargs['export_dir'], fresh_install.ROOT)
                self.assertTrue(invoke.call_args.kwargs['export_evidence_only'])
        with patch.dict(fresh_install.os.environ, {}, clear=True), \
                patch.object(fresh_install, 'admitted_run', return_value=37) as admitted, \
                patch.object(fresh_install.execution.sds, 'run_adhoc') as invoke:
            self.assertEqual(fresh_install.main(['--admitted', 'develop']), 37)
        admitted.assert_called_once()
        invoke.assert_not_called()

    def test_a_failed_run_keeps_its_job_log_and_vm_artifacts_beside_its_evidence(self):
        # SDScheduler keeps both outside a chat's sandbox; the run directory is what the chat can read.
        sds = fresh_install.execution.sds
        sent = []

        def fake_send(payload, **_kwargs):
            sent.append(dict(payload))
            if payload["command"] == "status" and "id" in payload:
                return {"done": True, "id": 5, "jobs": [{"id": "fresh-install-run", "state": "failed",
                                                          "runner": "server-1", "log": "/remote/run.log",
                                                          "vm_artifacts": "/kept/run"}]}
            if payload["command"] == "status":
                return {"done": True, "features": [sds.EVIDENCE_EXPORTS_FEATURE]}
            if payload["command"] == "read-log":
                return {"done": True, "text": "step 1 ok\nstep 2 failed: guest did not boot\n"}
            return {"done": True, "path": payload.get("dest")}

        root = self.temp_dir().resolve()
        output = io.StringIO()
        self.patch_object(sds, 'inside_scheduler_job', return_value=False)
        self.patch_object(sds, 'send_request', side_effect=fake_send)
        with patch.object(fresh_install, 'ROOT', root), \
                admitted_sds("failed", run_id=5, failed_exits={"adhoc": 1}) as (invoke, _), redirect_stdout(output):
            self.assertEqual(fresh_install.main(['run']), 1)
        run_directory = root / invoke.call_args.kwargs['export_paths'][0]
        log = run_directory / 'sdscheduler-jobs' / 'fresh-install-run' / 'output.log'
        self.assertEqual(log.read_text(), "step 1 ok\nstep 2 failed: guest did not boot\n")
        self.assertIn("    step 2 failed: guest did not boot", output.getvalue())
        fetch = [payload for payload in sent if payload["command"] == "fetch-artifacts"]
        self.assertEqual(len(fetch), 1)
        self.assertEqual(fetch[0]["dest"], os.fspath(run_directory / 'vm-failures' / 'req-5-fresh-install-run'))
        self.assertEqual(fetch[0]["max_bytes"], sds.EVIDENCE_FETCH_MAX_BYTES)

        sent.clear()
        with admitted_sds("passed", run_id=6):
            self.assertEqual(fresh_install.main(['run']), 0)
        self.assertEqual(sent, [])

    def test_develop_defaults_and_reverse_profile_are_forwarded(self):
        with capture_parsed_args() as parsed, patch.object(fresh_install.os, 'cpu_count', return_value=128), \
                admitted_sds() as (invoke, _):
            self.assertEqual(fresh_install.main(["--distro", "arch", "develop", "--reverse-distro", "ubuntu"]), 0)
        words = fresh_install.shlex.split(invoke.call_args.args[1])
        self.assertIn("develop", words)
        self.assertIn("ubuntu", words)
        self.assertEqual(invoke.call_args.kwargs['priority'],
                         (fresh_install.execution.sds.APP_TIER_MUTATOR, fresh_install.execution.sds.TIER_HIGH_PRIORITY))
        self.assertEqual((parsed[0].memory_mib, parsed[0].cpus, parsed[0].disk_gib, parsed[0].free_gib), (8192, 4, 128, 100))
        self.assertEqual(parsed[0].diagnostic_parallelism, 1)

    def test_diagnostic_selector_accepts_builtin_app_jobs_through_the_central_expansion(self):
        with admitted_sds() as (invoke, _):
            self.assertEqual(fresh_install.main(['develop', '--diagnostic-job', 'tests-app-calculator']), 0)
        self.assertIn('tests-app-calculator', fresh_install.shlex.split(invoke.call_args.args[1]))

    def test_manual_guest_defaults_are_independent_of_a_large_host(self):
        self.patch_object(fresh_install.os, 'cpu_count', return_value=128)
        for command in ['run', 'inspect', 'packages', 'control', 'upgrade']:
            options = ['--source-artifacts', '/fixture/source'] if command == 'inspect' else []
            with self.subTest(command=command), capture_parsed_args() as parsed, admitted_sds():
                self.assertEqual(fresh_install.main(['--distro', 'arch', command, *options]), 0)
            self.assertEqual((parsed[0].cpus, parsed[0].memory_mib), (4, 8192))

    def test_smaller_default_can_resume_a_larger_filesystem_without_shrinking_it(self):
        for source_gib, expected_gib in [(512, 512), (256, 256), (64, 128)]:
            with self.subTest(source=source_gib), \
                    patch.object(develop_guest.subprocess, 'check_output', return_value=json.dumps({'virtual-size': source_gib * 1024**3}).encode()), \
                    patch.object(develop_guest.subprocess, 'run') as resize:
                self.assertEqual(develop_guest.grow_overlay('/fixture/qemu-img', Path('/fixture/guest.qcow2'), 128),
                                 expected_gib * 1024**3)
                if expected_gib == source_gib:
                    resize.assert_not_called()
                else:
                    resize.assert_called_once_with(['/fixture/qemu-img', 'resize', '-q', '/fixture/guest.qcow2',
                                                    str(expected_gib * 1024**3)], check=True)

    def test_small_resources_and_disk_budget_are_refused_before_admission(self):
        for option in (["--free-gib", "89"], ["--disk-gib", "95"], ["--memory-mib", "1024"], ["--cpus", "0"],
                       ['--diagnostic-parallelism', '0']):
            with self.subTest(option=option), patch.object(fresh_install.subprocess, "call") as invoke:
                with self.assertRaises(SystemExit):
                    fresh_install.main(["--distro", "arch", "develop", *option])
                invoke.assert_not_called()

    def test_clean_keep_run_reclaims_only_superseded_working_disks(self):
        cache, _, disk_a, disk_b, env = make_sds_cache_parts(self.temp_dir(), cache_name="shared-cache")
        old_legacy = cache / "working" / "20261128-000001-fedora-develop-old"
        kept_on_a = disk_a / "working" / "20261128-000002-fedora-develop-kept"
        old_on_a = disk_a / "working" / "20261128-000003-fedora-develop-old-a"
        old_on_b = disk_b / "working" / "20261128-000004-fedora-develop-old-b"
        live_on_b = disk_b / "working" / "20261128-000005-fedora-develop-live-b"
        for run_dir in (old_legacy, kept_on_a, old_on_a, old_on_b, live_on_b):
            write_tree(run_dir, {"guest.qcow2": b"disk", "guest.qcow2.vars.fd": b"vars"})
        with patch.dict(os.environ, env, clear=True), execution.run_lease(live_on_b):
            fresh_install._prune_sds_cache(cache, keep_runs=(kept_on_a.name,))
        for removed in (old_legacy, old_on_a, old_on_b):
            self.assertFalse((removed / "guest.qcow2").exists())
            self.assertFalse((removed / "guest.qcow2.vars.fd").exists())
            self.assertFalse(removed.exists())
        self.assertTrue((kept_on_a / "guest.qcow2").is_file())
        self.assertTrue((kept_on_a / "guest.qcow2.vars.fd").is_file())
        self.assertTrue((live_on_b / "guest.qcow2").is_file())

    def test_account_launch_lifecycle_stops_seeddesk_and_waits_for_parallel_desktop_between_launches(self):
        guest = Mock()
        guest.output.side_effect = [
            "Name=seedtest Type=wayland Active=yes VTNr=9\nName=seedtest Type=wayland Active=no VTNr=2\n",
            "Name=seedtest Type=wayland Active=yes VTNr=2\n",
        ]
        self.assertIsNotNone(develop_guest.parallel_desktop_active(guest))
        self.assertIsNone(develop_guest.parallel_desktop_active(guest))

        events, steps = [], []
        guest = Mock(machine=Mock())
        guest.output.return_value = "Name=seedtest Type=wayland Active=yes VTNr=2\n"
        guest.run.side_effect = lambda label, command, **kwargs: events.append(("run", label, command, kwargs.get("sudo", False)))
        context = SimpleNamespace(
            PASSWORD="fixture-password", BOOT_SECONDS=60,
            seeddesk_ready_on_vt9=lambda _guest: events.append(("vt9",)),
            wait_until=lambda _machine, _message, probe, _timeout, tag: (
                self.assertIsNone(probe()), events.append(("wait_parallel", tag)),
            ),
        )
        arguments = SimpleNamespace(stall_seconds=1800)
        step = self.record_step(steps)
        with patch.object(develop_guest, "monitored",
                          side_effect=lambda _g, _a, label, cmd, **kw: events.append(("monitored", label, cmd))):
            develop_guest.exercise_account_launches(context, guest, arguments, step)

        self.assertEqual(steps, [
            "one-time account setup", "SeedDesk on VT9 after setup", "stop SeedDesk after setup",
            "account make run-fast", "SeedDesk on VT9", "stop SeedDesk before make run",
            "account make run", "SeedDesk on VT9 after make run", "account launch mode",
            "resource controls after launch",
        ])
        self.assertEqual(events[:10], [
            ("monitored", "account-setup", ["sudo", "-S", "-p", "", "make", "run-fast"]), ("vt9",),
            ("run", "stop-after-setup", "/var/lib/seeddesk/maintenance/seeddeskctl stop", True),
            ("wait_parallel", "stop-after-setup-no-desktop"),
            ("monitored", "run-fast", ["make", "run-fast"]), ("vt9",),
            ("run", "stop-before-run", "/var/lib/seeddesk/maintenance/seeddeskctl stop", True),
            ("wait_parallel", "stop-before-run-no-desktop"),
            ("monitored", "run", ["make", "run"]), ("vt9",),
        ])
