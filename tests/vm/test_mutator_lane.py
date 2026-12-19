"""Tests `scripts/test-all.sh` gate entry contracts, focused VM command layering, and package
feature isolation (Cargo unifies features across selected packages, so desktop/Mutator packages must
keep root's hardware-owning `native` feature out); `tests/vm/test_test_job_gate.py` holds the gate
itself.
"""
from __future__ import annotations

from gate_script_fixture import copy_gate_scripts
from repo_test_support import (
    ROOT,
    commit_all,
    git,
    init_git_repo,
    read_jsonl,
    temp_dir,
    write_file,
    write_files,
    write_script,
)

import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import tomllib
import unittest
from unittest import mock

import runtime_assets
from directory_watch import wait_until

ISOLATED = {"SEEDDESK_ISOLATED_VALIDATION": "1", "SEEDDESK_MUTATOR_BUILD_BROKER_ACTIVE": "1"}


def _clean_env(base: Path) -> dict[str, str]:
    return {
        "PATH": "/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin",
        "HOME": os.fspath(base),
        "LANG": "C.UTF-8",
    }


def _helper_script(logs: Path, leaf: str, extra: str = "") -> str:
    return RECORDING_HELPER.format(logs=os.fspath(logs), leaf=leaf, extra=extra)

ROOT_PACKAGE = "seeddesk"
MUTATOR_PACKAGE = "seeddesk-mutator"
DESKTOP_PACKAGE = "seeddesk-desktop"
RENDERER_PACKAGE = "seeddesk-renderer"
DEPENDENCY_TABLES = ("dependencies", "dev-dependencies", "build-dependencies")

# What the root package's `--bins` release build leaves in a release directory.
# The VM harness discovers a generation's applications by listing that
# directory, so the recorder below has to produce the same set of names.
ROOT_BINARIES = (
    "seeddesk",
    "seeddeskctl",
    "seeddesk-recorder",
    "seeddesk-app-catalog",
    "seeddesk_vm_wayland_probe",
    "seeddesk_vm_shutdown_probe",
)
MERGE_MANAGER_PACKAGE = "seeddesk-merge-manager"

RECORDING_CARGO = '''#!/usr/bin/env python3
"""Stands in for the trusted Cargo wrapper: records its arguments and leaves
behind exactly the executables the real command would have produced."""

import json
import os
from pathlib import Path
import shlex
import sys

LOGS = Path({logs!r})
ROOT_BINARIES = {binaries!r}


def publish_executable(path, text):
    staged = path.with_name(path.name + ".partial")
    staged.write_text(text, encoding="utf-8")
    staged.chmod(0o755)
    staged.replace(path)


arguments = sys.argv[1:]
with (LOGS / "cargo.jsonl").open("a", encoding="utf-8") as log:
    log.write(json.dumps(arguments) + "\\n")
if "test" in arguments and "--no-run" in arguments:
    for name, test in (("seeddesk-desktop", "desktop::tests::recorded"),
                       ("seeddesk-session-bus-holder", "helper::tests::recorded")):
        executable = LOGS / (name + "-listing")
        publish_executable(executable, "#!/bin/sh\\nprintf '%s\\n' '" + test + ": test'\\n")
        print(json.dumps({{"reason": "compiler-artifact", "target": {{"kind": ["bin"], "name": name}},
                          "profile": {{"test": True}}, "executable": str(executable)}}), flush=True)


def option(name):
    return arguments[arguments.index(name) + 1] if name in arguments else None


def selected():
    return [
        arguments[index + 1]
        for index, argument in enumerate(arguments)
        if argument == "-p"
    ]


if "build" in arguments and "--release" in arguments:
    if option("--bin"):
        names = [option("--bin")]
    elif {desktop!r} in selected():
        names = ["seeddesk-desktop", "seeddesk-session-bus-holder"]
    elif {renderer!r} in selected():
        names = [{renderer!r}]
    elif {mutator!r} in selected():
        names = [{mutator!r}, "seeddesk_vm_mutator_seed"]
    elif {merge_manager!r} in selected():
        names = [{merge_manager!r}]
    else:
        names = list(ROOT_BINARIES)
    release = Path(option("--target-dir")) / "release"
    release.mkdir(parents=True, exist_ok=True)
    for name in names:
        executable = release / name
        identity = shlex.quote(option("--build-id"))
        manifest = shlex.quote(json.dumps({{"build_id": option("--build-id")}}))
        publish_executable(
            executable,
            "#!/bin/sh\\n" +
            'case "$*" in\\n'
            '  --seeddesk-build-id) printf "%s\\\\n" ' + identity + ' ; exit 0 ;;\\n'
            '  --seeddesk-manifest|--seeddesk-app-catalog) printf "%s\\\\n" '
            + manifest + ' ; exit 0 ;;\\n'
            'esac\\n'
            'if [ -n "$SEEDDESK_DEPENDENCY_SECURITY_ATTEMPT_REQUIRED" ] || '
            '[ -e /proc/self/fd/8 ]; then exit 88; fi\\n'
            'printf "%s\\\\n" "$0 $*" >> ' + repr(str(LOGS / "executable.log")) + "\\n"
            "exit 0\\n",
        )
'''

RECORDING_HELPER = '''#!/usr/bin/env python3
"""Records its arguments for one gate helper and succeeds."""

import json
from pathlib import Path
import sys

with (Path({logs!r}) / {leaf!r}).open("a", encoding="utf-8") as log:
    log.write(json.dumps(sys.argv[1:]) + "\\n")
{extra}'''

# The selection the recorder below answers a named case with. Two applications
# and one hyphenated identifier, so the shell is proven to forward a list
# rather than one word.
RECORDED_VM_CASE_SELECTION = "file-explorer seedterm"

# Stubs the focused VM case selector because the real one imports the scenario package absent from
# synthetic checkouts; mirrors its one-line contract (`COMPLETE` when no case is given) to verify
# `test-vm.sh` forwarding.
RECORDING_VM_CASE_APPLICATIONS = (
    'case = sys.argv[sys.argv.index("--case") + 1] if "--case" in sys.argv else ""\n'
    f'print({RECORDED_VM_CASE_SELECTION!r} if case else "COMPLETE")\n'
)


# One Cargo build per component (root, desktop, renderer, Mutator, merge manager); fault executables
# come from `scripts/fault_runtime.py` checked builds rather than extra Cargo calls.
RELEASE_BUILDS_PER_RUNTIME = 5

# What `scripts/fault_runtime.py` leaves in the fault release directory: the
# fault executables the checked builds publish for `build`, and the catalog's
# and uninstrumented helper's fault twins for `catalog`.
RECORDING_FAULT_RUNTIME = '''arguments = sys.argv[1:]
without_mutator = "--without-mutator" in arguments
build_id = arguments[-1]
names = ("seeddesk", "seeddeskctl", "seeddesk-recorder", "seeddesk-merge-manager", "seeddesk_vm_wayland_probe",
         "seeddesk_vm_shutdown_probe", "seeddesk-desktop", "seeddesk-session-bus-holder", "seeddesk-mutator")
if without_mutator:
    names = tuple(name for name in names if name != "seeddesk-mutator")
if arguments[0] == "catalog":
    names = ("seeddesk-app-catalog", "seeddesk-renderer", "seeddesk_vm_mutator_seed")
release = Path.cwd() / ".artifacts/fault-target/release"
release.mkdir(parents=True, exist_ok=True)
for name in names:
    output = release / name
    staged = output.with_name(output.name + ".partial")
    staged.write_text("#!/bin/sh\\n# " + build_id + "-fault\\nexit 0\\n")
    staged.chmod(0o755)
    staged.replace(output)
if without_mutator:
    (release / "seeddesk-mutator").unlink(missing_ok=True)
    if arguments[0] == "catalog":
        standin = Path.cwd() / "target/fault-mutator-standin/seeddesk-focused-app-standin/focused-app-standin"
        standin.parent.mkdir(parents=True, exist_ok=True)
        staged = standin.with_name(standin.name + ".partial")
        staged.write_text("#!/bin/sh\\n# " + build_id + "-fault\\nexit 2\\n")
        staged.chmod(0o755)
        staged.replace(standin)
'''

