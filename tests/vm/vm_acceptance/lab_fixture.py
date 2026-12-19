"""Separate lab setup bytes; they never enter a production runtime bundle."""
from __future__ import annotations

import hashlib
import json
import os
from pathlib import Path
import re
import shutil
import stat
import subprocess
import sys
import tempfile

import atomic_file
import build_identity
import chat_worktrees
import fault_runtime
import runtime_components
from .maintenance_fixture import fixture_lane, stage as stage_maintenance_fixture
from .guest_recipes import selected_guest_recipe


PREPARED_DIRECTORY = Path('.artifacts/vm-lab-fixtures')
PREPARATION_LOCK = Path('.artifacts/vm-fixture-locks/lab-setup.lock')
HOST_PACKAGE = 'host-policy-package'
PREPARED_FILES = ('seeddesk-mode-fixture', 'maintenance-controller',
                  'maintenance-account-bridge', 'operational-scripts.tar.gz', HOST_PACKAGE)
RECEIPT = 'prepared-v1.json'


def _digest(path: Path) -> str:
    descriptor = os.open(path, os.O_RDONLY | os.O_NOFOLLOW | os.O_CLOEXEC)
    with os.fdopen(descriptor, 'rb') as source:
        before = os.fstat(source.fileno())
        if not stat.S_ISREG(before.st_mode):
            raise ValueError('a prepared VM setup file is not regular')
        digest = hashlib.file_digest(source, 'sha256').hexdigest()
        after = os.fstat(source.fileno())
        if (before.st_size, before.st_mtime_ns, before.st_ctime_ns) != (
                after.st_size, after.st_mtime_ns, after.st_ctime_ns):
            raise ValueError('a prepared VM setup file changed while reading it')
        return digest


def _prepared(directory: Path, revision: str) -> tuple[dict[str, Path], dict[str, str]]:
    receipt = directory / RECEIPT
    if not stat.S_ISREG(receipt.lstat().st_mode) or receipt.stat().st_size > 4096:
        raise ValueError('the prepared VM setup receipt is invalid')
    document = json.loads(receipt.read_bytes())
    if (not isinstance(document, dict) or document.get('schema') != 1
            or document.get('revision') != revision
            or document.get('guest_recipe') != selected_guest_recipe().name
            or not isinstance(document.get('files'), dict)
            or set(document['files']) != set(PREPARED_FILES)):
        raise ValueError('the prepared VM setup does not describe this exact revision')
    files = {name: directory / name for name in PREPARED_FILES}
    for name, path in files.items():
        if _digest(path) != document['files'][name]:
            raise ValueError('a prepared VM setup file no longer matches its receipt')
    return files, document['files']


def prepare(root: Path) -> None:
    """Compile during make vm-build, never inside the bounded boot query."""
    revision = subprocess.check_output(['git', 'rev-parse', 'HEAD'], cwd=root, text=True).strip()
    base = root / PREPARED_DIRECTORY
    ready = base / 'ready'
    with fixture_lane(root, lane=PREPARATION_LOCK):
        try:
            _prepared(ready, revision)
            return
        except (OSError, ValueError):
            pass
    base.mkdir(parents=True, exist_ok=True)
    # Compilation and worker admission hold no publication lock. A boot may
    # still stage the previous exact revision while a newer one is built.
    with tempfile.TemporaryDirectory(prefix='.prepare-', dir=base) as temporary:
        directory = Path(temporary) / 'files'
        files = build(root, revision, directory)
        document = {'schema': 1, 'revision': revision,
                    'guest_recipe': selected_guest_recipe().name,
                    'files': {name: _digest(files[name]) for name in PREPARED_FILES}}
        atomic_file.write_text(directory / RECEIPT, json.dumps(document, sort_keys=True) + '\n')
        with fixture_lane(root, lane=PREPARATION_LOCK):
            shutil.rmtree(ready, ignore_errors=True)
            directory.replace(ready)


