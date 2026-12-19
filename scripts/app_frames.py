#!/usr/bin/env python3
"""Compare a host-named asset repository's unit frames with a local revision.

Disposable source snapshots leave both original worktrees free for editing.
Two runs per side expose observed variation, without establishing determinism.
This diagnostic reads and writes no Test Job proof or acceptance.
"""
from __future__ import annotations

import argparse
from collections import Counter
import hashlib
import html
import json
import os
from pathlib import Path
import re
import shlex
import shutil
import stat
import sys
import tempfile
import tomllib
import uuid

import app_location
import atomic_file
from focused_vm_revision import git
from process_scope import command_main, supervise
from style_gallery import Image, PIXEL_LIMIT, side_by_side
from test_job_apps import unit_invocations


class DirtyDiagnosticSource(RuntimeError):
    """A source tree holds uncommitted changes where an exact commit is required."""


def clean_commit(name: str, checkout: Path, *, closing: bool = False) -> str:
    from test_job_model import ModelError, git as git_bytes

    try:
        status = git_bytes(checkout, "status", "--porcelain=v1", "-z", "--untracked-files=all",
                           "--ignore-submodules=none")
    except (ModelError, OSError) as error:
        raise ValueError(f"Could not inspect the {name} checkout: {error}") from error
    if status:
        records = iter(status.rstrip(b"\0").split(b"\0"))
        paths_found = []
        for record in records:
            paths_found.append(record[3:])
            if b"R" in record[:2] or b"C" in record[:2]:
                next(records)
        first_path = os.fsdecode(min(paths_found))
        if not first_path.isprintable():
            first_path = ascii(first_path)
        if closing:
            raise DirtyDiagnosticSource(
                f"This run has no verdict because {first_path} is uncommitted or untracked in the {name} checkout."
            )
        raise DirtyDiagnosticSource(
            f"Commit your changes before starting this run: {name} has {len(paths_found)} "
            f"uncommitted or untracked files, the first is {first_path}."
        )
    try:
        return git_bytes(checkout, "rev-parse", "--verify", "HEAD^{commit}").decode("ascii").strip()
    except (ModelError, OSError) as error:
        raise ValueError(
            f"Could not read the current commit of the {name} checkout. Check that it has a commit and try again."
        ) from error

ROOT = Path(__file__).resolve().parents[1]
STORE = Path('.artifacts/app-frames')
GENERATED = ('target', '.artifacts', 'app-repositories', 'tests/vm/artifacts', 'tests/vm/cache')
FRAME_NAME = re.compile(r'(.+)-([0-9]+)-([0-9]+)x([0-9]+)@([0-9]+)\.png\Z')
REGION_LIMIT = 128


def resolve(root: Path, revision: str) -> str:
    if not revision or len(revision) > 256 or any(ord(c) < 32 for c in revision):
        raise ValueError('A revision must name a local reachable commit')
    try:
        commit = git(root, 'rev-parse', '--verify', '--end-of-options', revision + '^{commit}')
        if not re.fullmatch(r'[0-9a-f]{40}', commit):
            raise ValueError('not an exact commit')
        if not git(root, 'for-each-ref', '--format=%(refname)', '--contains=' + commit):
            git(root, 'merge-base', '--is-ancestor', commit, 'HEAD')
        return commit
    except ValueError as error:
        raise ValueError(f'{root}: revision {revision!r} is not a local reachable commit: {error}') from error


def generated(name: str) -> bool:
    return any(name == prefix or name.startswith(prefix + '/') for prefix in GENERATED)


def paths(root: Path) -> list[str]:
    return sorted(set(name for name in git(root, 'ls-files', '-z', '--cached', '--others',
                                          '--exclude-standard').split('\0') if name and not generated(name)))


def regular(root: Path, name: str) -> Path:
    path = root / name
    if Path(name).is_absolute() or '..' in Path(name).parts:
        raise ValueError(f'Unsupported source path: {name}')
    if any(parent.is_symlink() for parent in [path, *path.parents] if parent != root and parent.is_relative_to(root)):
        raise ValueError(f'Source snapshots support regular files only: {path}')
    if not stat.S_ISREG(path.lstat().st_mode):
        raise ValueError(f'Source snapshots support regular files only: {path}')
    return path