RECORDING_XWAYLAND_BUILD = '''arguments = sys.argv[1:]
output = Path(arguments[arguments.index("--output") + 1])
output.parent.mkdir(parents=True, exist_ok=True)
staged = output.with_name(output.name + ".partial")
staged.write_text("#!/bin/sh\\nexit 0\\n", encoding="utf-8")
staged.chmod(0o755)
staged.replace(output)
'''

RECORDING_APP_CATALOG = '''release = Path(sys.argv[sys.argv.index("--target-directory") + 1]) / "release"
release.mkdir(parents=True, exist_ok=True)
for identifier in ("file-explorer", "seedterm"):
    output = release / f"seeddesk-app-{identifier}"
    staged = output.with_name(output.name + ".partial")
    staged.write_text("#!/bin/sh\\nexit 0\\n")
    staged.chmod(0o755)
    staged.replace(output)
'''


class GateRun:

    def __init__(self, root: Path, logs: Path, process: subprocess.CompletedProcess[str]):
        self.root = root
        self.logs = logs
        self.process = process
        self.head = git(root, "rev-parse", "--verify", "HEAD")

    def recorded(self, leaf: str) -> list[list[str]]:
        return read_jsonl(self.logs / leaf, missing_ok=True)

    @property
    def cargo(self) -> list[list[str]]:
        return self.recorded("cargo.jsonl")

    @property
    def vm(self) -> list[list[str]]:
        return self.recorded("vm.jsonl")

    def executed(self) -> str:
        path = self.logs / "executable.log"
        return path.read_text(encoding="utf-8") if path.is_file() else ""

    def selecting(self, package: str) -> list[list[str]]:
        return [command for command in self.cargo if package in selected_packages(command)]


def options(command: list[str], name: str) -> list[str]:
    return [command[index + 1] for index, argument in enumerate(command) if argument == name]


def selected_packages(command: list[str]) -> list[str]:
    return options(command, "-p")


def subcommand(command: list[str]) -> str:

    remaining = list(command)
    while remaining and remaining[0].startswith("--"):
        del remaining[:2]
    return remaining[0] if remaining else ""


def option(command: list[str], name: str) -> str | None:
    return command[command.index(name) + 1] if name in command else None


class FocusedRuntimeOutputIdentityTests(unittest.TestCase):
    """`make test-vm` reuses its focused runtime while the executables it built are unchanged
    (`focused_vm_runtime.prepare`, through `file_identity`). A VM run of the same worktree links those
    executables into its staging directory as it starts and unlinks them as it ends: that moves their
    link count and change time, never a byte, and must not cost a rebuild. Each neighbour acts after the
    file's first read and before the reader's second look."""

    def setUp(self) -> None:
        base = temp_dir(self)
        self.path = write_file(base / "target/release/seeddesk-example", b"focused runtime executable", executable=True)
        self.staging = base / "target/seeddesk-vm-staging/vm-run"
        self.staging.mkdir(parents=True)

    def identity_while(self, neighbour) -> dict[str, object]:
        import focused_vm_runtime
        read, calls = os.read, []
        def reading(descriptor: int, size: int) -> bytes:
            block = read(descriptor, size)
            if not calls:
                calls.append(block)
                neighbour()
            return block
        with mock.patch.object(focused_vm_runtime.os, "read", reading):
            return focused_vm_runtime.file_identity(self.path)

    def test_a_vm_run_linking_or_unlinking_an_executable_leaves_its_identity(self) -> None:
        import hashlib
        expected = {"sha256": hashlib.sha256(b"focused runtime executable").hexdigest(), "mode": 0o755}
        self.assertEqual(self.identity_while(lambda: os.link(self.path, self.staging / self.path.name)), expected)
        self.assertEqual(self.identity_while(lambda: (self.staging / self.path.name).unlink()), expected)

    def test_a_write_or_a_mode_change_while_it_is_read_is_still_refused(self) -> None:
        def grow() -> None:
            with self.path.open("ab") as stream:  # atomic-write: exempt the fixture's in-place writer is the subject
                stream.write(b" and more")
        for change in (grow, lambda: self.path.chmod(0o700)):
            with self.subTest(change=change), self.assertRaisesRegex(ValueError, "file changed while reading"):
                self.identity_while(change)


