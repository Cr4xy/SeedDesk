from __future__ import annotations

import json
import os
from pathlib import Path
import subprocess
import sys
import shutil
import tempfile
import unittest
from unittest.mock import patch

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / 'scripts'))
import app_frames as frames
import app_location
import atomic_file
from process_scope import CommandCancelled
from pool_host_stand_in import fixture_run  # noqa: E402

CARGO = r'''#!/usr/bin/python3
import json, os, pathlib, struct, sys, zlib
args = sys.argv[1:]
manifest = pathlib.Path(args[args.index('--manifest-path') + 1])
root = pathlib.Path(__file__).resolve().parents[1]
repo = json.loads(pathlib.Path(os.environ['SEEDDESK_APP_REPOSITORIES']).read_text())['repositories'][0]
assert pathlib.Path(repo['checkout']) == manifest.parent.parent
assert (root / 'app-repositories' / repo['name']).resolve() == manifest.parent.parent
assert pathlib.Path(os.environ['CARGO_TARGET_DIR']).is_relative_to(root)
assert sys.stdin.read() == ''
assert 'SEEDDESK_PROOF_STORE' not in os.environ
output = pathlib.Path(os.environ['SEEDDESK_APP_FRAME_DIR'])
shared = '-p' in args
value = 0 if shared else int((manifest.parent / 'pixel').read_text())
value += int((root / 'shade').read_text())
if (manifest.parent / 'fail').exists():
    print('fixture unit failed')
    sys.exit(17)
pixels = bytearray([10, 20, 30, 255] * 12)
pixels[(1 * 4 + 2) * 4] += value
if (manifest.parent / 'variable').exists() and 'run-2' in output.parts:
    pixels[0] += 1
if (manifest.parent / 'count-variable').exists() and 'run-1' in output.parts:
    sys.exit(0)
def chunk(kind, payload):
    return struct.pack('>I', len(payload)) + kind + payload + struct.pack('>I', zlib.crc32(kind + payload))
rows = b''.join(b'\0' + pixels[y*16:(y+1)*16] for y in range(3))
file = b'\x89PNG\r\n\x1a\n' + chunk(b'IHDR', struct.pack('>IIBBBBB',4,3,8,6,0,0,0)) + chunk(b'IDAT',zlib.compress(rows)) + chunk(b'IEND',b'')
p = output / 'paint.tests.window-01-4x3@1.png'
t = p.with_name(p.name + '.new')
t.write_bytes(file)
t.replace(p)
'''