def snapshot(root: Path, destination: Path, commit: str) -> dict:
    """Private Git metadata borrows objects; no source index, refs or files change."""
    for entry in filter(None, git(root, 'ls-tree', '-rz', '--full-tree', commit).split('\0')):
        metadata, name = entry.split('\t', 1)
        if metadata.split()[0] not in ('100644', '100755') or generated(name):
            raise ValueError(f'Unsupported committed source entry: {name}')
    objects = git(root, 'rev-parse', '--path-format=absolute', '--git-path', 'objects')
    destination.mkdir()
    git(destination, 'init', '--quiet', '--template=', '--initial-branch=diagnostic')
    atomic_file.write_text(destination / '.git/objects/info/alternates', objects + '\n')
    git(destination, 'checkout', '--quiet', '--detach', commit)
    digest = hashlib.sha256()
    for name in paths(destination):
        path = destination / name
        if not path.exists():
            continue
        path = regular(destination, name)
        digest.update(name.encode() + b'\0' + str(path.stat().st_mode & 0o777).encode() + b'\0')
        digest.update(hashlib.sha256(path.read_bytes()).digest())
    return {'commit': commit, 'source': 'commit', 'sha256': digest.hexdigest()}


def selection(directory: Path, invocation: str) -> dict:
    package = tomllib.loads((directory / 'Cargo.toml').read_text()).get('package', {}).get('name')
    uses = json.loads((directory / 'TestJobDefinitions.json').read_text())['standard_jobs'].get('uses', [])
    words, selected, targets = shlex.split(invocation), [], []
    for i, word in enumerate(words):
        if word in ('-p', '--package'):
            if i + 1 == len(words):
                raise ValueError(f'{directory}: {invocation!r} has no package after {word}')
            selected.append(words[i + 1])
        elif word.startswith('--package='):
            selected.append(word.partition('=')[2])
        elif word.startswith('-p'):
            selected.append(word[2:])
        elif word == '--workspace':
            raise ValueError(f'{directory}: unit invocation {invocation!r} needs explicit packages for frame provenance')
        elif word in ('--bin', '--test', '--example', '--bench'):
            if i + 1 == len(words):
                raise ValueError(f'{directory}: {invocation!r} has no target after {word}')
            targets.append(word[2:] + ':' + words[i + 1])
        elif any(word.startswith(option + '=') for option in ('--bin', '--test', '--example', '--bench')):
            targets.append(word[2:].replace('=', ':', 1))
        elif word in ('--lib', '--bins', '--tests', '--examples', '--benches', '--all-targets'):
            targets.append(word[2:])
    if not selected:
        if not isinstance(package, str):
            raise ValueError(f'{directory}: unit invocation {invocation!r} has no explicit package')
        selected = [package]
    if len(selected) != 1 or any(not re.fullmatch(r'[A-Za-z0-9_-]+', name) for name in selected):
        raise ValueError(f'{directory}: {invocation!r} needs one explicit package per invocation for frame provenance')
    return {'packages': selected, 'targets': targets or ['default-targets'],
            'scope': 'shared' if all(name in uses and name != package for name in selected) else 'app',
            'invocation': invocation}


