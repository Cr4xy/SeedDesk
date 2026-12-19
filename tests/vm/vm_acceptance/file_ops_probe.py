"""
Probe for removable-media file ops via ignored test vm_probe::run_one_file_operation (no other guest
binary links seeddesk-app-file-ops).
Staged on the artifact share from BUILD_JOB's record (VM jobs depend on it; focused make test-vm
runs prepare() first).
"""
from __future__ import annotations

import json
import os
from pathlib import Path
import shlex
import subprocess
import sys

CASES = frozenset(("removable-media",))
BUILD_JOB = "build-rust-shared-seeddesk-app-file-ops"
RECORD = "shared-seeddesk-app-file-ops"
PACKAGE = "seeddesk-app-file-ops"
LIBRARY = "seeddesk_app_file_ops"
NAME = "seeddesk-file-ops-probe"
#: The artifact share stays mounted read-only for an ordinary run, as the
#: account-install payload also relies on; a repeated case copies its files
#: and unmounts it, and the removable-media case refuses repetition anyway.
GUEST_PATH = "/mnt/seeddesk-artifacts/" + NAME
TEST = "vm_probe::run_one_file_operation"
REQUEST = "SEEDDESK_FILE_OPS_PROBE"
RESULT = "seeddesk-file-ops-probe "


def required(cases) -> bool:
    return bool(CASES.intersection(cases))


def stage(root: Path, medium: Path, stage_file) -> None:
    import test_job_rust

    try:
        executable = test_job_rust.find_executable(
            test_job_rust.read_record(root, RECORD), PACKAGE, "lib", LIBRARY).path
    except test_job_rust.RustJobError as error:
        raise RuntimeError(f"the file-operations probe needs {BUILD_JOB} first: {error}") from error
    stage_file(executable, medium / NAME)


def prepare(root: Path, mode: str, case: str) -> int:
    from vm_acceptance.registry import VM_SCENARIO_GRAPHS

    if not required(VM_SCENARIO_GRAPHS[mode].plan(case or None).case_ids):
        return 0
    definitions = json.loads((root / "TestJobDefinitions.json").read_text(encoding="utf-8"))
    command = next(job["command"] for job in definitions["jobs"] if job["id"] == BUILD_JOB)
    print(f"Building the file-operations probe the selected cases run ({BUILD_JOB}).", flush=True)
    # Inherit descriptors, as the focused runtime build does: the attempt's
    # dependency-security receipts reach the build that way.
    return subprocess.run(shlex.split(command), cwd=root, close_fds=False, check=False).returncode


if __name__ == "__main__":
    if len(sys.argv) != 3:
        raise SystemExit("usage: file_ops_probe.py MODE CASE|''")
    ROOT = Path(__file__).resolve().parents[3]
    sys.path.insert(0, os.fspath(ROOT / "tests/vm"))
    raise SystemExit(prepare(ROOT, *sys.argv[1:]))