class FocusedVmCommandTests(unittest.TestCase):

    def focused_checkout(self) -> tuple[Path, Path]:
        base = temp_dir(self)
        root, logs = base / "checkout", base / "logs"
        for directory in (root / "scripts", root / "src", root / "tests/vm", logs):
            directory.mkdir(parents=True)

        copy_gate_scripts(
            root, "test-vm.sh",
            stand_ins=("cargo.sh", "app_catalog.py", "xwayland_server.py", "fault_runtime.py"),
        )
        write_files(
            root,
            {
                "scripts/fault_runtime.py": _helper_script(logs, "fault_runtime.jsonl", RECORDING_FAULT_RUNTIME),
                "scripts/cargo.sh": RECORDING_CARGO.format(
                    logs=os.fspath(logs), binaries=ROOT_BINARIES, mutator=MUTATOR_PACKAGE,
                    desktop=DESKTOP_PACKAGE, renderer=RENDERER_PACKAGE, merge_manager=MERGE_MANAGER_PACKAGE,
                ),
                "scripts/app_catalog.py": _helper_script(logs, "app_catalog.jsonl", RECORDING_APP_CATALOG),
                "scripts/xwayland_server.py": _helper_script(logs, "xwayland_server.jsonl", RECORDING_XWAYLAND_BUILD),
                "scripts/sdscheduler-build.sh": (
                    '#!/bin/sh\nset -eu\nmkdir -p target/release\n'
                    'printf "#!/bin/sh\\nexit 0\\n" > target/release/.sdscheduler.tmp\n'  # atomic-write: exempt fixture stand-in staging before atomic mv
                    'chmod 755 target/release/.sdscheduler.tmp\n'
                    'mv target/release/.sdscheduler.tmp target/release/sdscheduler\n'
                ),
                "tests/vm/vm_test.py": _helper_script(logs, "vm.jsonl"),
                "tests/vm/vm_case_applications.py": _helper_script(
                    logs, "vm_case_applications.jsonl", RECORDING_VM_CASE_APPLICATIONS,
                ),
                # Deciding whether the selection runs the file-operations probe also
                # needs the scenario package, so its builder records the selection.
                "tests/vm/vm_acceptance/file_ops_probe.py": _helper_script(logs, "file_ops_probe.jsonl"),
                "Cargo.toml": '[package]\nname = "seeddesk"\n',
                ".gitignore": "/target/\n/.artifacts/\n/tests/vm/artifacts/\n__pycache__/\n*.pyc\n",
                "apps/file-explorer/source.rs": "// recording app\n",
                "apps/seedterm/source.rs": "// recording app\n",
                "tests/vm/cursor_probe.rs": "// compiled probe\n",
            },
            executable=(
                "scripts/fault_runtime.py", "scripts/cargo.sh", "scripts/app_catalog.py",
                "scripts/xwayland_server.py", "scripts/sdscheduler-build.sh",
                "tests/vm/vm_test.py", "tests/vm/vm_case_applications.py",
                "tests/vm/vm_acceptance/file_ops_probe.py",
            ),
        )
        init_git_repo(root, commit_message="recording checkout")
        write_file(root / "dirty-source", "iterative VM repair\n")
        return root, logs

    def run_focused(
        self,
        mode: str,
        vm_case: str | None = None,
        *,
        previous: GateRun | None = None,
        staged: tuple[str, ...] | None = None,
        extra_environment: dict[str, str] | None = None,
        broker_active: bool = True,
        expect_status: int = 0,
    ) -> GateRun:
        root, logs = (previous.root, previous.logs) if previous else self.focused_checkout()
        environment = {**_clean_env(root.parent), "VM_MODE": mode, "SEEDDESK_MUTATOR_WORKTREE": os.fspath(root)}
        if broker_active:
            environment.update(ISOLATED, SEEDDESK_JOB_ID="focused-vm-fixture")
        if vm_case is not None:
            environment["VM_CASE"] = vm_case
        environment.update(extra_environment or {})
        if staged is not None:
            write_file(
                root / ".artifacts/focused-vm-selection/request",
                "".join(f"{line}\n" for line in (*staged[:6], "", *staged[6:])),
            )
        process = subprocess.run(
            [os.fspath(root / "scripts/test-vm.sh")],
            cwd=root, env=environment, text=True, capture_output=True,
        )
        self.assertEqual(
            process.returncode, expect_status,
            f"the focused VM command answered unexpectedly\nstdout:\n{process.stdout}\nstderr:\n{process.stderr}",
        )
        return GateRun(root, logs, process)

    def run_outer_staged(self, mode: str, vm_case: str, **extra: str) -> GateRun:
        client = write_script(
            temp_dir(self) / "build-client",
            '#!/bin/sh\nset -eu\ncat "$PWD/.artifacts/focused-vm-selection/request"\n',
        )
        return self.run_focused(
            mode,
            vm_case,
            broker_active=False,
            extra_environment={
                "SEEDDESK_MUTATOR_BUILD_SOCKET": "/dev/null",
                "SEEDDESK_MUTATOR_BUILD_CREDENTIAL": "credential",
                "SEEDDESK_MUTATOR_BUILD_CLIENT": os.fspath(client),
                **extra,
            },
        )

    def test_focused_runtime_carries_declared_data_into_its_frozen_snapshot(self) -> None:
        run = self.run_focused("full", "display-configuration")
        record_path = run.root / "target/focused-vm-runtime.json"
        record = record_path.read_bytes()
        outputs = json.loads(record)["outputs"]
        production = Path(option(run.vm[-1], "--compositor")).parent
        fault = Path(option(run.vm[-1], "--fault-compositor")).parent
        for asset in runtime_assets.ASSETS:
            with self.subTest(asset=asset.name):
                staged = production / asset.name
                self.assertTrue(staged.is_file(), "focused VM snapshot omitted required runtime data")
                # What the asset holds for this source tree; a generated
                # asset has no source file of its own to read.
                self.assertEqual(runtime_assets.read(asset, staged),
                                 runtime_assets.build(asset, run.root))
                self.assertIn(f"target/release/{asset.name}", outputs)
                self.assertFalse((fault / asset.name).exists(), "data has no instrumented fault twin")
        commands = run.cargo
        run = self.run_focused("full", "display-configuration", previous=run)
        self.assertEqual(run.cargo, commands, "verified data must retain focused runtime reuse")
        self.assertEqual(record_path.read_bytes(), record)

    def test_python_only_iterations_reuse_the_exact_runtime_outputs(self) -> None:
        run = self.run_focused("mutator", "interactive-exchange")
        record = run.root / "target/focused-vm-runtime.json"
        original_record = record.read_bytes()
        commands = run.cargo
        guest = run.vm[0]
        self.assertEqual(len(commands), RELEASE_BUILDS_PER_RUNTIME)

        # Both edited tracked Python and a new scenario are interpreted on the
        # next run; neither can change a compiled runtime artifact.
        scenario = run.root / "tests/vm/vm_test.py"
        write_file(scenario, scenario.read_text() + "\n# repaired scenario\n")
        write_file(run.root / "tests/vm/new_case.py", "# new scenario\n")
        run = self.run_focused("mutator", "interactive-exchange", previous=run)
        self.assertEqual(run.cargo, commands)
        self.assertEqual(run.vm, [guest, guest])
        self.assertEqual(len(run.recorded("app_catalog.jsonl")), 1)
        self.assertEqual(len(run.recorded("xwayland_server.jsonl")), 1)
        self.assertEqual(record.read_bytes(), original_record)
        self.assertIn("Reusing this worktree's focused VM runtime", run.process.stdout)

        # Committing the same on-disk input does not create a runtime change.
        commit_all(run.root, "Python repair", allow_empty=False)
        run = self.run_focused("mutator", "guest-preflight", previous=run)
        self.assertEqual(run.cargo, commands)
        self.assertEqual(record.read_bytes(), original_record)
        # The harness stages the runtime the preparation published: the
        # release outputs themselves, linked where no later build reaches.
        for argument, release in (("--compositor", "target/release/seeddesk"),
                                  ("--fault-compositor", ".artifacts/fault-target/release/seeddesk")):
            staged = Path(option(run.vm[-1], argument))
            self.assertEqual(staged.parent.parent.parent, run.root / "target/seeddesk-vm-runtimes")
            self.assertTrue(os.path.samefile(staged, run.root / release))

        manifest = run.root / "Cargo.toml"
        write_file(manifest, manifest.read_text() + "# runtime input changed\n")
        run = self.run_focused("mutator", "guest-preflight", previous=run)
        self.assertEqual(len(run.cargo), 2 * RELEASE_BUILDS_PER_RUNTIME)
        self.assertEqual(len(run.vm), 4)

    def test_compiled_probes_and_untracked_runtime_sources_force_a_rebuild(self) -> None:
        run = self.run_focused("full", "protocols")
        for name in ("tests/vm/cursor_probe.rs", "tests/vm/focused_app_standin.rs",
                     "new_runtime.rs", "scripts/new_helper.py"):
            with self.subTest(path=name):
                previous_count = len(run.cargo)
                write_file(run.root / name, "// new runtime source\n")
                run = self.run_focused("full", "protocols", previous=run)
                self.assertEqual(len(run.cargo), previous_count + RELEASE_BUILDS_PER_RUNTIME)

    def test_changed_application_selection_rebuilds_even_when_only_python_changed(self) -> None:
        run = self.run_focused("desktop", "reload")
        selector = run.root / "tests/vm/vm_case_applications.py"
        write_file(selector, selector.read_text().replace(RECORDED_VM_CASE_SELECTION, "seedterm"))
        run = self.run_focused("desktop", "reload", previous=run)
        self.assertEqual(len(run.cargo), 2 * RELEASE_BUILDS_PER_RUNTIME)
        self.assertEqual(options(run.recorded("app_catalog.jsonl")[-1], "--focused-vm-app"), ["seedterm"])
        run = self.run_focused("desktop", previous=run)
        self.assertEqual(len(run.cargo), 3 * RELEASE_BUILDS_PER_RUNTIME)
        self.assertNotIn("--focused-vm-selection", run.recorded("app_catalog.jsonl")[-1])

    def test_missing_altered_or_nonexecutable_outputs_rebuild(self) -> None:
        run = self.run_focused("desktop", "reload")
        for name, change in (
            ("target/release/seeddesk", "remove"),
            (".artifacts/fault-target/release/seeddesk-desktop", "alter"),
            ("target/release/seeddesk-app-seedterm", "remove"),
            ("target/release/seeddesk_vm_wayland_probe", "alter"),
            ("target/release/Xwayland", "chmod"),
        ):
            with self.subTest(path=name, change=change):
                count = len(run.cargo)
                output = run.root / name
                if change == "remove":
                    output.unlink()
                elif change == "chmod":
                    output.chmod(0o600)
                else:
                    # Same size and restored mtime still cannot hide changed bytes.
                    metadata = output.stat()
                    contents = output.read_bytes()
                    write_file(output, b"!" + contents[1:])
                    os.utime(output, ns=(metadata.st_atime_ns, metadata.st_mtime_ns))
                run = self.run_focused("desktop", "reload", previous=run)
                self.assertEqual(len(run.cargo), count + RELEASE_BUILDS_PER_RUNTIME)

    def test_corrupt_records_and_records_from_another_worktree_cannot_skip(self) -> None:
        run = self.run_focused("mutator")
        record = run.root / "target/focused-vm-runtime.json"
        for content in ("{", "[]", "{}"):
            with self.subTest(content=content):
                count = len(run.cargo)
                write_file(record, content)
                run = self.run_focused("mutator", previous=run)
                self.assertEqual(len(run.cargo), count + RELEASE_BUILDS_PER_RUNTIME)
        copied = run.root.parent / "copied"
        shutil.copytree(run.root, copied)
        copy = GateRun(copied, run.logs, run.process)
        count = len(run.cargo)
        copy = self.run_focused("mutator", previous=copy)
        self.assertEqual(len(copy.cargo), count + RELEASE_BUILDS_PER_RUNTIME)

    def test_unreadable_or_nonregular_records_rebuild_without_blocking(self) -> None:
        run = self.run_focused("mutator")
        record = run.root / "target/focused-vm-runtime.json"
        for kind in ("unreadable", "fifo", "directory"):
            with self.subTest(kind=kind):
                count = len(run.cargo)
                record.unlink()
                if kind == "unreadable":
                    write_file(record, "unreadable")
                    record.chmod(0)
                elif kind == "fifo":
                    os.mkfifo(record)
                else:
                    record.mkdir()
                run = self.run_focused("mutator", previous=run)
                self.assertEqual(len(run.cargo), count + RELEASE_BUILDS_PER_RUNTIME)
        self.assertIn("reuse record could not be saved", run.process.stdout)

    def test_failed_build_invalidates_the_record_and_never_runs_a_guest(self) -> None:
        run = self.run_focused("desktop")
        write_script(run.root / "scripts/build-vm-runtime.sh", "#!/bin/sh\nexit 23\n")
        run = self.run_focused("desktop", previous=run, expect_status=23)
        self.assertEqual(len(run.vm), 1)
        self.assertFalse((run.root / "target/focused-vm-runtime.json").exists())

    def test_source_changes_during_a_reused_guest_still_refuse_the_result(self) -> None:
        run = self.run_focused("desktop")
        scenario = run.root / "tests/vm/vm_test.py"
        write_file(scenario, scenario.read_text() + '\nstaged = Path("Cargo.toml.partial")\n'
                   'staged.write_text("changed during guest")\nstaged.replace("Cargo.toml")\n')
        run = self.run_focused("desktop", previous=run, expect_status=1)
        self.assertEqual(len(run.cargo), RELEASE_BUILDS_PER_RUNTIME)
        self.assertEqual(len(run.vm), 2)
        self.assertIn("refusing the mixed result", run.process.stderr)

    def test_runtime_preparation_preserves_inherited_descriptors_and_build_status(self) -> None:
        root, _logs = self.focused_checkout()
        write_script(root / "scripts/build-vm-runtime.sh", '''#!/usr/bin/env python3
import os
assert os.read(int(os.environ["TEST_RECEIPT_FD"]), 32) == b"inherited receipt"
raise SystemExit(29)
''')
        with tempfile.TemporaryFile() as receipt:
            receipt.write(b"inherited receipt")
            receipt.seek(0)
            result = subprocess.run(
                [sys.executable, str(root / "scripts/focused_vm_runtime.py"), "a" * 40, "COMPLETE"],
                env={**os.environ, "TEST_RECEIPT_FD": str(receipt.fileno())},
                pass_fds=(receipt.fileno(),), capture_output=True, text=True,
            )
        self.assertEqual(result.returncode, 29, result.stderr)
        self.assertFalse((root / "target/focused-vm-runtime.json").exists())

    def test_dirty_iteration_builds_only_runtime_artifacts_and_one_selected_layer(self) -> None:
        run = self.run_focused("full")

        self.assertEqual([entry[0] for entry in run.recorded("app_catalog.jsonl")], ["build"])
        # A layer with no selected case runs the mode's whole acceptance list,
        # so it prepares every application exactly as it always did.
        catalog = run.recorded("app_catalog.jsonl")[0]
        self.assertNotIn("--focused-vm-selection", catalog)
        self.assertNotIn("--focused-vm-app", catalog)
        self.assertEqual(
            run.recorded("vm_case_applications.jsonl"),
            [["--mode", "full", "--case", ""]],
        )
        self.assertEqual(len(run.cargo), RELEASE_BUILDS_PER_RUNTIME)
        self.assertTrue(all(subcommand(command) == "build" for command in run.cargo))
        self.assertTrue(all("--all-features" not in command for command in run.cargo),
                        "no release build compiles a fault variant")
        build_id = option(run.cargo[0], "--build-id")
        self.assertEqual(
            run.recorded("fault_runtime.jsonl"),
            [["build", "--without-mutator", build_id], ["catalog", "--without-mutator", build_id]],
        )
        self.assertTrue(all("fmt" not in command for command in run.cargo))
        self.assertTrue(all("clippy" not in command for command in run.cargo))
        self.assertTrue(all("test" not in command for command in run.cargo))
        self.assertTrue(all("-dirty" in (option(command, "--build-id") or "") for command in run.cargo))

        self.assertEqual(len(run.vm), 1)
        self.assertEqual(option(run.vm[0], "--mode"), "full")
        self.assertIn("Starting only the focused full VM layer", run.process.stdout)
        self.assertIn("cannot accept the revision", run.process.stdout)
        self.assertIn("final clean commit still requires make check", run.process.stdout)

    def test_one_declared_case_is_forwarded_as_a_diagnostic(self) -> None:
        run = self.run_focused("desktop", "reload")

        self.assertEqual(len(run.vm), 1)
        self.assertEqual(option(run.vm[0], "--mode"), "desktop")
        self.assertEqual(option(run.vm[0], "--case"), "reload")
        self.assertIn(
            "diagnostic case reload and its declared prerequisites",
            run.process.stdout,
        )
        self.assertIn("This was diagnostic only", run.process.stdout)
        self.assertNotIn("--repeat", run.vm[0])

    def test_repetitions_reach_the_harness_through_the_staged_handoff(self) -> None:
        """Repetition parameters bypass the broker protocol via the staged handoff because an
        already-running trusted broker only speaks the mode.
        """
        run = self.run_focused(
            "desktop", staged=("desktop", "reload", "25", "1", "narrow", "abcdef")
        )

        self.assertEqual(len(run.vm), 1)
        self.assertEqual(option(run.vm[0], "--mode"), "desktop")
        self.assertEqual(option(run.vm[0], "--case"), "reload")
        self.assertEqual(option(run.vm[0], "--repeat"), "25")
        self.assertEqual(option(run.vm[0], "--repetition-first"), "1")
        self.assertEqual(option(run.vm[0], "--repetition-profile"), "narrow")
        self.assertEqual(option(run.vm[0], "--repetition-seed"), "abcdef")
        self.assertIn("repeating it 25 times from one guest snapshot", run.process.stdout)
        self.assertIn("passed every one of its 25 repetitions", run.process.stdout)
        self.assertIn("still requires make check", run.process.stdout)

    def test_the_outer_invocation_stages_what_the_isolated_one_reads(self) -> None:
        """Outer-staged format must match isolated re-entry's reader: the agent sandbox lacks KVM,
        so a parameter shape mismatch would fail minutes into a broker build.
        """
        run = self.run_outer_staged(
            "desktop", "reload",
            VM_REPEAT="25", VM_REPEAT_FIRST="7", VM_PROFILE="narrow-paced", VM_SEED="abcdef",
        )
        self.assertEqual(run.vm, [], "the outer half must build and run nothing")
        self.assertEqual(
            run.process.stdout.splitlines(),
            ["desktop", "reload", "25", "7", "narrow-paced", "abcdef", ""],
        )

    def test_a_staged_handoff_that_names_another_case_is_refused(self) -> None:
        run = self.run_focused(
            "desktop",
            "printing",
            staged=("desktop", "reload", "", "", "", ""),
            expect_status=1,
        )
        self.assertEqual(run.vm, [])
        self.assertIn("names a different case", run.process.stderr)

    def test_keep_going_crosses_the_existing_broker_handoff_without_a_crate_change(self):
        run = self.run_outer_staged("desktop", "reload", VM_KEEP_GOING="1")
        self.assertEqual(run.process.stdout.splitlines(), ["desktop", "reload", "", "", "", "", "", "1"])
        self.assertEqual(run.vm, [])
        run = self.run_focused("desktop", "reload", staged=("desktop", "reload", "", "", "", "", "1"))
        self.assertIn("--keep-going", run.vm[0])

    def test_keep_going_validation_precedes_any_build(self):
        for extra, message in (({"VM_KEEP_GOING": "yes"}, "must be 0 or 1"),
                               ({"VM_KEEP_GOING": "1", "VM_REPEAT": "2"}, "cannot be combined")):
            with self.subTest(extra=extra):
                run = self.run_focused("desktop", "reload", extra_environment=extra, expect_status=2)
                self.assertEqual(run.cargo, [])
                self.assertEqual(run.vm, [])
                self.assertIn(message, run.process.stderr)

    def test_repetition_parameters_are_validated_before_anything_is_built(self) -> None:
        for staged, expected in (
            (("desktop", "reload", "0", "", "", ""), "whole number from 1 through 64"),
            (("desktop", "reload", "65", "", "", ""), "whole number from 1 through 64"),
            (("desktop", "reload", "", "", "narrow", ""), "need VM_REPEAT"),
            (("desktop", "", "3", "", "", ""), "needs the case to repeat"),
            (("desktop", "reload", "3", "", "", "NOTHEX"), "lowercase hexadecimal"),
        ):
            with self.subTest(staged=staged):
                run = self.run_focused("desktop", staged=staged, expect_status=2)
                self.assertEqual(run.vm, [])
                self.assertEqual(run.cargo, [])
                self.assertIn(expected, run.process.stderr)

    def test_a_selected_case_narrows_the_applications_its_support_build_compiles(self) -> None:
        """Resolves the case's app list before any build so support compiles only needed apps rather
        than every `apps/` target, forwarding one flag per app to the catalog helper.
        """
        run = self.run_focused("desktop", "reload")

        self.assertEqual(
            run.recorded("vm_case_applications.jsonl"),
            [["--mode", "desktop", "--case", "reload"]],
        )
        self.assertEqual(run.recorded("file_ops_probe.jsonl"), [["desktop", "reload"]])
        catalog = run.recorded("app_catalog.jsonl")
        self.assertEqual(len(catalog), 1)
        self.assertIn("--focused-vm-selection", catalog[0])
        self.assertEqual(options(catalog[0], "--focused-vm-app"), RECORDED_VM_CASE_SELECTION.split())

    def test_fault_mutator_is_omitted_for_non_consumers_and_rebuilt_when_selection_needs_it(self) -> None:
        run = self.run_focused("desktop", "reload")
        build_id = option(run.cargo[0], "--build-id")
        self.assertEqual(
            run.recorded("fault_runtime.jsonl"),
            [["build", "--without-mutator", build_id], ["catalog", "--without-mutator", build_id]],
        )
        snapshots = run.root / "target/seeddesk-vm-runtimes"
        self.assertTrue((snapshots / "current").is_symlink())
        self.assertFalse((snapshots / "current-mutator").exists())

        # Switching to a case that requires the fault Mutator must invalidate
        # the reuse record and build with the fault Mutator included.
        run = self.run_focused("mutator", "lifecycle", previous=run)
        self.assertEqual(len(run.cargo), 2 * RELEASE_BUILDS_PER_RUNTIME)
        self.assertEqual(
            run.recorded("fault_runtime.jsonl")[-2:],
            [["build", build_id], ["catalog", build_id]],
        )
        self.assertTrue((snapshots / "current-mutator").is_symlink())

    def test_focused_runtime_builds_production_and_fault_serially_with_bounded_cargo_jobs(self) -> None:
        root, logs = self.focused_checkout()
        timeline = logs / "timeline.jsonl"
        cargo_path = root / "scripts/cargo.sh"
        write_file(
            cargo_path,
            cargo_path.read_text(encoding="utf-8") + f"""
with open({os.fspath(timeline)!r}, "a", encoding="utf-8") as _t:
    _t.write(json.dumps({{"step": "cargo", "jobs": os.environ.get("SEEDDESK_GATE_CARGO_JOBS")}}) + "\\n")
""",
            executable=True,
        )
        fault_path = root / "scripts/fault_runtime.py"
        write_file(
            fault_path,
            fault_path.read_text(encoding="utf-8") + f"""
import os as _os
with open({os.fspath(timeline)!r}, "a", encoding="utf-8") as _t:
    _t.write(json.dumps({{"step": "fault-" + sys.argv[1], "jobs": _os.environ.get("SEEDDESK_GATE_CARGO_JOBS")}}) + "\\n")
""",
            executable=True,
        )
        run = self.run_focused(
            "full", "protocols-x11",
            previous=GateRun(root, logs, subprocess.CompletedProcess([], 0, "", "")),
            extra_environment={"SEEDDESK_GATE_CARGO_JOBS": "16"},
        )
        entries = read_jsonl(timeline)
        steps = [entry["step"] for entry in entries]
        last_cargo = max(index for index, step in enumerate(steps) if step == "cargo")
        first_fault = min(index for index, step in enumerate(steps) if step == "fault-build")
        self.assertLess(last_cargo, first_fault, f"fault build started before release builds finished: {steps}")
        for entry in entries:
            self.assertIsNotNone(entry["jobs"])
            self.assertLessEqual(int(entry["jobs"]), 6, entry)
        self.assertEqual(len(run.vm), 1)

    def test_focused_cargo_jobs_budget_respects_memory_ceiling_and_lower_caps(self) -> None:
        import focused_vm_runtime

        with mock.patch.object(focused_vm_runtime, "cgroup_memory_ceiling_bytes", return_value=16 << 30):
            self.assertEqual(focused_vm_runtime.focused_cargo_jobs_budget({}), 6)
            self.assertEqual(focused_vm_runtime.focused_cargo_jobs_budget({"SEEDDESK_GATE_CARGO_JOBS": "12"}), 6)
            self.assertEqual(focused_vm_runtime.focused_cargo_jobs_budget({"SEEDDESK_GATE_CARGO_JOBS": "3"}), 3)
            self.assertEqual(focused_vm_runtime.focused_cargo_jobs_budget({"SEEDDESK_TEST_WORKER_CPUS": "2"}), 2)
        with mock.patch.object(focused_vm_runtime, "cgroup_memory_ceiling_bytes", return_value=12 << 30):
            self.assertEqual(focused_vm_runtime.focused_cargo_jobs_budget({}), 4)
        with mock.patch.object(focused_vm_runtime, "cgroup_memory_ceiling_bytes", return_value=8 << 30):
            self.assertEqual(focused_vm_runtime.focused_cargo_jobs_budget({}), 2)
        with mock.patch.object(focused_vm_runtime, "cgroup_memory_ceiling_bytes", return_value=4 << 30):
            self.assertEqual(focused_vm_runtime.focused_cargo_jobs_budget({}), 1)

    def test_prepare_production_restores_matching_components_and_compiles_only_missed(self) -> None:
        import focused_vm_runtime
        import runtime_components

        root, _logs = self.focused_checkout()
        asked: list[str] = []
        built_commands: list[list[str]] = []
        catalog_calls: list[str] = []

        def fake_reuse(_root: Path, job: str, _env: object, *, build_id: str | None = None) -> str:
            asked.append(job)
            if job == "build-runtime-root":
                raise runtime_components.NotReused("root input changed")
            return "a" * 64

        def fake_run(command: list[str], **_kwargs: object) -> subprocess.CompletedProcess:
            built_commands.append(list(command))
            return subprocess.CompletedProcess(command, 0)

        env = {
            "SEEDDESK_COMPONENT_STORE_READ_ONLY": os.fspath(root / "store"),
            runtime_components.GIVEN_KEYS_ENVIRONMENT: json.dumps({"build-runtime-root": "a" * 64}),
        }
        with mock.patch.dict(os.environ, env, clear=False), \
                mock.patch.object(runtime_components, "reuse_for_focused", side_effect=fake_reuse), \
                mock.patch.object(runtime_components, "load_apps", return_value=()), \
                mock.patch.object(runtime_components, "build_catalog",
                                  side_effect=lambda _r, bid, _apps: catalog_calls.append(bid)), \
                mock.patch.object(focused_vm_runtime.subprocess, "run", side_effect=fake_run):
            status = focused_vm_runtime.prepare_production(root, root / "target", "a" * 40)

        self.assertEqual(status, 0)
        self.assertEqual(len(asked), RELEASE_BUILDS_PER_RUNTIME)
        self.assertEqual(len(built_commands), 1)
        self.assertEqual(options(built_commands[0], "--component"), ["root"])
        self.assertEqual(catalog_calls, ["a" * 40])

    def test_submit_command_forwards_reuse_environments_when_available(self) -> None:
        import focused_vm_runtime

        root = temp_dir(self)
        fake_env = {
            "SEEDDESK_CHECKED_TEST_ENVIRONMENTS": '{"build-rust-desktop-all-features":{}}',
            "SEEDDESK_RUNTIME_COMPONENT_KEYS": '{"build-runtime-desktop":"' + ("b" * 64) + '"}',
        }
        with mock.patch.object(focused_vm_runtime, "scheduler_reuse_environment", return_value=fake_env):
            command = focused_vm_runtime.submit_command(
                root, {"VM_MODE": "full", "VM_CASE": "protocols-x11"},
            )
        self.assertIn("--export-evidence", command)
        self.assertIn("--env", command)
        env_args = options(command, "--env")
        self.assertIn(f"SEEDDESK_CHECKED_TEST_ENVIRONMENTS={fake_env['SEEDDESK_CHECKED_TEST_ENVIRONMENTS']}", env_args)
        self.assertIn(f"SEEDDESK_RUNTIME_COMPONENT_KEYS={fake_env['SEEDDESK_RUNTIME_COMPONENT_KEYS']}", env_args)

    def test_scheduler_reuse_environment_skips_clean_check_for_dirty_focused_runs(self) -> None:
        import focused_vm_runtime
        import gate_plan

        root = temp_dir(self)
        seen_kwargs: list[dict[str, object]] = []

        def fake_plan(_root: Path, **kwargs: object) -> dict[str, object]:
            seen_kwargs.append(kwargs)
            return {
                "named_environments": {
                    "build-rust-root-all-features": {"rustc": "1.80"},
                    "build-rust-desktop-all-features": {"rustc": "1.80"},
                    "build-rust-merge-manager-fault": {"rustc": "1.80"},
                },
                "named_keys": {
                    "build-runtime-desktop": "a" * 64,
                    "build-xserver": "b" * 64,
                },
            }

        with mock.patch.object(gate_plan, "plan_document", side_effect=fake_plan):
            env = focused_vm_runtime.scheduler_reuse_environment(root, vm_mode="full", vm_case="protocols-x11")

        self.assertEqual(len(seen_kwargs), 1)
        self.assertTrue(seen_kwargs[0]["skip_clean_check"])
        self.assertTrue(seen_kwargs[0]["ignore_proofs"])
        self.assertIn("SEEDDESK_CHECKED_TEST_ENVIRONMENTS", env)
        self.assertIn("SEEDDESK_RUNTIME_COMPONENT_KEYS", env)
        self.assertNotIn("build-rust-mutator-fault", json.loads(env["SEEDDESK_CHECKED_TEST_ENVIRONMENTS"]))


