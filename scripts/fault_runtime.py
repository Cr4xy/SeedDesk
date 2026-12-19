#!/usr/bin/env python3
"""The fault executables of a runtime built without a gate.

    fault_runtime.py build [--without-mutator] BUILD_ID
    fault_runtime.py catalog [--without-mutator] BUILD_ID

`make test-vm` prepares a focused runtime without a gate
(`scripts/build-vm-runtime.sh`). Its production executables come from the
release builder (or the runtime component store); its fault executables come, as
a gate's do, from the checked builds that link them, each of which publishes its
own into `.artifacts/fault-target/release` (`scripts/runtime_components.py fault`).

`build` runs the needed jobs one at a time, within the focused VM job's memory
ceiling: when a checked-test store and job environment are present it first
attempts a read-only restore of the gate's exact job entry, and on a miss
compiles serially (compiling only the root fault binaries on a cold root miss).
It then holds every selected fault executable to the fault identity of
`BUILD_ID`, the identity the caller built the production executables with.
`catalog` writes the application catalog's fault twin: the production catalog,
which must carry `BUILD_ID`, with the fault identity stamped in, as the gate's
composition makes it.
"""

from __future__ import annotations

import argparse
from collections.abc import Mapping
import json
import os
from pathlib import Path
import subprocess
import sys

SCRIPTS = Path(__file__).resolve().parent
if os.fspath(SCRIPTS) not in sys.path:
    sys.path.insert(0, os.fspath(SCRIPTS))
import job_trace  # noqa: E402
import runtime_components  # noqa: E402
from runtime_components import ComponentError  # noqa: E402
from process_scope import command_main  # noqa: E402

#: Exit status `checked_test_reuse` returns under `restore` admission when no
#: matching entry exists in the store.
RESTORE_MISSED_STATUS = 86
ADMISSION_ENVIRONMENT = "SEEDDESK_CHECKED_TEST_ADMISSION"
GIVEN_ENVIRONMENTS = "SEEDDESK_CHECKED_TEST_ENVIRONMENTS"
ROOT_FAULT_JOB = "build-rust-root-all-features"
ROOT_FOCUSED_RECORD = "root-fault-focused"


def fault_build_commands(root: Path) -> dict[str, str]:

    path = root / "TestJobDefinitions.json"
    try:
        jobs = json.loads(path.read_text(encoding="utf-8"))["jobs"]
        commands = {job["id"]: job["command"] for job in jobs
                    if job.get("id") in runtime_components.FAULT_EXECUTABLES}
    except (OSError, ValueError, KeyError, TypeError) as error:
        raise ComponentError(f"{path} cannot be read for the fault builds' commands: {error}") from error
    missing = sorted(set(runtime_components.FAULT_EXECUTABLES) - set(commands))
    if missing:
        raise ComponentError(f"{path} declares no job {', '.join(missing)}")
    return {job: commands[job] for job in runtime_components.FAULT_EXECUTABLES}


def _can_restore_from_store(job: str, environment: Mapping[str, str]) -> bool:
    has_store = bool(
        environment.get("SEEDDESK_COMPONENT_STORE")
        or environment.get("SEEDDESK_COMPONENT_STORE_READ_ONLY")
    )
    if not has_store:
        return False
    raw = environment.get(GIVEN_ENVIRONMENTS, "")
    if not raw:
        return False
    try:
        given = json.loads(raw)
    except ValueError:
        return False
    return isinstance(given, dict) and isinstance(given.get(job), dict)


def focused_compile_command(job: str, declared_command: str) -> str:
    """On a store miss for build-rust-root-all-features, builds only the five root fault binaries
    instead of all 15 crates + smithay test harnesses—focused VMs neither run those tests nor
    deposit to the store, saving minutes and gigabytes of RAM while linking identical features;
    custom/fixture commands stay verbatim.
    """
    if (job == ROOT_FAULT_JOB
            and "scripts/test_job_rust.py build" in declared_command
            and f"scripts/runtime_components.py fault {ROOT_FAULT_JOB}" in declared_command):
        bins = " ".join(
            f"--bin {name}" for name in runtime_components.ROOT_WORKSPACE_COMPONENTS["build-runtime-root"]
        )
        return (
            f"python3 -B scripts/test_job_rust.py build --record {ROOT_FOCUSED_RECORD} "
            f"--target-name {ROOT_FOCUSED_RECORD} --fault-executables "
            f"--build-invocation='-p seeddesk --all-features {bins}' "
            f"&& python3 -B scripts/runtime_components.py fault {ROOT_FAULT_JOB} "
            f"--record {ROOT_FOCUSED_RECORD}"
        )
    return declared_command


def _run_shell(root: Path, command: str, environment: Mapping[str, str]) -> int:
    completed = subprocess.run(
        ["/bin/sh", "-c", command], cwd=root, env=dict(environment), close_fds=False, check=False,
    )
    status = completed.returncode
    return status if status >= 0 else 128 - status