class AppFramesTests(unittest.TestCase):
    def setUp(self):
        temporary = tempfile.TemporaryDirectory(prefix='app-frames-')
        self.addCleanup(temporary.cleanup)
        self.directory = Path(temporary.name)
        self.root, self.repo = self.directory / 'SeedDesk', self.directory / 'garden'
        self.root.mkdir()
        (self.root / 'scripts').mkdir()
        atomic_file.write_text(self.root / 'scripts/cargo.sh', CARGO)
        (self.root / 'scripts/cargo.sh').chmod(0o755)
        atomic_file.write_text(self.root / '.gitignore', '/target/\n/.artifacts/\n/app-repositories/\n')
        atomic_file.write_text(self.root / 'shade', '0')
        self.seeddesk_base = self.commit(self.root)
        self.repo.mkdir()
        atomic_file.write_text(self.repo / '.gitignore', '/target/\n/.artifacts/\n')
        self.app('changed')
        self.app('same')
        self.base = self.commit(self.repo)
        self.repository = app_location.HostRepository('garden', self.repo)

    def app(self, name):
        app = self.repo / name
        app.mkdir()
        atomic_file.write_text(app / 'seeddesk-app.toml', f'id = "{name}"\n')
        atomic_file.write_text(app / 'Cargo.toml', f'[package]\nname = "{name}"\nversion = "0.1.0"\n')
        atomic_file.write_text(app / 'pixel', '0')
        atomic_file.write_text(app / 'TestJobDefinitions.json', json.dumps({'standard_jobs': {
            'uses': ['seeddesk-app-commons'], 'unit': ['--all-targets', '-p seeddesk-app-commons']}}))

    def commit(self, root):
        if not (root / '.git').exists():
            subprocess.run(['git', 'init', '-q', '--template=', str(root)], check=True)
        subprocess.run(['git', '-C', str(root), 'add', '.'], check=True)
        subprocess.run(['git', '-C', str(root), '-c', 'user.name=Fixture', '-c', 'user.email=fixture@example.invalid',
                        '-c', 'commit.gpgsign=false', 'commit', '-qm', 'fixture'], check=True)
        return frames.git(root, 'rev-parse', 'HEAD')

    def run_frames(self, apps=None, seeddesk=None):
        output = frames.run(self.root, self.repository, self.base, apps or [], seeddesk)
        document = json.loads((output / 'summary.json').read_text())
        self.assertEqual(document['status'], 'complete')
        self.assertFalse(document['accepted'])
        self.assertEqual(list((self.root / 'target/app-frame-checkouts').iterdir()), [])
        return output, {app['app']: app for app in document['apps']}, document

    def test_focused_frame_commands_compare_and_report_the_base_at_their_own_start(self):
        # Only this ref reaches the requested app baseline when submitted.
        frames.git(self.repo, 'switch', '-c', 'comparison-base')
        atomic_file.write_text(self.repo / 'changed/pixel', '4')
        requested_app = self.commit(self.repo)
        frames.git(self.repo, 'switch', '-')
        self.app('unselected')
        from gate_script_fixture import copy_gate_scripts
        copy_gate_scripts(self.root, "focused.sh", "app_frames.py", stand_ins=("cargo.sh",))
        shutil.copy2(ROOT / "scripts/account.mk", self.root / "Makefile")
        frames.git(self.root, 'branch', 'comparison-base', self.seeddesk_base)
        atomic_file.write_text(self.root / 'shade', '2')
        seeddesk_after = self.commit(self.root)
        atomic_file.write_text(self.repo / 'changed/pixel', '1')
        app_after = self.commit(self.repo)
        inventory = self.directory / 'repositories.json'
        atomic_file.write_text(inventory, json.dumps({'schema': 1, 'repositories': [
            {'name': self.repository.name, 'checkout': str(self.repo)}]}))
        retained = self.directory / 'command'
        client = self.directory / 'record-command'
        atomic_file.write_text(client, '#!/bin/sh\n[ "$1" = --seeddesk-mutator-focused-command-client ] || exit 2\n'
                               'printf %s "$2" > "$RETAINED_COMMAND.new" && mv -- "$RETAINED_COMMAND.new" "$RETAINED_COMMAND"\n')
        client.chmod(0o755)
        env = {'PATH': '/usr/bin:/bin', 'HOME': str(self.directory), 'LANG': 'C.UTF-8',
               app_location.HOST_REPOSITORIES_ENVIRONMENT: str(inventory)}
        assignments = 'REPO=garden APPS="changed same" AGAINST=comparison-base SEEDDESK_AGAINST=comparison-base'
        for command in (f'make app-frames {assignments}', f'make -s app-frames {assignments}',
                        f'make app-frames {assignments} --no-print-directory'):
            with self.subTest(command=command):
                output = self.root / frames.STORE / self.repository.name
                if output.exists():
                    shutil.rmtree(output)
                frames.git(self.root, 'branch', '-f', 'comparison-base', self.seeddesk_base)
                frames.git(self.repo, 'branch', '-f', 'comparison-base', requested_app)
                fixture_run(['make', '--no-print-directory', 'focused', 'CMD=' + command], cwd=self.root, check=True,
                            env={**env, 'RETAINED_COMMAND': str(retained), 'SEEDDESK_MUTATOR_WORKTREE': str(self.root),
                                 'SEEDDESK_MUTATOR_BUILD_SOCKET': 'fixture', 'SEEDDESK_MUTATOR_BUILD_CREDENTIAL': 'fixture',
                                 'SEEDDESK_MUTATOR_BUILD_CLIENT': str(client)})
                frames.git(self.root, 'branch', '-f', 'comparison-base', seeddesk_after)
                frames.git(self.repo, 'branch', '-f', 'comparison-base', app_after)
                fixture_run(['/bin/sh', '-c', retained.read_text()], cwd=self.root, env=env, check=True)
                summary, = output.glob('*/summary.json')
                document = json.loads(summary.read_text())
                self.assertEqual([document['sources']['before'][key]['commit'] for key in ('repository', 'seeddesk')],
                                 [app_after, seeddesk_after], 'the comparison used a base from before its own start')
                self.assertEqual({entry['app'] for entry in document['apps']}, {'changed', 'same'})

    def test_frame_comparison_keeps_and_reports_bases_that_move_during_snapshot(self):
        for checkout in (self.root, self.repo):
            frames.git(checkout, 'branch', 'comparison-base', 'HEAD')
        atomic_file.write_text(self.root / 'shade', '2')
        seeddesk_after = self.commit(self.root)
        atomic_file.write_text(self.repo / 'changed/pixel', '1')
        app_after = self.commit(self.repo)
        snapshot = frames.snapshot

        def move_bases_then_snapshot(*args):
            frames.git(self.root, 'branch', '-f', 'comparison-base', seeddesk_after)
            frames.git(self.repo, 'branch', '-f', 'comparison-base', app_after)
            return snapshot(*args)

        with patch.object(frames, 'snapshot', side_effect=move_bases_then_snapshot):
            output = frames.run(self.root, self.repository, 'comparison-base', ['changed'], 'comparison-base')
        document = json.loads((output / 'summary.json').read_text())
        before = document['sources']['before']
        self.assertEqual([before[key]['commit'] for key in ('repository', 'seeddesk')], [self.base, self.seeddesk_base])
        self.assertEqual(document['apps'][0]['status'], 'differing')

    def test_real_child_compares_one_pixel_and_identical_app_without_touching_worktrees(self):
        atomic_file.write_text(self.repo / 'changed/pixel', '1')
        head = self.commit(self.repo)
        status = frames.git(self.repo, 'status', '--porcelain')
        output, apps, document = self.run_frames()
        self.assertEqual(apps['changed']['status'], 'differing')
        changed = next(row for row in apps['changed']['frames'] if row['provenance']['scope'] == 'app')
        self.assertEqual(changed['changed_pixels'], 1)
        self.assertEqual(changed['bbox'], [2, 1, 3, 2])
        self.assertEqual(changed['regions'], [{'changed_pixels': 1, 'bbox': [2, 1, 3, 2]}])
        self.assertEqual(changed['test'], 'paint.tests.window')
        self.assertTrue(Path(changed['difference']).is_file())
        self.assertTrue(Path(changed['side_by_side']).is_file())
        self.assertEqual(apps['same']['status'], 'identical')
        self.assertEqual(apps['same']['shared_frames'], 1)
        self.assertEqual(len(apps['same']['frames']), 2, 'same-named shared frames cannot overwrite the app')
        self.assertEqual(frames.git(self.repo, 'rev-parse', 'HEAD'), head)
        self.assertEqual(frames.git(self.repo, 'status', '--porcelain'), status)
        self.assertEqual(document['sources']['before']['repository']['commit'], self.base)
        self.assertNotEqual(document['sources']['before']['repository']['sha256'], document['sources']['after']['repository']['sha256'])
        self.assertIn('changed.html', (output / 'index.html').read_text())
        self.assertEqual(len(list((output / 'logs').glob('*.log'))), 16)

    def test_dirty_frame_sources_are_refused_before_any_comparison(self):
        for name, checkout, path in [('SeedDesk', self.root, 'shade'), ('garden', self.repo, 'same/pixel')]:
            with self.subTest(repository=name):
                atomic_file.write_text(checkout / path, '1')
                atomic_file.write_text(checkout / 'aaa', 'untracked')
                try:
                    with patch.object(frames, 'supervise', side_effect=AssertionError('started a dirty comparison')), \
                         self.assertRaises((ValueError, RuntimeError)) as failure:
                        frames.run(self.root, self.repository, self.base, ['same'], self.seeddesk_base)
                    self.assertEqual(str(failure.exception), f'Commit your changes before starting this run: {name} '
                                     'has 2 uncommitted or untracked files, the first is aaa.')
                    self.assertFalse((self.root / frames.STORE).exists())
                finally:
                    atomic_file.write_text(checkout / path, '0')
                    (checkout / 'aaa').unlink()

    def test_queued_comparison_refuses_a_moved_clean_commit_before_writing_output(self):
        atomic_file.write_text(self.repo / 'changed/pixel', '1')
        self.commit(self.repo)
        with self.assertRaisesRegex(ValueError, 'revision changed while this comparison waited'):
            frames.run(self.root, self.repository, self.base, ['same'], None, expected=(self.seeddesk_base, self.base))
        self.assertFalse((self.root / frames.STORE).exists())

    def test_editing_original_sources_during_capture_changes_neither_snapshot(self):
        original = frames.supervise
        def child(*args, **kwargs):
            atomic_file.write_text(self.repo / 'same/pixel', '7')
            atomic_file.write_text(self.root / 'shade', '3')
            return original(*args, **kwargs)
        with patch.object(frames, 'supervise', side_effect=child):
            _, apps, _ = self.run_frames(['same'])
        self.assertEqual(apps['same']['status'], 'identical')
        self.assertEqual((self.repo / 'same/pixel').read_text(), '7')
        self.assertEqual((self.root / 'shade').read_text(), '3')

    def test_explicit_seeddesk_revision_and_default_same_committed_seeddesk(self):
        atomic_file.write_text(self.root / 'shade', '2')
        self.commit(self.root)
        _, apps, document = self.run_frames(['same'])
        self.assertEqual(apps['same']['status'], 'identical')
        self.assertEqual(document['sources']['before']['seeddesk']['sha256'], document['sources']['after']['seeddesk']['sha256'])
        _, apps, document = self.run_frames(['same'], self.seeddesk_base)
        self.assertEqual(apps['same']['status'], 'differing')
        self.assertEqual(document['sources']['before']['seeddesk']['source'], 'commit')

    def test_observed_variation_is_flagged_without_hiding_revision_difference(self):
        atomic_file.write_text(self.repo / 'changed/pixel', '1')
        (self.repo / 'changed/variable').touch()
        (self.repo / 'same/variable').touch()
        self.commit(self.repo)
        _, apps, _ = self.run_frames()
        self.assertEqual(apps['same']['status'], 'variable')
        self.assertEqual(apps['changed']['status'], 'differing')
        row = next(row for row in apps['changed']['frames'] if row['provenance']['scope'] == 'app')
        self.assertEqual(row['changed_pixels'], 1)
        self.assertTrue(row['variation_observed'])
        self.assertEqual(row['variation']['after']['bbox'], [0, 0, 1, 1])

    def test_frames_present_only_in_second_capture_are_variable(self):
        (self.repo / 'same/count-variable').touch()
        self.commit(self.repo)
        _, apps, _ = self.run_frames(['same'])
        self.assertEqual(apps['same']['status'], 'differing')
        row = next(row for row in apps['same']['frames'] if row['provenance']['scope'] == 'app')
        self.assertEqual(row['status'], 'only-before')
        self.assertEqual(row['variation']['after']['status'], 'only-after')

    def test_added_removed_apps_and_empty_capture_are_explicit(self):
        shutil.rmtree(self.repo / 'changed')
        self.app('added')
        (self.repo / 'same/count-variable').touch()
        self.commit(self.repo)
        _, apps, _ = self.run_frames()
        self.assertEqual(apps['changed']['counts'], {'only-before': 1})
        self.assertEqual(apps['added']['counts'], {'only-after': 1})
        self.assertIn('added', apps)

    def test_an_app_identifier_may_start_with_a_digit(self):
        self.app('3d-shapes')
        self.commit(self.repo)
        for apps in (None, ['3d-shapes']):
            _, compared, _ = self.run_frames(apps)
            self.assertEqual(compared['3d-shapes']['counts'], {'only-after': 1})

    def test_failed_unit_retains_log_and_reports_incomplete_without_acceptance(self):
        (self.repo / 'same/fail').touch()
        self.commit(self.repo)
        with self.assertRaisesRegex(ValueError, 'exit 17'):
            self.run_frames(['same'])
        output = next((self.root / frames.STORE / 'garden').iterdir())
        report = json.loads((output / 'summary.json').read_text())
        self.assertEqual(report['status'], 'incomplete')
        self.assertIn('exit 17', report['error'])
        self.assertIn('fixture unit failed', ''.join(p.read_text() for p in (output / 'logs').glob('*.log')))
        self.assertTrue((output / 'index.html').exists())
        self.assertEqual(list((self.root / 'target/app-frame-checkouts').iterdir()), [])

    def test_cancelled_child_retains_partial_frames_and_cleans_checkouts(self):
        def child(*args, **kwargs):
            output = Path(kwargs['environment']['SEEDDESK_APP_FRAME_DIR'])
            frames.Image(1, 1, bytes([1, 2, 3, 255])).write(output / 'partial.png')
            raise CommandCancelled(15)
        with patch.object(frames, 'supervise', side_effect=child):
            with self.assertRaises(CommandCancelled):
                self.run_frames(['same'])
        output = next((self.root / frames.STORE / 'garden').iterdir())
        self.assertEqual(len(list((output / 'captures').rglob('partial.png'))), 1)
        self.assertEqual(json.loads((output / 'summary.json').read_text())['status'], 'incomplete')
        self.assertEqual(list((self.root / 'target/app-frame-checkouts').iterdir()), [])

    def test_missing_app_frames_never_claims_identity_from_shared_frames(self):
        output = self.directory / 'output'
        key = 'shared'
        for side in ['before', 'after']:
            for run in [1, 2]:
                target = output / 'captures' / side / 'same' / f'run-{run}' / key
                target.mkdir(parents=True)
                frames.Image(1, 1, bytes([1, 2, 3, 255])).write(target / 'same.png')
        app = frames.compare_app(output, 'same', {key: {'scope': 'shared'}})
        self.assertEqual(app['status'], 'no-app-frames')
        self.assertEqual(app['shared_frames'], 1)

    def test_provenance_refuses_mixed_packages_and_preserves_explicit_targets(self):
        directory = self.repo / 'same'
        for invocation in ['--workspace', '-p same -p seeddesk-app-commons', '-p', '--bin']:
            with self.assertRaises(ValueError):
                frames.selection(directory, invocation)
        shared = frames.selection(directory, '-pseeddesk-app-commons --lib')
        self.assertEqual(shared['scope'], 'shared')
        self.assertEqual(shared['targets'], ['lib'])
        app = frames.selection(directory, '--package=same --bin=same')
        self.assertEqual(app['packages'], ['same'])
        self.assertEqual(app['targets'], ['bin:same'])

    def test_invalid_revisions_are_refused_before_creating_artifacts(self):
        for revision in ['does-not-exist', '--help', '../elsewhere', 'HEAD\n']:
            with self.assertRaises(ValueError):
                frames.run(self.root, self.repository, revision, [], None)
        self.assertFalse((self.root / frames.STORE).exists())

    def test_commit_snapshot_uses_only_files_at_the_named_revision(self):
        atomic_file.write_text(self.repo / 'untracked', 'draft')
        subprocess.run(['git', '-C', str(self.repo), 'rm', '-q', 'same/pixel'], check=True)
        destination = self.directory / 'snapshot'
        frames.snapshot(self.repo, destination, self.base)
        self.assertFalse((destination / 'untracked').exists())
        self.assertEqual((destination / 'same/pixel').read_text(), '0')
        self.assertTrue((self.repo / 'untracked').exists())

    def test_symlinks_are_refused_instead_of_reaching_live_source(self):
        (self.repo / 'escape').symlink_to(self.root)
        head = self.commit(self.repo)
        with self.assertRaisesRegex(ValueError, 'Unsupported committed source entry: escape'):
            frames.snapshot(self.repo, self.directory / 'snapshot', head)

    def test_rgba_rgb_and_alpha_changes_size_and_connected_regions(self):
        a = frames.Image(4, 3, bytes([10, 20, 30, 255] * 12))
        for channel in range(4):
            pixels = bytearray(a.pixels)
            pixels[(1 * 4 + 2) * 4 + channel] -= 1
            diff, _ = frames.pixel_difference(a, frames.Image(4, 3, pixels))
            self.assertEqual((diff['changed_pixels'], diff['bbox']), (1, [2, 1, 3, 2]))
        pixels = bytearray(a.pixels)
        for x, y in [(0, 0), (2, 0), (0, 1), (1, 1), (2, 1), (3, 2)]:
            pixels[(y * 4 + x) * 4] += 1
        diff, _ = frames.pixel_difference(a, frames.Image(4, 3, pixels))
        self.assertEqual(diff['changed_pixels'], 6)
        self.assertEqual(sorted(r['changed_pixels'] for r in diff['regions']), [1, 5])
        diff, _ = frames.pixel_difference(a, frames.Image(2, 1, a.pixels[:8]))
        self.assertEqual(diff['changed_pixels'], 10)
        self.assertEqual(diff['bbox'], [0, 0, 4, 3])

    def test_equal_sources_expose_cross_capture_variation_even_if_each_pair_matches(self):
        output = self.directory / 'output'
        for side, red in [('before', 1), ('after', 2)]:
            for run in [1, 2]:
                target = output / 'captures' / side / 'same' / f'run-{run}' / 'app'
                target.mkdir(parents=True)
                frames.Image(1, 1, bytes([red, 2, 3, 255])).write(target / 'same.png')
        app = frames.compare_app(output, 'same', {'app': {'scope': 'app'}}, same_sources=True)
        self.assertEqual(app['status'], 'variable')
        self.assertEqual(app['counts'], {'differing': 1}, 'exact cross-capture differences stay visible')
        row = app['frames'][0]
        self.assertEqual(list(row['variation']), ['same-sources'])
        self.assertEqual(row['variation']['same-sources']['bbox'], [0, 0, 1, 1])

    def test_connected_regions_cover_small_masks_without_duplicates(self):
        before = frames.Image(3, 3, bytes([10, 20, 30, 255] * 9))
        for mask in range(512):
            remaining = {(n % 3, n // 3) for n in range(9) if mask & (1 << n)}
            pixels = bytearray(before.pixels)
            for x, y in remaining:
                pixels[(y * 3 + x) * 4] += 1
            expected = []
            while remaining:
                cluster, todo = set(), [remaining.pop()]
                while todo:
                    x, y = todo.pop()
                    cluster.add((x, y))
                    for neighbour in [(x-1, y), (x+1, y), (x, y-1), (x, y+1)]:
                        if neighbour in remaining:
                            remaining.remove(neighbour)
                            todo.append(neighbour)
                expected.append((len(cluster), (min(x for x, y in cluster), min(y for x, y in cluster),
                                               max(x for x, y in cluster)+1, max(y for x, y in cluster)+1)))
            diff, _ = frames.pixel_difference(before, frames.Image(3, 3, pixels))
            actual = [(r['changed_pixels'], tuple(r['bbox'])) for r in diff['regions']]
            self.assertEqual(sorted(actual), sorted(expected), mask)
            self.assertEqual(sum(count for count, box in actual), mask.bit_count())

    def test_make_target_passes_app_list_and_independent_seeddesk_revision(self):
        target = self.directory / 'make-fixture'
        (target / 'scripts').mkdir(parents=True)
        atomic_file.write_text(target / 'scripts/app_frames.py', 'import json, sys; print(json.dumps(sys.argv[1:]))')
        result = fixture_run(['make', '--no-print-directory', '-f', str(ROOT / 'scripts/account.mk'),
            'app-frames', 'REPO=garden', 'APPS=changed same', 'AGAINST=HEAD~1', 'SEEDDESK_AGAINST=HEAD~2'],
            cwd=target, stdin=subprocess.DEVNULL, capture_output=True, text=True, check=True)
        arguments = json.loads(result.stdout.splitlines()[-1])
        self.assertEqual(arguments, ['--repository', 'garden', '--against', 'HEAD~1', '--apps', 'changed same',
                                     '--seeddesk-against', 'HEAD~2'])

    def test_identical_pngs_skip_decoder_and_difference_encoding(self):
        path = self.directory / 'same.png'
        frames.Image(1, 1, bytes([1, 2, 3, 255])).write(path)
        with patch.object(frames.Image, 'read', side_effect=AssertionError('unnecessary decode')):
            self.assertEqual(frames.compare_files(path, path, self.directory / 'diff')['status'], 'identical')
        self.assertFalse((self.directory / 'diff.diff.png').exists())


if __name__ == '__main__':
    unittest.main()