def stage(root: Path, revision: str, prepared_root: Path, directory: Path) -> dict[str, Path]:
    """Validate and pin prepared setup bytes without starting any build."""
    verify_record_agreement(root, revision)
    common = Path(subprocess.check_output(
        ['git', 'rev-parse', '--path-format=absolute', '--git-common-dir'],
        cwd=root, text=True,
    ).strip())
    # A retained baseline runtime can use current setup helpers when both
    # agree with the harness's versioned account-mode contract, as before.
    try:
        reader = chat_worktrees.open_checkout(common, prepared_root)
        prepared_revision = reader.head()
        if not prepared_revision:
            raise ValueError('the prepared VM setup checkout has no commit')
    except (OSError, ValueError) as error:
        raise ValueError('The exact VM setup fixtures are missing, stale or changed. '
                         'Run make vm-build for this committed revision before booting again.') from error
    verify_record_agreement(root, prepared_revision)
    from .guest import stage_payload_file
    try:
        with fixture_lane(prepared_root, lane=PREPARATION_LOCK):
            files, hashes = _prepared(prepared_root / PREPARED_DIRECTORY / 'ready', prepared_revision)
            shutil.rmtree(directory, ignore_errors=True)
            directory.mkdir(parents=True)
            staged = {}
            for name, source in files.items():
                target = directory / name
                stage_payload_file(source, target)
                if _digest(target) != hashes[name]:
                    raise ValueError('staging changed a prepared VM setup file')
                staged[name] = target
            if reader.head() != prepared_revision:
                raise ValueError('the prepared VM setup checkout changed while staging')
    except (OSError, ValueError) as error:
        raise ValueError('The exact VM setup fixtures are missing, stale or changed. '
                         'Run make vm-build for this committed revision before booting again.') from error
    verify_record_agreement(root, revision)
    verify_record_agreement(root, prepared_revision)
    return staged


def record_contract(source: bytes) -> tuple[bytes, bytes]:
    mode = re.search(rb'pub const MODE: &str = "([^"\n]+)";', source)
    account = re.search(rb'b"(account-v[0-9]+\\n)"\s*=>\s*Ok\(LaunchMode::Account\)', source)
    if mode is None or account is None:
        raise ValueError('the versioned account mode reader is unavailable')
    return mode[1], account[1]


def verify_record_agreement(root: Path, revision: str) -> str:
    harness = subprocess.check_output(['git', 'rev-parse', 'HEAD'], cwd=root, text=True).strip()
    launch_mode_rel = 'crates/seeddesk-core/src/locations/launch_mode.rs'
    try:
        try:
            bundle = subprocess.check_output(['git', 'show', revision + ':' + launch_mode_rel], cwd=root)
        except subprocess.CalledProcessError:
            # Older bundles kept launch_mode.rs under host/ before it moved into seeddesk-core.
            bundle = subprocess.check_output(['git', 'show', revision + ':host/launch_mode.rs'], cwd=root)
        current = (root / launch_mode_rel).read_bytes()
        if record_contract(bundle) != record_contract(current):
            raise ValueError('different account mode record versions')
    except (OSError, ValueError, subprocess.CalledProcessError) as error:
        raise ValueError('The VM bundle at ' + revision + ' and setup fixtures at ' + harness
                         + ' disagree about the versioned account mode record. '
                         'Use a compatible bundle before booting the guest.') from error
    return harness


def build(root: Path, revision: str, directory: Path) -> dict[str, Path]:
    """Stage the lab's setup bytes into `directory`, which this replaces."""
    harness = verify_record_agreement(root, revision)
    controller = root / runtime_components.FAULT_RELEASE / 'seeddeskctl'
    # The checked build owns its fault outputs and exact compiler-cache reuse.
    # A matching checked output needs no compiler invocation during preparation.
    if not controller.is_file() or build_identity.read_build_id(controller) != harness + '-fault':
        command = fault_runtime.fault_build_commands(root)['build-rust-root-all-features']
        subprocess.run(['/bin/sh', '-c', command], cwd=root, stdout=sys.stderr, check=True)
    runtime_components.require_fault_features(controller, 'seeddeskctl')
    if build_identity.read_build_id(controller) != harness + '-fault':
        raise ValueError('The VM setup seeddeskctl-fault does not match committed harness ' + harness
                         + '; the bundle at ' + revision + ' was not installed.')
    from .guest import stage_payload_file, build_host_kernel_package
    # A link an earlier boot left behind would turn the copy fallback into a
    # write through it into this checkout's build outputs, so stage afresh.
    shutil.rmtree(directory, ignore_errors=True)
    directory.mkdir(parents=True)
    files = stage_maintenance_fixture(root, directory, stage_payload_file)
    mode_fixture = directory / 'seeddesk-mode-fixture'
    stage_payload_file(controller, mode_fixture)
    files['seeddesk-mode-fixture'] = mode_fixture
    # Keep the package's build tree outside the published, hashed payloads.
    package = build_host_kernel_package(directory.parent / 'host-package')
    staged_package = directory / HOST_PACKAGE
    stage_payload_file(package, staged_package)
    files[HOST_PACKAGE] = staged_package
    verify_record_agreement(root, revision)
    return files