def capture(seeddesk: Path, repository: app_location.HostRepository, identifier: str,
            side: str, run: int, output: Path, environment: dict) -> dict:
    directory = repository.checkout / identifier
    selections = {}
    for invocation in unit_invocations(directory):
        provenance = selection(directory, invocation)
        key = hashlib.sha256(invocation.encode()).hexdigest()[:16]
        selections[key] = provenance
        local = seeddesk / '.artifacts/app-frames' / identifier / f'run-{run}' / key
        local.mkdir(parents=True)
        env = dict(environment, SEEDDESK_APP_FRAME_DIR=str(local),
                   CARGO_TARGET_DIR=str(seeddesk / 'target/app-frames' / identifier))
        command = [str(seeddesk / 'scripts/cargo.sh'), '--manifest-path', str(directory / 'Cargo.toml'),
                   '--target-dir', env['CARGO_TARGET_DIR'], 'test', '--release', '--locked', *shlex.split(invocation)]
        log = output / 'logs' / f'{side}-{identifier}-{run}-{key}.log'
        log.parent.mkdir(parents=True, exist_ok=True)
        print(f'{side}/{identifier}, run {run}: {invocation}', flush=True)
        with log.open('w') as stream:  # atomic-write: exempt live diagnostic log is streamed while the child runs
            def printed(text):
                stream.write(text)
                stream.flush()
                print(text, end='', flush=True)
            try:
                result = supervise(command, cwd=seeddesk, environment=env, output=printed, merge_stderr=True)
            finally:
                # Keep partial pictures even when cancellation stops the child.
                destination = output / 'captures' / side / identifier / f'run-{run}' / key
                destination.parent.mkdir(parents=True, exist_ok=True)
                shutil.move(str(local), str(destination))
        if result.exit_code:
            raise ValueError(f'{side}/{identifier} run {run} failed (exit {result.exit_code}); see {log}')
    return selections


def pixel_difference(before: Image, after: Image) -> tuple[dict, Image]:
    """All RGBA channels count. Regions are four-connected changed pixels."""
    width, height = max(before.width, after.width), max(before.height, after.height)
    if width * height > PIXEL_LIMIT:
        raise ValueError('frame difference exceeds the pixel bound')
    pixels = bytearray(b'\0\0\0\xff' * (width * height))
    count, bbox, previous, regions, region_count = 0, None, [], [], 0

    def finish(component):
        nonlocal region_count
        region_count += 1
        if len(regions) < REGION_LIMIT:
            regions.append({'changed_pixels': component['count'], 'bbox': component['bbox']})

    for y in range(height):
        row_a = before.pixels[y * before.width * 4:(y + 1) * before.width * 4] if y < before.height else b''
        row_b = after.pixels[y * after.width * 4:(y + 1) * after.width * 4] if y < after.height else b''
        spans, start = [], None
        if row_a != row_b:
            for x in range(width):
                a, b = row_a[x * 4:x * 4 + 4], row_b[x * 4:x * 4 + 4]
                if a != b:
                    count += 1
                    bbox = [x, y, x + 1, y + 1] if bbox is None else [min(bbox[0], x), min(bbox[1], y), max(bbox[2], x + 1), y + 1]
                    at = (y * width + x) * 4
                    pixels[at:at + 4] = bytes([255, 40, 140, 255]) if not a or not b else bytes([max(abs(a[c] - b[c]), 32) for c in range(3)] + [255])
                    if start is None:
                        start = x
                elif start is not None:
                    spans.append((start, x))
                    start = None
            if start is not None:
                spans.append((start, width))
        current = []
        for left, right in spans:
            neighbours = {id(c): c for a, b, c in previous if a < right and left < b}
            component = {'bbox': [left, y, right, y + 1], 'count': right - left}
            for other in neighbours.values():
                component['count'] += other['count']
                box = other['bbox']
                component['bbox'] = [min(component['bbox'][0], box[0]), min(component['bbox'][1], box[1]), max(component['bbox'][2], box[2]), y + 1]
            previous = [(a, b, component if id(c) in neighbours else c) for a, b, c in previous]
            current = [(a, b, component if id(c) in neighbours else c) for a, b, c in current]
            current.append((left, right, component))
        active = {id(c) for _, _, c in current}
        for identity, component in {id(c): c for _, _, c in previous}.items():
            if identity not in active:
                finish(component)
        previous = current
    for component in {id(c): c for _, _, c in previous}.values():
        finish(component)
    return {'changed_pixels': count, 'bbox': bbox, 'regions': regions,
            'region_count': region_count, 'regions_truncated': region_count > REGION_LIMIT}, Image(width, height, pixels)


