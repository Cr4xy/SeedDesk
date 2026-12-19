#!/usr/bin/env python3
"""Check what only one repository app's builds can answer, and say what its
unit goal runs.

    test_job_apps.py probe APP_ID
    test_job_apps.py workloads --record NAME APP_DIRECTORY
    test_job_apps.py unit APP_DIRECTORY

The app's own `make build` (run through `scripts/cargo.sh --app-directory`)
leaves its release executable in the app's private Cargo target. `probe` then
holds that payload to what acceptance requires of it: a bounded regular
executable, which carries exactly its sources' build identity in its build
identity slot, read before anything runs it, answers its bounded startup probe
with the same identity, names this checkout's as its shared build identity when it
reserves a slot for one (`scripts/build_identity.py`), and, when the app draws
a window, records its frame stalls. The payload says the last itself: `seeddesk-app-ui` keeps a mark in a
section of its own that only constructing a frame monitor keeps in the
release build (`FRAME_STALL_RECORDING` in its `stall.rs`), so the check asks
the built app rather than reading its sources.

`workloads` holds every performance workload the app declares
(`performance.json`, `scripts/app_workloads.py`) to an opt-in, ignored test
its own test executable really has, from the executables its
`build-rust-app-<id>` job recorded under NAME: a workload whose test was
renamed, removed or never ignored fails there rather than when someone runs
it.

`unit` prints, one per line, the `cargo test` invocations the app's
`standard_jobs` declare under `unit`: what `make unit` runs by hand
(`scripts/app.mk`) and what the app's `build-rust-app-<id>` job compiles, read
from the one place both come from.
"""

from __future__ import annotations

import argparse
import json
import os
from pathlib import Path
import subprocess
import sys
import tomllib

SCRIPTS = Path(__file__).resolve().parent
if os.fspath(SCRIPTS) not in sys.path:
    sys.path.insert(0, os.fspath(SCRIPTS))
import app_catalog  # noqa: E402
from app_location import build_identity_root  # noqa: E402
import app_workloads  # noqa: E402
import build_identity  # noqa: E402
from test_job_model import DEFINITIONS_FILE, STANDARD_FIELD, STANDARD_INVOCATION  # noqa: E402
from test_job_rust import (  # noqa: E402
    RustJobError,
    checkout_build_id,
    find_executable,
    read_record,
    test_environment,
)

# The section, and what it holds, by which a release payload says it records
# its frame stalls: `FRAME_STALL_RECORDING` in
# `crates/apps/seeddesk-app-ui/src/stall.rs`.
FRAME_STALL_SECTION = b".seeddesk_frame_stalls"
FRAME_STALL_MARKER = b"SEEDDESK_FRAME_STALL_RECORDING_1"


class UnitError(RuntimeError):
    """An app declares no unit goal this can read."""


def records_frame_stalls(executable: Path) -> bool:

    image = executable.read_bytes()
    try:
        found = build_identity.sections(image, executable)
    except build_identity.BuildIdentityError as error:
        raise app_catalog.CatalogError(f"{executable} cannot be read as an executable: {error}") from error
    return any(
        name == FRAME_STALL_SECTION and image[offset:offset + size].startswith(FRAME_STALL_MARKER)
        for name, _kind, _flags, offset, size in found
    )


def shared_identity_problem(executable: Path, expected: str) -> str | None:
    """Why a release payload's shared build identity is not `expected`, or
    nothing when it is or the payload reserves no slot for one."""

    try:
        carried = build_identity.read_shared_build_id(executable)
    except (build_identity.BuildIdentityError, OSError) as error:
        return f"its shared build identity cannot be read: {error}"
    if carried is None or carried == expected:
        return None
    return (f"it names {carried!r} as the SeedDesk build its shared crates came from, not this checkout's "
            f"{expected!r}: stamp it with scripts/build_identity.py stamp --shared-build-id, as "
            "scripts/app.mk's build goal does")


def probe(root: Path, identifier: str) -> None:
    apps = app_catalog.load_changed_apps(root, {identifier})
    if len(apps) != 1 or apps[0].identifier != identifier:
        raise app_catalog.CatalogError(f"app {identifier!r} is not a catalogued repository app")
    app = apps[0]
    target = root / "target"
    app_catalog.validate_artifacts(target, apps)
    # An app of an asset repository carries its repository's revision.
    identity = build_identity_root(root, app.directory)
    app_catalog.validate_artifact_build_identity(root, target, app, checkout_build_id(identity))
    # Whichever repository its own sources come from, its shared crates are
    # this checkout's, and Point at... names their files by this commit.
    problem = shared_identity_problem(app_catalog.app_artifact(target, app), checkout_build_id(root))
    if problem is not None:
        raise app_catalog.CatalogError(f"app {identifier!r} release payload: {problem}")
    # Every windowed app must record frame stalls (no allowlist exemptions); only `noninteractive`
    # or internal `unlisted` apps draw no user window to measure.
    if not (app.noninteractive or app.unlisted) and not records_frame_stalls(
            app_catalog.app_artifact(target, app)):
        raise app_catalog.CatalogError(
            f"app {identifier!r} draws a window, but its release payload records no frame stalls: construct "
            "seeddesk_app_ui::stall::FrameMonitor::new(seeddesk_app_ui::this_application!(), build_id()) "
            "and measure every frame it draws")
    print(f"The release payload of {identifier} answered its startup probe with its sources' identity"
          + (" and records its frame stalls." if not (app.noninteractive or app.unlisted) else "."))