RECORDING_JOB_GATE = '''#!/usr/bin/env python3
"""Stands in for the job gate: records how the gate script asked it to run and
what it was handed, and leaves the release outputs a runtime hand-over builds."""

import json
import os
from pathlib import Path
import sys

arguments = sys.argv[1:]
root = Path(arguments[arguments.index("--root") + 1])
record = {{
    "arguments": arguments,
    "proof_store": os.environ.get("SEEDDESK_PROOF_STORE"),
    "component_store": os.environ.get("SEEDDESK_COMPONENT_STORE"),
    "attempt": os.environ.get("SEEDDESK_GATE_PROGRESS_ATTEMPT"),
    "handoff": sorted(name for name in os.environ if name.startswith("SEEDDESK_ARTIFACT_")),
    "own_lock": os.environ.get("SEEDDESK_TEST_ALL_CANONICAL_LOCK_HELD"),
    "declared_hand_over": os.environ.get("SEEDDESK_GATE_HAND_OVER"),
}}
with (Path({logs!r}) / "job_gate.jsonl").open("a", encoding="utf-8") as log:
    log.write(json.dumps(record) + "\\n")
if "--hand-over" in arguments and arguments[arguments.index("--hand-over") + 1] == "runtime":
    release = root / "target/release"
    release.mkdir(parents=True, exist_ok=True)
    for name in ("seeddesk", "seeddeskctl", "seeddesk-desktop"):
        staged = release / (name + ".partial")
        staged.write_text("#!/bin/sh\\nexit 0\\n")
        staged.chmod(0o755)
        staged.replace(release / name)
raise SystemExit(int(os.environ.get("SEEDDESK_TEST_GATE_STATUS", "0")))
'''


