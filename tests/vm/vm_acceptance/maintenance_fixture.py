from __future__ import annotations

from collections.abc import Callable
from pathlib import Path
import tarfile
import tempfile

import atomic_file
import vm_maintenance
from host_pressure import dilated
from gate_script_fixture import copy_gate_scripts

LANE_LOCK = vm_maintenance.LANE_LOCK
fixture_lane = vm_maintenance.fixture_lane


def stage(root: Path, directory: Path, stage_file: Callable[[Path, Path], None]) -> dict[str, Path]:
    with fixture_lane(root):
        staged = {}
        for name, source in _build(root).items():
            stage_file(source, directory / name)
            staged[name] = directory / name
        return staged


def _build(root: Path) -> dict[str, Path]:
    controller = vm_maintenance.ensure_controller(
        root, allow_deposit=False, timeout_seconds=dilated(60),
    ).path
    bridge = vm_maintenance.ensure_bridge(root, allow_deposit=False).path
    # The installed Makefile's logs route imports the real mode/location readers.
    # Reuse the fixture source walk rather than maintaining a second import list.
    target = root / vm_maintenance.CONTROLLER_TARGET
    target.mkdir(parents=True, exist_ok=True)
    archive = target / 'operational-scripts.tar.gz'
    with tempfile.TemporaryDirectory(prefix='vm-operational-', dir=target) as temporary:
        source = Path(temporary)
        copied = copy_gate_scripts(source, 'root_work_status.py', 'seeddesk_locations.py',
                                   source_root=root, fixture='VM operational Makefile')
        with atomic_file.replacing(archive, 'wb') as stream:
            with tarfile.open(fileobj=stream, mode='w:gz') as output:
                for relative in copied:
                    output.add(source / relative, arcname=relative, recursive=False)
    return {'maintenance-controller': controller, 'maintenance-account-bridge': bridge,
            'operational-scripts.tar.gz': archive}