def workload_binary(directory: Path) -> str:
    """The one bin target an app's workloads are compiled into, as
    `scripts/performance.py` (`app_bin_name`) builds and runs them."""

    manifest = tomllib.loads((directory / "Cargo.toml").read_text(encoding="utf-8"))
    binaries = manifest.get("bin", [])
    if not isinstance(binaries, list) or len(binaries) != 1 or not isinstance(binaries[0].get("name"), str):
        raise UnitError(f"{directory / 'Cargo.toml'} must declare exactly one named bin target for the "
                        "performance workloads it declares")
    return binaries[0]["name"]


def ignored_tests(root: Path, document: dict, executable, build_id: str) -> list[str]:

    completed = subprocess.run(
        [os.fspath(executable.path), "--list", "--ignored"], cwd=executable.manifest_path.parent,
        env=test_environment(root, document, executable, build_id), stdin=subprocess.DEVNULL,
        capture_output=True, text=True, check=False,
    )
    if completed.returncode != 0:
        raise RustJobError(f"{executable.path.name} could not list its tests: {completed.stderr.strip()[-2000:]}")
    return [line[: -len(": test")] for line in completed.stdout.splitlines() if line.endswith(": test")]


def check_workloads(root: Path, record: str, directory: Path) -> int:
    """How many workloads the app declares, each found as an ignored test."""

    app = directory.name
    cases = app_workloads.read(root, directory, app)
    if not cases:
        return 0
    binary = workload_binary(directory)
    document = read_record(root, record)
    matches = [entry for entry in document.get("executables", ())
               if entry.get("kind") == "bin" and entry.get("name") == binary]
    if len(matches) != 1:
        raise UnitError(f"the test executables recorded as {record} hold {len(matches)} of bin target "
                        f"{binary!r}; its unit goal must compile the target its workloads live in")
    executable = find_executable(document, matches[0]["package"], "bin", binary)
    # The app's tests carry the identity of the repository it is checked out in.
    ignored = set(ignored_tests(root, document, executable,
                                checkout_build_id(build_identity_root(root, directory).resolve())))
    missing = [case["id"] for case in cases if case["test"] not in ignored]
    if missing:
        raise UnitError(f"{directory / app_workloads.APP_WORKLOADS} declares workloads whose test the bin target "
                        f"{binary!r} does not have as an ignored test: {', '.join(missing)}; mark each "
                        f'#[test] #[ignore = "{app_workloads.IGNORE_REASON}"]')
    return len(cases)


def unit_invocations(directory: Path) -> list[str]:

    path = directory / DEFINITIONS_FILE
    try:
        document = json.loads(path.read_text(encoding="utf-8"))
    except (OSError, ValueError) as error:
        raise UnitError(f"{path} could not be read: {error}") from error
    standard = document.get(STANDARD_FIELD) if isinstance(document, dict) else None
    unit = standard.get("unit") if isinstance(standard, dict) else None
    if not isinstance(unit, list) or not unit or not all(
            isinstance(invocation, str) and STANDARD_INVOCATION.fullmatch(invocation) for invocation in unit):
        raise UnitError(f"{path} declares no unit goal: its {STANDARD_FIELD!r} must list the app's "
                        "`cargo test` invocations under 'unit'")
    return unit


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    commands = parser.add_subparsers(dest="command", required=True)
    probe_parser = commands.add_parser("probe")
    probe_parser.add_argument("app")
    unit_parser = commands.add_parser("unit")
    unit_parser.add_argument("directory", type=Path)
    workloads_parser = commands.add_parser("workloads")
    workloads_parser.add_argument("--record", required=True)
    workloads_parser.add_argument("directory", type=Path)
    for command in (probe_parser, unit_parser, workloads_parser):
        command.add_argument("--root", type=Path, default=Path.cwd())
    arguments = parser.parse_args(argv)
    root = arguments.root.resolve()
    if arguments.command == "workloads":
        directory = arguments.directory if arguments.directory.is_absolute() else root / arguments.directory
        try:
            count = check_workloads(root, arguments.record, directory.resolve())
        except (UnitError, RustJobError, app_workloads.WorkloadError, OSError, ValueError) as error:
            print(f"App performance workloads: {error}", file=sys.stderr)
            return 1
        print(f"Each performance workload {directory.name} declares is an ignored test of its own ({count})."
              if count else f"{directory.name} declares no performance workload.")
        return 0
    if arguments.command == "unit":
        try:
            invocations = unit_invocations(root / arguments.directory)
        except UnitError as error:
            print(f"App unit goal: {error}", file=sys.stderr)
            return 1
        for invocation in invocations:
            print(invocation)
        return 0
    try:
        probe(root, arguments.app)
    except (app_catalog.CatalogError, RustJobError) as error:
        print(f"App release check: {error}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