class JobGateEntryTests(unittest.TestCase):

    maxDiff = None

    def gate(
        self,
        *,
        arguments: tuple[str, ...] = (),
        environment: dict[str, str] | None = None,
        worktree: bool = True,
        omit: tuple[str, ...] = (),
        expected_status: int = 0,
    ) -> GateRun:
        base = temp_dir(self)
        root, logs = base / "checkout", base / "logs"
        (root / "scripts").mkdir(parents=True)
        logs.mkdir(parents=True)
        copy_gate_scripts(
            root, "test-all.sh",
            stand_ins=(*omit, "flake_gate.py", "test_jobs.py", "host_requirements.py",
                       "test_job_gate.py"),
        )
        storage_helper = root / "scripts/host_storage.py"
        write_file(storage_helper, storage_helper.read_text().replace(
            "def check(needs: list[Need]) -> None:",
            "def check(needs: list[Need]) -> None:\n    return  # the recorders allocate no build or VM payload"))
        for stem, status_env in (
            ("flake_gate", "SEEDDESK_TEST_FLAKE_STATUS"),
            ("test_jobs", "SEEDDESK_TEST_JOBS_STATUS"),
            ("host_requirements", "SEEDDESK_TEST_HOST_REQUIREMENTS_STATUS"),
        ):
            write_script(
                root / f"scripts/{stem}.py",
                _helper_script(logs, f"{stem}.jsonl", f"import os\nsys.exit(int(os.environ.get({status_env!r}, '0')))\n"),
            )
        write_script(root / "scripts/test_job_gate.py", RECORDING_JOB_GATE.format(logs=os.fspath(logs)))
        write_file(root / ".gitignore", "/target/\n/.artifacts/\n__pycache__/\n*.pyc\n")
        init_git_repo(root, branch=None, commit_message="recording checkout")

        variables = _clean_env(base)
        if worktree:
            # Names this exact checkout, which keeps the gate out of the
            # canonical checkout's store and lock.
            variables["SEEDDESK_MUTATOR_WORKTREE"] = os.fspath(root)
        variables.update(environment or {})
        process = subprocess.run(
            [os.fspath(root / "scripts/test-all.sh"), *arguments],
            cwd=root, env=variables, text=True, capture_output=True, timeout=120,
        )
        self.assertEqual(
            process.returncode, expected_status,
            f"the recording gate answered unexpectedly\nstdout:\n{process.stdout}\nstderr:\n{process.stderr}",
        )
        return GateRun(root, logs, process)

    @staticmethod
    def hand_over(run: GateRun) -> str | None:
        [record] = run.recorded("job_gate.jsonl")
        return option(record["arguments"], "--hand-over")

    def test_test_fast_preserves_the_three_isolated_cargo_selections(self) -> None:
        makefile = (ROOT / "scripts/account.mk").read_text(encoding="utf-8")
        target = makefile[makefile.index("test-fast:\n") :]
        target = target[: target.index("\ndependency-updates:")]

        self.assertNotIn("fmt --all", target)
        self.assertNotIn("clippy --all-targets", target)
        self.assertNotIn("test --all-targets", target)
        self.assertIn(
            "clippy --release -p seeddesk -p seeddesk-ui -p seeddesk-appearance -p seeddesk-text "
            "-p seeddesk-interaction -p seeddesk-accessibility -p seeddesk-gpu -p seeddesk-scene -p seeddesk-render -p seeddesk-renderer -p seeddesk-atomic-file "
            "-p seeddesk-wait -p seeddesk-sound -p seeddesk-asset-repositories -p seeddesk-protocol-clients "
            "-p seeddesk-core --all-targets --all-features",
            target,
        )
        self.assertIn("desktop-lane.sh --check-only", target)
        self.assertIn("mutator-lane.sh --check-only", target)

    def test_the_mutator_build_result_does_not_guess_which_offer_is_available(self) -> None:
        build = (ROOT / "scripts/check.sh").read_text(encoding="utf-8")
        self.assertIn("Mutator revision $ACCEPTED_HEAD passed", build)
        self.assertIn("the Mutator classifies the exact revision", build)
        self.assertNotIn("Return to its chat and use Try this version", build)
        self.assertNotIn("Mutator preview $ACCEPTED_HEAD passed", build)

    def test_the_gate_validates_its_test_jobs_first_and_stops_on_a_problem(self) -> None:
        refused = self.gate(environment={"SEEDDESK_TEST_JOBS_STATUS": "1"}, expected_status=1)
        self.assertEqual([command[-1] for command in refused.recorded("test_jobs.jsonl")], ["check"])
        self.assertEqual(sorted(path.name for path in refused.logs.iterdir()), ["test_jobs.jsonl"],
                         "the validation precedes the Flake Gate and every job")
        self.assertIn("\"Keep every file's tjm.json entry current\" in docs/agents/validation.md", refused.process.stderr)
        self.assertFalse((refused.root / "target").exists())
        run = self.gate()
        self.assertEqual([command[-1] for command in run.recorded("test_jobs.jsonl")], ["check"])
        self.assertEqual(len(run.recorded("job_gate.jsonl")), 1)

    def test_the_gate_refuses_outstanding_flake_tests_before_any_job(self) -> None:
        refused = self.gate(environment={"SEEDDESK_TEST_FLAKE_STATUS": "78"}, expected_status=78)
        self.assertEqual(refused.recorded("flake_gate.jsonl"), [["check"]])
        self.assertEqual(sorted(path.name for path in refused.logs.iterdir()),
                         ["flake_gate.jsonl", "test_jobs.jsonl"])
        run = self.gate()
        self.assertEqual(run.recorded("flake_gate.jsonl"), [["check"]])

    def test_the_gate_refuses_a_machine_missing_a_package_before_any_job(self) -> None:
        """A missing package fails tests for that alone, hours in; the gate
        says so first, as a host condition, and builds and runs nothing."""
        refused = self.gate(environment={"SEEDDESK_TEST_HOST_REQUIREMENTS_STATUS": "78"}, expected_status=78)
        self.assertEqual(refused.recorded("host_requirements.jsonl"),
                         [["--root", os.fspath(refused.root), "gate"]])
        self.assertEqual(refused.recorded("job_gate.jsonl"), [])
        run = self.gate()
        self.assertEqual(run.recorded("host_requirements.jsonl"), [["--root", os.fspath(run.root), "gate"]])
        self.assertEqual(len(run.recorded("job_gate.jsonl")), 1)

    def test_a_passing_gate_runs_the_job_gate_once_and_says_so(self) -> None:
        run = self.gate()
        [record] = run.recorded("job_gate.jsonl")
        self.assertEqual(record["arguments"], ["run", "--root", os.fspath(run.root)])
        self.assertIsNone(record["proof_store"], "a chat is handed its store; the gate never derives one")
        self.assertIn("All mandatory SeedDesk acceptance jobs for this revision passed", run.process.stdout)
        failed = self.gate(environment={"SEEDDESK_TEST_GATE_STATUS": "1"}, expected_status=1)
        self.assertNotIn("passed", failed.process.stdout)

    def test_what_the_gate_hands_over_follows_its_caller(self) -> None:
        for environment, worktree, expected in (
            # A caller that declares nothing takes the complete runtime: a
            # chat's broker or a merge manager from before the job gate.
            (ISOLATED, True, "runtime"),
            ({"SEEDDESK_GATE_LANDING": "1", "SEEDDESK_ISOLATED_VALIDATION": "1"}, True, "runtime"),
            # make check and a launch in the canonical checkout stage a runtime.
            ({"SEEDDESK_CANONICAL_OPERATION_LOCK_HELD": "1"}, False, "runtime"),
            # A person's own make test-all hands nothing to anyone.
            ({}, True, None),
            ({}, False, None),
        ):
            with self.subTest(environment=environment, worktree=worktree):
                run = self.gate(environment=environment, worktree=worktree)
                self.assertEqual(self.hand_over(run), expected)

    def test_a_launcher_that_classified_its_preview_declares_what_the_gate_hands_over(self) -> None:
        for declared, expected in (
            # The launcher's word replaces the default either way.
            ("none", None),
            ("runtime", "runtime"),
            ("apps", "apps"),
            ("apps first-app second-app", "apps first-app second-app"),
        ):
            with self.subTest(declared=declared):
                run = self.gate(environment={**ISOLATED, "SEEDDESK_GATE_HAND_OVER": declared})
                self.assertEqual(self.hand_over(run), expected)
                [record] = run.recorded("job_gate.jsonl")
                self.assertIsNone(record["declared_hand_over"], "the declaration is for this gate, never a job")
        refused = self.gate(environment={**ISOLATED, "SEEDDESK_GATE_HAND_OVER": "everything"},
                            expected_status=2)
        self.assertIn("SEEDDESK_GATE_HAND_OVER names", refused.process.stderr)
        self.assertEqual(refused.recorded("job_gate.jsonl"), [], "nothing runs on a declaration it cannot read")
        # The Full Repository diagnostic hands nothing over, whatever it is told.
        diagnostic = self.gate(arguments=("--full-repository",),
                               environment={**ISOLATED, "SEEDDESK_GATE_HAND_OVER": "runtime"})
        self.assertIsNone(self.hand_over(diagnostic))

    def test_a_run_of_its_own_hands_the_runtime_over_only_when_it_declares_it(self) -> None:
        # Canonical prebuild (`make build`) without a caller declaration hands over nothing, keeping
        # runtime components only in the component store (`TESTING.md`, "The runtime component
        # store").
        self.assertIsNone(self.hand_over(self.gate(worktree=False)))
        declared = self.gate(worktree=False, environment={"SEEDDESK_GATE_HAND_OVER": "runtime"})
        self.assertEqual(self.hand_over(declared), "runtime")

    def test_the_canonical_checkout_names_its_proof_store_and_holds_the_canonical_lock(self) -> None:
        run = self.gate(worktree=False)
        [record] = run.recorded("job_gate.jsonl")
        common = git(run.root, "rev-parse", "--path-format=absolute", "--git-common-dir")
        self.assertEqual(record["proof_store"], os.path.join(common, "seeddesk/proofs"))
        self.assertEqual(record["component_store"], os.path.join(common, "seeddesk/component-outputs"))
        self.assertEqual(record["own_lock"], "1", "a gate run on its own holds the canonical lock itself")
        self.assertTrue(Path(common, "seeddesk/canonical-operation.lock").is_file())
        # make check already holds that lock for its gate.
        held = self.gate(worktree=False, environment={"SEEDDESK_CANONICAL_OPERATION_LOCK_HELD": "1"})
        self.assertIsNone(held.recorded("job_gate.jsonl")[0]["own_lock"])

    def test_a_passing_gate_freezes_its_release_outputs_once_for_its_caller(self) -> None:
        quarantine_parent = temp_dir(self)
        quarantine = quarantine_parent / "release"
        quarantine.mkdir()
        socket_name = "@seeddesk-test-handoff-" + os.urandom(8).hex()
        credential = os.urandom(16).hex()
        ready = quarantine_parent / "ready"
        handoff_env = {
            "SEEDDESK_CANONICAL_OPERATION_LOCK_HELD": "1",
            "SEEDDESK_ARTIFACT_HANDOFF_SOCKET": socket_name,
            "SEEDDESK_ARTIFACT_HANDOFF_CREDENTIAL": credential,
            "SEEDDESK_ARTIFACT_QUARANTINE": os.fspath(quarantine),
        }
        for status in (1, 0):
            with self.subTest(status=status):
                release = temp_dir(self)
                server = subprocess.Popen(
                    [sys.executable, "-B", os.fspath(ROOT / "scripts/artifact-handoff.py"), "server",
                     "--socket", socket_name, "--credential-environment", "--expected-uid", str(os.getuid()),
                     "--source-directory", os.fspath(release), "--destination-directory", os.fspath(quarantine),
                     "--ready-file", os.fspath(ready)],
                    env={**os.environ, "SEEDDESK_ARTIFACT_HANDOFF_SERVER_CREDENTIAL": credential},
                )
                try:
                    def serving():
                        self.assertIsNone(server.poll(), "the handoff server ended before it was ready")
                        return ready.exists()

                    wait_until(serving, seconds=30, what="the handoff server becoming ready",
                               watching=(ready.parent,), exits=(server.pid,))
                    # The recorder builds into its own checkout; point the
                    # server's source there by linking it once the checkout exists.
                    if status:
                        run = self.gate(
                            worktree=False,
                            environment={**handoff_env, "SEEDDESK_TEST_GATE_STATUS": str(status)},
                            expected_status=status,
                        )
                        self.assertEqual(os.listdir(quarantine), [], "a failed gate freezes nothing")
                        [record] = run.recorded("job_gate.jsonl")
                        self.assertEqual(record["handoff"], [], "no job is ever handed the capability")
                        continue
                    for name in ("seeddesk", "seeddeskctl", "seeddesk-desktop"):
                        write_script(release / name, "#!/bin/sh\nexit 0\n")
                    run = self.gate(worktree=False, environment=handoff_env)
                    server.wait(timeout=60)
                    self.assertEqual(server.returncode, 0)
                    self.assertEqual(sorted(os.listdir(quarantine)), ["seeddesk", "seeddesk-desktop", "seeddeskctl"])
                    self.assertEqual(self.hand_over(run), "runtime")
                    self.assertIn("frozen for its caller", run.process.stdout)
                finally:
                    if server.poll() is None:
                        server.kill()
                        server.wait()
                    ready.unlink(missing_ok=True)

    def test_the_full_repository_diagnostic_runs_every_job_and_hands_nothing_over(self) -> None:
        run = self.gate(arguments=("--full-repository", "--profile=light"), environment=ISOLATED)
        [record] = run.recorded("job_gate.jsonl")
        # Its own machinery runs the tree check beside the source capture (`test_job_gate.TreeCheck`).
        self.assertEqual(record["arguments"], ["run", "--root", os.fspath(run.root), "--full-repository", "--tree-check"])
        self.assertEqual(run.recorded("test_jobs.jsonl"), [], "the shell ran the tree check before the capture")
        self.assertEqual(run.recorded("flake_gate.jsonl"), [], "the diagnostic qualifies and accepts nothing")

    def test_an_observer_level_changes_nothing_the_gate_runs(self) -> None:
        for arguments in (("--profile",), ("--profile=light",), ("--profile=heavy",)):
            with self.subTest(arguments=arguments):
                observed = self.gate(arguments=arguments)
                self.assertEqual(observed.recorded("job_gate.jsonl")[0]["arguments"],
                                 ["run", "--root", os.fspath(observed.root)])
                self.assertIn("no separate profile is kept", observed.process.stdout)

    def test_arguments_the_gate_does_not_know_are_refused(self) -> None:
        for arguments in (["--profile", "--profile"], ["--full-repository", "--full-repository"],
                          ["--profile=heavy", "--profile=light"], ["--observe"]):
            with self.subTest(arguments=arguments):
                process = subprocess.run(
                    [os.fspath(ROOT / "scripts/test-all.sh"), *arguments],
                    env={"PATH": "/usr/bin:/bin", "HOME": "/nonexistent", "LANG": "C.UTF-8"},
                    text=True, capture_output=True, timeout=60,
                )
                self.assertEqual(process.returncode, 2, process.stdout + process.stderr)

    def test_a_checkout_without_the_timing_observer_still_gates(self) -> None:
        run = self.gate(omit=("build-timing.sh", "build_timing.py"),
                        environment={"SEEDDESK_BUILD_TIMING_ATTEMPT": "7" * 32})
        self.assertEqual(len(run.recorded("job_gate.jsonl")), 1)

    def test_every_gate_is_observed_for_its_callers(self) -> None:
        attempt = "a" * 32
        run = self.gate(environment={"SEEDDESK_GATE_PROGRESS_ATTEMPT": attempt})
        [record] = run.recorded("job_gate.jsonl")
        self.assertEqual(record["attempt"], attempt,
                         "the job gate receives the caller's observation identity directly")