def compare_files(before: Path | None, after: Path | None, destination: Path) -> dict:
    if before is None and after is None:
        return {'status': 'absent'}
    if before is None or after is None:
        return {'status': 'only-after' if before is None else 'only-before'}
    if before.read_bytes() == after.read_bytes():
        return {'status': 'identical', 'changed_pixels': 0, 'bbox': None, 'regions': []}
    a, b = Image.read(before), Image.read(after)
    details, difference = pixel_difference(a, b)
    details['status'] = 'differing' if details['changed_pixels'] else 'identical'
    if details['changed_pixels']:
        destination.parent.mkdir(parents=True, exist_ok=True)
        difference.write(destination.with_suffix('.diff.png'))
        side_by_side(a, b).write(destination.with_suffix('.pair.png'))
        details.update(difference=str(destination.with_suffix('.diff.png')),
                       side_by_side=str(destination.with_suffix('.pair.png')))
    return details


def files(directory: Path) -> dict[str, Path]:
    return {path.relative_to(directory).as_posix(): path for path in sorted(directory.rglob('*.png'))}


def compare_app(output: Path, identifier: str, selections: dict, *, same_sources: bool = False) -> dict:
    captures = {(side, run): files(output / 'captures' / side / identifier / f'run-{run}')
                for side in ('before', 'after') for run in (1, 2)}
    rows = []
    for name in sorted(set().union(*(set(value) for value in captures.values()))):
        key, filename = name.split('/', 1)
        a, b = captures['before', 1].get(name), captures['after', 1].get(name)
        row = dict(frame=name, provenance=selections[key], before=str(a) if a else None, after=str(b) if b else None)
        row.update(compare_files(a, b, output / 'differences' / identifier / name))
        variations = {}
        for side in ('before', 'after'):
            first, second = captures[side, 1].get(name), captures[side, 2].get(name)
            if first is None and second is None:
                continue
            variation = compare_files(first, second, output / 'variation' / side / identifier / name)
            if variation['status'] != 'identical':
                variations[side] = variation
        if same_sources and row['status'] not in ('identical', 'absent'):
            # Equal source digests supply another same-code pair, even if
            # each side's first two runs happened to match one another.
            variations['same-sources'] = {key: value for key, value in row.items()
                                          if key not in ('frame', 'provenance', 'before', 'after')}
        row.update(variation=variations, variation_observed=bool(variations))
        match = FRAME_NAME.fullmatch(filename)
        row['test'] = match[1] if match else filename.removesuffix('.png')
        row['size_scale'] = f'{match[3]}x{match[4]}@{match[5]}' if match else None
        rows.append(row)
    own = [row for row in rows if row['provenance']['scope'] == 'app']
    counts = dict(Counter(row['status'] for row in own))
    variable = sum(bool(row['variation']) for row in own)
    status = ('no-app-frames' if not own else 'differing' if not same_sources and any(row['status'] not in ('identical', 'absent') for row in own)
              else 'variable' if variable else 'identical')
    groups = {}
    for row in rows:
        key = (row['frame'].split('/', 1)[0], row['test'])
        group = groups.setdefault(key, {'provenance': row['provenance'], 'test': row['test'], 'frames': 0, 'statuses': Counter(), 'variable': 0})
        group['frames'] += 1
        group['statuses'][row['status']] += 1
        group['variable'] += bool(row['variation'])
    return {'app': identifier, 'status': status, 'counts': counts, 'variable': variable, 'same_sources': same_sources,
            'shared_frames': len(rows) - len(own), 'tests': list(groups.values()), 'frames': rows}


