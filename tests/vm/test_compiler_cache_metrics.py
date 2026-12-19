"""The diagnostic projection is bounded and contains no compiler/user content."""
import json
import os
from pathlib import Path
import sys
import tempfile
import unittest
from unittest import mock

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / 'scripts'))
import compiler_cache_metrics as metrics
import atomic_file


class MetricsTests(unittest.TestCase):
    def evidence(self, kind):
        row = dict(kind=kind, reason=None, seconds={}, changed=[], compiler_cpu_seconds=0)
        return metrics.summarize(json.dumps(row).encode())

    def test_job_reports_keep_every_invocation_and_require_all_to_finish(self):
        with tempfile.TemporaryDirectory() as temporary:
            environment = {'SEEDDESK_JOB_OUTPUT_DIRECTORY': temporary}
            first = metrics.begin_job_report(environment)
            metrics.finish_job_report(first, self.evidence('compiled'), 0)
            self.assertEqual(metrics.observed_cache_state(metrics.read_job_reports(temporary)), 'cold')
            second = metrics.begin_job_report(environment)
            self.assertIsNone(metrics.observed_cache_state(metrics.read_job_reports(temporary)))
            metrics.finish_job_report(second, self.evidence('cargo_fresh'), 0)
            report = metrics.read_job_reports(temporary)
            self.assertEqual(len(report['invocations']), 2)
            self.assertEqual(metrics.observed_cache_state(report), 'warm')
            metrics.finish_job_report(second, self.evidence('compiled'), 17)
            self.assertIsNone(metrics.observed_cache_state(metrics.read_job_reports(temporary)))

    def test_report_write_failure_retains_incomplete_evidence_without_replacing_child_status(self):
        with tempfile.TemporaryDirectory() as temporary:
            path = metrics.begin_job_report({'SEEDDESK_JOB_OUTPUT_DIRECTORY': temporary})
            with mock.patch.object(atomic_file, 'write_text', side_effect=OSError('report unavailable')):
                metrics.finish_job_report(path, self.evidence('compiled'), 17)
            self.assertIsNone(metrics.observed_cache_state(metrics.read_job_reports(temporary)))

    def test_job_reports_reject_partial_invalid_and_unowned_observations(self):
        with tempfile.TemporaryDirectory() as temporary:
            self.assertIsNone(metrics.read_job_reports(temporary))
            path = metrics.begin_job_report({'SEEDDESK_JOB_OUTPUT_DIRECTORY': temporary})
            for change in ({'schema': True}, {'truncated': True}, {'malformed_records': 1}, {'counts': {}},
                           {'counts': {'hit': -1}}, {'counts': {'hit': True}}, {'counts': {'unrecognized': 1}}):
                with self.subTest(change=change):
                    metrics.finish_job_report(path, self.evidence('hit') | change, 0)
                    self.assertIsNone(metrics.observed_cache_state(metrics.read_job_reports(temporary)))
            metrics.finish_job_report(path, self.evidence('hit'), 0)
            self.assertEqual(metrics.observed_cache_state(metrics.read_job_reports(temporary)), 'warm')
            os.link(path, Path(temporary) / 'another-link')
            self.assertIsNone(metrics.observed_cache_state(metrics.read_job_reports(temporary)))

    def test_fixed_projection_aggregates_phases_freshness_and_miss_reasons(self):
        with tempfile.TemporaryDirectory() as temporary:
            directory = Path(temporary)
            stats = directory / 'stats'; stats.touch()
            with mock.patch.dict(os.environ, SEEDDESK_COMPILER_CACHE_STATS=str(stats)):
                metrics.emit('hit', phases={'hashing':0.5, 'lookup':0.1, 'warm_migration':0.7, 'SECRET_PATH':500})
                metrics.emit('compiled', 'input_changed', {'compiler':2.0, 'lock_wait':0.4}, ['source','SECRET_ENV'], 1.3)
                metrics.emit('cargo_fresh')
                metrics.emit('uncacheable', 'SECRET_VALUE')
            encoded = stats.read_bytes()
            self.assertNotIn(b'SECRET', encoded)
            result = metrics.summarize(encoded)
            self.assertEqual(result['counts']['cargo_fresh'], 1)
            self.assertEqual(result['seconds']['lock_wait'], 0.4)
            self.assertEqual(result['seconds']['warm_migration'], 0.7)
            self.assertEqual(result['changed_inputs'], {'source':1})
            self.assertEqual(result['compiler_cpu_seconds'], 1.3)
            self.assertEqual(result['cost_by_reason']['input_changed']['compiler_cpu_seconds'], 1.3)
            self.assertNotIn('SECRET', json.dumps(result))
            self.assertEqual(metrics.summarize(b'bad record\n')['malformed_records'], 1)

    def test_missing_and_full_observation_files_cannot_fail_compilation(self):
        with tempfile.TemporaryDirectory() as temporary:
            path = Path(temporary) / 'stats'
            with mock.patch.dict(os.environ, SEEDDESK_COMPILER_CACHE_STATS=str(path)):
                metrics.emit('hit')
                self.assertFalse(path.exists())
                atomic_file.write_bytes(path, b'x' * metrics.MAX_BYTES)
                metrics.emit('hit')
                self.assertEqual(path.stat().st_size, metrics.MAX_BYTES)
                self.assertTrue(metrics.summarize(b' '*(metrics.MAX_BYTES+1))['truncated'])

    def test_compiler_timestamps_after_ten_days_of_uptime_stay_learnable(self):
        # The wrapper records time.monotonic() itself: on a machine up for more
        # than ten days every compilation starts past 864000 s.
        uptime = 11 * 86400.0
        with tempfile.TemporaryDirectory() as temporary:
            stats = Path(temporary) / 'stats'
            stats.touch()
            with mock.patch.dict(os.environ, {'SEEDDESK_COMPILER_CACHE_STATS': str(stats)}):
                metrics.emit('compiled', 'cold', {'compiler': 10.0}, (), 9.0, 'path', compiler_peak=3 << 30,
                             compiler_started=uptime, compiler_ended=uptime + 10.0)
                metrics.emit('compiled', 'cold', {'compiler': 5.0}, (), 4.0, 'registry', compiler_peak=1 << 30,
                             compiler_started=uptime + 5.0, compiler_ended=uptime + 10.0)
            evidence = metrics.summarize(stats.read_bytes())
            self.assertEqual(evidence['malformed_records'], 0,
                             'a compilation after ten days of uptime was read as malformed')
            self.assertEqual(evidence['concurrent_compiler_peak_bytes']['bytes'], 4 << 30)
            path = metrics.begin_job_report({'SEEDDESK_JOB_OUTPUT_DIRECTORY': temporary})
            metrics.finish_job_report(path, evidence, 0)
            self.assertEqual(metrics.observed_cache_state(metrics.read_job_reports(temporary)), 'cold')
        # Timestamps keep their own checks, and a rejected one adds nothing.
        valid = dict(kind='compiled', reason='cold', seconds={'compiler': 1.0}, changed=[],
                     compiler_cpu_seconds=1.0, compiler_peak_bytes=1 << 30)
        for started in (-1.0, 'now', True, 10**400):
            with self.subTest(started=started):
                result = metrics.summarize(json.dumps(valid | {'compiler_started': started,
                                                               'compiler_ended': uptime}).encode())
                self.assertEqual((result['malformed_records'], result['counts']), (1, {}))

    def test_malformed_diagnostics_are_discarded_without_partial_counts(self):
        valid = dict(kind='compiled', reason='cold', seconds={'compiler':1.0},
                     changed=[], compiler_cpu_seconds=1.0)
        records = [None, [], valid | {'seconds': []}, valid | {'changed': [{}]},
                   valid | {'compiler_cpu_seconds':float('inf')},
                   valid | {'seconds':{'compiler':-1}},
                   valid | {'compiler_cpu_seconds':10**1000}]
        encoded = '\n'.join(json.dumps(row) for row in records).encode() + b'\n' + b'['*2000
        result = metrics.summarize(encoded)
        self.assertEqual(result['malformed_records'], len(records)+1)
        self.assertEqual(result['counts'], {})
        self.assertEqual(result['cost_by_reason'], {})