def root_features_requested_by(package_manifest: Path, root_package: str) -> set[str]:
    """All root features a package can request across every dependency and target table (including
    renamed deps); inspects all platform target tables so platform edges cannot hide on the current
    host.
    """

    document = tomllib.loads(package_manifest.read_text(encoding="utf-8"))
    tables = [document.get(name, {}) for name in DEPENDENCY_TABLES]
    targets = document.get("target", {})
    if isinstance(targets, dict):
        for target in targets.values():
            if isinstance(target, dict):
                tables.extend(target.get(name, {}) for name in DEPENDENCY_TABLES)
    aliases: set[str] = set()
    requested: set[str] = set()
    for table in tables:
        if not isinstance(table, dict):
            continue
        for alias, dependency in table.items():
            specification = dependency if isinstance(dependency, dict) else {}
            if specification.get("package", alias) != root_package:
                continue
            aliases.add(alias)
            requested.update(specification.get("features", []))
            if specification.get("default-features", True):
                requested.add("default")
    for entries in document.get("features", {}).values():
        for entry in entries:
            named, separator, feature = entry.partition("/")
            # `dep:name`, and the `name?/feature` form that only acts when the
            # optional dependency is enabled, both name the same package.
            if (
                separator
                and named.removeprefix("dep:").removesuffix("?") in aliases
            ):
                requested.add(feature)
    return requested