def report(output: Path, document: dict) -> None:
    atomic_file.write_text(output / 'summary.json', json.dumps(document, indent=2) + '\n')
    lines = ['App frames (diagnostic only; no acceptance)', json.dumps(document['sources'], sort_keys=True)]
    pages = []
    def link(path, label):
        return f'<a href="{html.escape(Path(path).relative_to(output).as_posix(), quote=True)}">{label}</a>' if path else ''
    for app in document.get('apps', []):
        summary = f"{app['app']}: {app['status']}; {app['counts']}; {app['variable']} variable app frames; {app['shared_frames']} shared-package frames"
        lines.append(summary)
        body = []
        for row in app['frames']:
            body.append('<tr>' + ''.join(f'<td>{html.escape(str(value))}</td>' for value in
                [row['provenance']['scope'], ', '.join(row['provenance']['packages']), ', '.join(row['provenance']['targets']), row['frame'], row['status'], row.get('changed_pixels', ''), row.get('bbox'), ', '.join(row['variation']) or 'none observed'])
                + '<td>' + ' '.join(link(row.get(key), label) for key, label in [('before', 'before'), ('after', 'after'), ('side_by_side', 'side by side'), ('difference', 'difference')])
                + ' '.join(link(value.get('difference'), f'{side} variation') for side, value in row['variation'].items()) + '</td></tr>')
        page = f"{app['app']}.html"
        atomic_file.write_text(output / page, '<!doctype html><meta charset="utf-8"><title>App frames</title><h1>' + html.escape(summary)
            + '</h1><p><a href="index.html">Index</a>; exact regions and per-test totals: <a href="summary.json">summary.json</a>. Bounding boxes use exclusive right/bottom coordinates.</p><table border="1"><tr><th>Scope</th><th>Packages</th><th>Targets</th><th>Frame</th><th>Status</th><th>Pixels</th><th>Box</th><th>Variable side</th><th>Pictures</th></tr>' + ''.join(body) + '</table>')
        pages.append(f'<li><a href="{page}">{html.escape(summary)}</a></li>')
    if document.get('error'):
        lines.append('Incomplete: ' + document['error'])
    atomic_file.write_text(output / 'comparison.txt', '\n'.join(lines) + '\n')
    atomic_file.write_text(output / 'index.html', '<!doctype html><meta charset="utf-8"><title>App frame comparison</title><h1>App frame comparison</h1><p>Diagnostic only. Two captures expose observed variation; no pixels are ignored. Shared-package frames are reported separately. Tests keep their own revision\'s fixtures.</p><pre>' + html.escape('\n'.join(lines)) + '</pre><p><a href="summary.json">Sources, per-test totals and pixel regions (JSON)</a></p><ul>' + ''.join(pages) + '</ul>')


def comparison_commits(root: Path, repository: app_location.HostRepository,
                       expected: tuple[str, str] | None) -> tuple[str, str]:
    commits = clean_commit('SeedDesk', root), clean_commit(repository.name, repository.checkout)
    if expected is not None and commits != expected:
        raise ValueError('The SeedDesk or app revision changed while this comparison waited. Start the run again.')
    return commits