def run_fault_builds(root: Path, *, include_mutator: bool = True) -> int:
    """Runs required fault builds serially (trying store restore first) and returns the first
    failure status; serial execution keeps peak compiler RAM below the focused VM job's no-swap
    memory ceiling.
    """

    commands = fault_build_commands(root)
    selected = [
        (job, command) for job, command in commands.items()
        if include_mutator or job != runtime_components.MUTATOR_FAULT_BUILD
    ]
    for job, declared_command in selected:
        with job_trace.span(f"fault build: {job}", kind="build"):
            print(f"Building the fault executables of {job}.", flush=True)
            if _can_restore_from_store(job, os.environ):
                restore_env = {**os.environ, ADMISSION_ENVIRONMENT: "restore"}
                status = _run_shell(root, declared_command, restore_env)
                if status == 0:
                    continue
                if status != RESTORE_MISSED_STATUS:
                    print(f"{job} failed with status {status}, so this runtime has no fault executables of it.",
                          flush=True)
                    return status
                print(f"{job} had no matching entry in the checked-test store; compiling its fault executables.",
                      flush=True)
            compile_env = dict(os.environ)
            compile_env.pop(ADMISSION_ENVIRONMENT, None)
            compile_command = focused_compile_command(job, declared_command)
            status = _run_shell(root, compile_command, compile_env)
            if status != 0:
                print(f"{job} failed with status {status}, so this runtime has no fault executables of it.",
                      flush=True)
                return status
    return 0


def require_fault_identities(root: Path, build_id: str, *, include_mutator: bool = True) -> None:
    """Refuse fault executables that carry another identity than the fault
    one of `build_id`: the builds stamp the checkout's own, which a caller
    that named another would not run its guest on."""

    expected = f"{build_id}{runtime_components.FAULT_SUFFIX}"
    for job, item in runtime_components.FAULT_EXECUTABLES.items():
        if not include_mutator and job == runtime_components.MUTATOR_FAULT_BUILD:
            continue
        for name in item.names:
            path = runtime_components.runtime_location(root, "fault", name)
            carried = runtime_components.carried_identity(runtime_components.read_executable(path),
                                                          os.fspath(path))
            if carried != expected:
                raise ComponentError(f"{path} carries build identity {carried!r}, not {expected!r}")


def publish_fault_catalog(root: Path, build_id: str, report=print, *, include_mutator: bool = True) -> str:
    """Publishes the fault twin of the production catalog carrying build_id and returns its
    identity. When include_mutator is False, stages the refusing stand-in and removes any stale
    fault seeddesk-mutator from the fault release directory.
    """

    production = runtime_components.runtime_location(root, "production", runtime_components.CATALOG_OUTPUT)
    fault_identity = f"{build_id}{runtime_components.FAULT_SUFFIX}"
    with runtime_components.release_outputs_locked(root, report):
        carried = runtime_components.carried_identity(runtime_components.read_executable(production),
                                                      os.fspath(production))
        if carried != build_id:
            raise ComponentError(f"{production} carries build identity {carried!r}, not {build_id!r}")
        fault = runtime_components.write_fault_catalog(root, build_id)
        runtime_components.require_identity(fault, fault_identity)
        for name in runtime_components.PRODUCTION_FAULT_COPIES:
            runtime_components.write_fault_copy(root, build_id, name)
        if not include_mutator:
            import app_standin
            try:
                app_standin.ensure_standin(root, root / "target" / "fault-mutator-standin", fault_identity)
            except app_standin.StandinError as error:
                raise ComponentError(str(error)) from error
            runtime_components.runtime_location(root, "fault", "seeddesk-mutator").unlink(missing_ok=True)
            report("The unused fault Mutator carries a stand-in that refuses to run.")
    return fault_identity


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--root", type=Path, default=SCRIPTS.parent,
                        help="the checkout; by default the one this script belongs to")
    commands = parser.add_subparsers(dest="command", required=True)
    for name, purpose in (("build", "run required checked builds of fault executables serially"),
                          ("catalog", "stamp the production catalog's fault twin beside the fault executables")):
        command = commands.add_parser(name, help=purpose)
        command.add_argument("--without-mutator", action="store_true",
                             help="omit build-rust-mutator-fault for VM selections that need no fault Mutator")
        command.add_argument("build_id", help="the identity the production executables carry")
    arguments = parser.parse_args(argv)
    root = arguments.root.resolve()
    include_mutator = not arguments.without_mutator
    try:
        if arguments.command == "build":
            status = run_fault_builds(root, include_mutator=include_mutator)
            if status == 0:
                require_fault_identities(root, arguments.build_id, include_mutator=include_mutator)
            return status
        identity = publish_fault_catalog(
            root, arguments.build_id, report=lambda line: print(line, flush=True),
            include_mutator=include_mutator)
    except (ComponentError, OSError) as error:
        print(f"The fault executables of this runtime cannot be prepared: {error}", file=sys.stderr, flush=True)
        return 1
    print(f"Published the application catalog's fault twin with build identity {identity}.", flush=True)
    return 0


if __name__ == "__main__":
    raise SystemExit(command_main(main))