def own_feature_closure(manifest: Path, requested: set[str]) -> set[str]:
    """`requested` expanded through one package's own feature table. Entries
    naming another package's feature, and `dep:` activations, are edges out of
    this table rather than features of it."""

    table = tomllib.loads(manifest.read_text(encoding="utf-8")).get("features", {})
    resolved: set[str] = set()
    frontier = list(requested)
    while frontier:
        feature = frontier.pop()
        if feature in resolved:
            continue
        resolved.add(feature)
        frontier.extend(
            entry
            for entry in table.get(feature, [])
            if "/" not in entry and not entry.startswith("dep:")
        )
    return resolved


def root_features_for_the_isolated_mutator(root: Path) -> set[str]:
    return own_feature_closure(
        root / "Cargo.toml",
        root_features_requested_by(
            root / "crates/seeddesk-mutator/Cargo.toml", ROOT_PACKAGE
        ),
    )


class MutatorFeatureBoundaryTests(unittest.TestCase):
    def test_the_isolated_mutator_never_enables_the_root_native_feature(self) -> None:
        enabled = root_features_for_the_isolated_mutator(ROOT)
        self.assertIn(
            "native",
            tomllib.loads((ROOT / "Cargo.toml").read_text(encoding="utf-8"))["features"],
            "this proof is written against a root feature named `native`",
        )
        self.assertNotIn(
            "native",
            enabled,
            "the Mutator would link the compositor, Smithay, and the DRM,"
            " session and input backends of the desktop it only talks to",
        )
        self.assertNotIn(
            "fault-injection",
            enabled,
            "the root crate's injected failures instrument the broker and the"
            " controller, neither of which the Mutator links; its own feature"
            " of that name is deliberately not an edge to this one",
        )
        mutator = tomllib.loads(
            (ROOT / "crates/seeddesk-mutator/Cargo.toml").read_text(encoding="utf-8")
        )
        self.assertIn(
            "dep:seeddesk-protocol-clients",
            mutator["features"]["mutator"],
            "the client halves of SeedDesk's own Wayland extensions come from"
            " their own crate, which the Mutator's `mutator` feature asks for",
        )

    def enabled_features(self, mutator_manifest: str) -> set[str]:
        root = temp_dir(self)
        write_files(
            root,
            {
                "Cargo.toml": (
                    '[package]\nname = "seeddesk"\n'
                    "[features]\n"
                    'default = ["native", "mutator"]\n'
                    'native = ["dep:smithay", "smithay/backend_drm"]\n'
                    'mutator = ["dep:wayland-client"]\n'
                ),
                "crates/seeddesk-mutator/Cargo.toml": '[package]\nname = "seeddesk-mutator"\n' + mutator_manifest,
            },
        )
        return root_features_for_the_isolated_mutator(root)

    def test_taking_the_root_crate_s_default_features_reaches_native(self) -> None:
        """The positive control: the walk really does find `native` when it is
        there, so the empty answer above is a boundary and not a blind spot."""
        self.assertIn("native", self.enabled_features('[dependencies]\nseeddesk = { path = "../.." }\n'))

    def test_a_feature_naming_the_root_crate_s_native_is_caught(self) -> None:
        self.assertIn("native", self.enabled_features(
            '[features]\ndefault = ["mutator"]\nmutator = ["seeddesk/mutator", "seeddesk/native"]\n'
            '[dependencies]\nseeddesk = { path = "../..", default-features = false }\n'
        ))

    def test_a_feature_the_root_crate_enables_transitively_is_caught(self) -> None:
        self.assertIn("native", self.enabled_features(
            '[dependencies]\nseeddesk = { path = "../..", default-features = false, features = ["default"] }\n'
        ))

    def test_an_aliased_target_dependency_cannot_hide_native(self) -> None:
        self.assertIn("native", self.enabled_features(
            '[target."cfg(unix)".dependencies]\n'
            'broker = { package = "seeddesk", path = "../..", default-features = false, features = ["native"] }\n'
        ))

    def test_asking_only_for_the_client_half_stays_clear_of_native(self) -> None:
        self.assertEqual(
            self.enabled_features(
                '[features]\ndefault = ["mutator"]\nmutator = ["seeddesk/mutator"]\n'
                '[dependencies]\nseeddesk = { path = "../..", default-features = false }\n'
            ),
            {"mutator"},
        )