def run(root: Path, repository: app_location.HostRepository, against: str, apps: list[str], seeddesk_against: str | None,
        *, expected: tuple[str, str] | None = None) -> Path:
    seeddesk_after, after_commit = comparison_commits(root, repository, expected)
    before_commit = baseline(repository.checkout, against, pinned=expected is not None)
    seeddesk_before = baseline(root, seeddesk_against, pinned=expected is not None) if seeddesk_against else seeddesk_after
    parent = root / 'target/app-frame-checkouts'
    parent.mkdir(parents=True, exist_ok=True)
    output = root / STORE / repository.name / uuid.uuid4().hex
    output.mkdir(parents=True)
    document = {'schema': 1, 'accepted': False, 'repository': repository.name, 'sources': {}, 'apps': [], 'status': 'incomplete'}
    try:
        with tempfile.TemporaryDirectory(dir=parent) as temporary:
            scratch = Path(temporary)
            after_root, before_root = scratch / 'after', scratch / 'before'
            after_repo, before_repo = scratch / 'after-repository', scratch / 'before-repository'
            document['sources']['after'] = {'seeddesk': snapshot(root, after_root, seeddesk_after),
                                             'repository': snapshot(repository.checkout, after_repo, after_commit)}
            document['sources']['before'] = {'seeddesk': snapshot(root, before_root, seeddesk_before),
                                              'repository': snapshot(repository.checkout, before_repo, before_commit)}
            print('Comparing committed revisions.\n' + json.dumps(document['sources'], sort_keys=True), flush=True)
            available = set(app_location.repository_apps(app_location.HostRepository(repository.name, after_repo))) | set(app_location.repository_apps(app_location.HostRepository(repository.name, before_repo)))
            selected = apps or sorted(available)
            if any(app_location.APP_IDENTIFIER.fullmatch(app) is None for app in selected):
                raise ValueError('App directories must have valid lowercase identifiers')
            if not selected or set(selected) - available:
                raise ValueError('Select apps present in at least one revision; available: ' + ', '.join(sorted(available)))
            for identifier in selected:
                selections = {}
                for side, seeddesk, checkout in [('before', before_root, before_repo), ('after', after_root, after_repo)]:
                    if not (checkout / identifier / app_location.APP_MANIFEST).is_file():
                        continue
                    isolated = app_location.HostRepository(repository.name, checkout)
                    host_input = seeddesk / '.artifacts/app-frame-host-input.json'
                    host_input.parent.mkdir(parents=True, exist_ok=True)
                    atomic_file.write_text(host_input, json.dumps({'schema': 1, 'repositories': [{'name': repository.name, 'checkout': str(checkout)}]}))
                    app_location.link_repositories(seeddesk, (isolated,))
                    env = {key: value for key, value in os.environ.items() if not key.startswith(('GIT_', 'SEEDDESK_GATE_'))
                           and key not in ('MAKEFLAGS', 'MFLAGS', 'MAKEOVERRIDES', 'SEEDDESK_PROOF_STORE', 'SEEDDESK_COMPONENT_STORE', 'SEEDDESK_APP_FRAME_DIR', 'CARGO_TARGET_DIR')}
                    env.update(SEEDDESK_APP_REPOSITORIES=str(host_input), SEEDDESK_ROOT=str(seeddesk))
                    for repetition in (1, 2):
                        selections.update(capture(seeddesk, isolated, identifier, side, repetition, output, env))
                same_sources = all(document['sources']['before'][kind]['sha256'] == document['sources']['after'][kind]['sha256']
                                   for kind in ('seeddesk', 'repository'))
                app = compare_app(output, identifier, selections, same_sources=same_sources)
                document['apps'].append(app)
                print(f"{identifier}: {app['status']}; {app['counts']}; {app['variable']} variable app frames", flush=True)
                report(output, document)
        document['status'] = 'complete'
        report(output, document)
    except BaseException as error:
        document['error'] = str(error)
        report(output, document)
        print(f'Incomplete app-frame diagnostic: {output / "index.html"}', flush=True)
        raise
    print(f'App frames: {output / "index.html"} (diagnostic only)', flush=True)
    return output


def baseline(root: Path, revision: str, *, pinned: bool) -> str:
    if not pinned:
        return resolve(root, revision)
    # At replay a moved ref may no longer reach this object. Checkout uses the
    # object itself and reports a missing object before any compilation.
    if not re.fullmatch(r'[0-9a-f]{40}', revision):
        raise ValueError('A queued frame comparison requires exact baseline commits')
    return revision


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--repository', required=True, help='a repository named by the trusted host')
    parser.add_argument('--against', required=True, help='local revision in that asset repository')
    parser.add_argument('--apps', default='', help='space-separated app identifiers; default union of both revisions')
    parser.add_argument('--seeddesk-against', help='SeedDesk baseline revision; default same SeedDesk snapshot on both sides')
    parser.add_argument('--expected-commits', nargs=2, metavar=('SEEDDESK', 'APP'), help=argparse.SUPPRESS)
    args = parser.parse_args()
    try:
        repositories = app_location.host_repositories()
        repository = next((entry for entry in repositories if entry.name == args.repository), None)
        if repository is None:
            raise ValueError('REPO must name a repository the host supplied: ' + ', '.join(entry.name for entry in repositories))
        apps = args.apps.split()
        if len(set(apps)) != len(apps) or any(app_location.APP_IDENTIFIER.fullmatch(app) is None for app in apps):
            raise ValueError('APPS must list distinct app identifiers')
        expected = tuple(args.expected_commits) if args.expected_commits else None
        run(ROOT, repository, args.against, apps, args.seeddesk_against, expected=expected)
        return 0
    except DirtyDiagnosticSource as error:
        print(error, file=sys.stderr)
        return 1
    except (ValueError, OSError, RuntimeError) as error:
        print(f'App frames: {error}', file=sys.stderr)
        return 1


if __name__ == '__main__':
    raise SystemExit(command_main(main))
