#!/usr/bin/env python3
"""Reuse this worktree's focused diagnostic runtime while its inputs agree.

This is not acceptance evidence. Only test-vm.sh reads or writes this record;
the authoritative gate and VM-lab builder always build their own artifacts.
"""

from __future__ import annotations

import argparse
from collections.abc import Mapping
import hashlib
import importlib
import json
import os
from pathlib import Path
import stat
import subprocess
import sys
import tempfile

SCRIPTS_DIRECTORY = Path(__file__).resolve().parent
if os.fspath(SCRIPTS_DIRECTORY) not in sys.path:
    sys.path.insert(0, os.fspath(SCRIPTS_DIRECTORY))

from app_location import APPS_DIRECTORY, applications_directory  # noqa: E402
from component_store import same_bytes  # noqa: E402
import job_trace  # noqa: E402
import runtime_assets  # noqa: E402


RECORD = "target/focused-vm-runtime.json"
RELEASE_DIRECTORIES = ("target/release", ".artifacts/fault-target/release")
#: Maximum parallel Cargo jobs inside a focused VM runtime build (whose unit
#: enforces a 16 GiB RAM ceiling with swap disabled for VM guests).
FOCUSED_VM_MAX_CARGO_JOBS = 6
#: Upper bound for one JSON environment variable forwarded to SDScheduler.
MAX_REUSE_ENV_BYTES = 96 * 1024
#: Environment variable passed to `scripts/build-vm-runtime.sh` when the
#: selected VM mode/case requires no fault-instrumented Mutator executable.
WITHOUT_MUTATOR_ENV = "SEEDDESK_FOCUSED_VM_WITHOUT_MUTATOR"
#: Selection environment variables forwarded by `make test-vm`.
VM_SELECTION_ENV = (
    "VM_MODE", "VM_CASE", "VM_REPEAT", "VM_REPEAT_FIRST",
    "VM_PROFILE", "VM_SEED", "VM_KEEP_GOING",
)
FILE_OPS_PROBE_JOB = "build-rust-shared-seeddesk-app-file-ops"
FILE_OPS_PROBE_CASES = frozenset(("removable-media",))
# Keep tracked inputs even if they live under an ignored output namespace.
# These exclusions apply only to files Git does not track, just as in the
# end-of-run source fingerprint (which remains independent and unchanged).
UNTRACKED_EXCLUDES = (
    "target", "target/**", f"{APPS_DIRECTORY}/*/target", f"{APPS_DIRECTORY}/*/target/**",
    ".artifacts", ".artifacts/**", "tests/vm/cache", "tests/vm/cache/**",
    "tests/vm/artifacts", "tests/vm/artifacts/**", "**/__pycache__/**",
    "**/*.pyc",
    # Claude Code's per-person and per-machine project files, as `.gitignore` lists them.
    ".claude/settings.local.json", ".claude/scheduled_tasks.lock", ".claude/scheduled_tasks.json",
    "CLAUDE.local.md", ".claude/checkpoints", ".claude/checkpoints/**", ".claude/agent-memory-local",
    ".claude/agent-memory-local/**", ".claude/worktrees", ".claude/worktrees/**",
)


def file_identity(path: Path) -> dict[str, object]:
    """Hash regular bytes, including executable permissions, without following links."""
    descriptor = os.open(path, os.O_RDONLY | os.O_NONBLOCK | os.O_NOFOLLOW | os.O_CLOEXEC)
    try:
        before = os.fstat(descriptor)
        if not stat.S_ISREG(before.st_mode):
            raise ValueError(f"not a regular file: {path}")
        digest = hashlib.sha256()
        while block := os.read(descriptor, 1024 * 1024):
            digest.update(block)
        after = os.fstat(descriptor)
        current = path.lstat()
        # The bytes and the mode, never the link count or change time: a VM run of this worktree links the
        # runtime's executables into its staging directory and unlinks them as it ends, which moves no byte
        # and must not cost a rebuild of the runtime.
        if not (same_bytes(before, after) and same_bytes(after, current)
                and before.st_mode == after.st_mode == current.st_mode):
            raise ValueError(f"file changed while reading: {path}")
        return {"sha256": digest.hexdigest(), "mode": stat.S_IMODE(after.st_mode)}
    finally:
        os.close(descriptor)


def cgroup_memory_ceiling_bytes() -> int | None:
    """Smallest finite cgroup v2 `memory.max` enclosing this process, or None."""
    try:
        with open("/proc/self/cgroup", encoding="utf-8") as stream:
            group = next((line.strip().split(":", 2)[2] for line in stream if line.startswith("0::")), None)
    except OSError:
        return None
    if group is None:
        return None
    base = Path("/sys/fs/cgroup")
    current = base / group.lstrip("/")
    ceiling: int | None = None
    while current.is_relative_to(base):
        try:
            raw = (current / "memory.max").read_text(encoding="ascii").strip()
            if raw.isdigit():
                value = int(raw)
                ceiling = value if ceiling is None else min(ceiling, value)
        except OSError:
            pass
        if current == base:
            break
        current = current.parent
    return ceiling


def host_physical_ram_bytes() -> int | None:
    try:
        pages = os.sysconf("SC_PHYS_PAGES")
        page_size = os.sysconf("SC_PAGE_SIZE")
    except (AttributeError, OSError, ValueError):
        return None
    if pages <= 0 or page_size <= 0:
        return None
    return int(pages) * int(page_size)


def focused_cargo_jobs_budget(
    environment: Mapping[str, str] | None = None,
    *,
    memory_limit_bytes: int | None = None,
) -> int:
    """Bound Cargo/compiler parallelism so a serial focused VM runtime build
    fits inside its zero-swap VM job memory ceiling without raising any smaller
    pool-admitted budget."""
    values = os.environ if environment is None else environment
    if memory_limit_bytes is not None:
        limit: int | None = memory_limit_bytes
    else:
        limits = [v for v in (cgroup_memory_ceiling_bytes(), host_physical_ram_bytes()) if v is not None]
        limit = min(limits) if limits else None
    gib = 1024 ** 3
    if limit is None or limit >= 14 * gib:
        cap = FOCUSED_VM_MAX_CARGO_JOBS
    elif limit >= 10 * gib:
        cap = 4
    elif limit >= 6 * gib:
        cap = 2
    else:
        cap = 1
    try:
        admitted = max(1, len(os.sched_getaffinity(0)))
    except (AttributeError, OSError):
        admitted = max(1, os.cpu_count() or 1)
    for name in ("SEEDDESK_TEST_WORKER_CPUS", "SEEDDESK_GATE_CARGO_JOBS"):
        raw = values.get(name, "")
        if raw.isascii() and raw.isdigit() and int(raw) >= 1:
            admitted = min(admitted, int(raw))
    return max(1, min(admitted, cap))


def fault_mutator_needed(vm_mode: str, vm_case: str = "") -> bool:
    import runtime_snapshots

    return runtime_snapshots.fault_mutator_required(
        (vm_mode,), (vm_case,) if vm_case else (),
    )


def scheduler_reuse_environment(
    root: Path,
    *,
    vm_mode: str,
    vm_case: str = "",
    commit: str | None = None,
) -> dict[str, str]:
    """Query SDScheduler for component keys and checked-test environments so the placed VM job
    restores unchanged components/fault builds from the runner's read-only store; best-effort
    (returns {} if unavailable).
    """
    try:
        import app_catalog
        import checked_test_reuse
        import component_store
        import gate_plan
        import runtime_components

        include_mutator = fault_mutator_needed(vm_mode, vm_case)
        checked_jobs = [
            job for job in runtime_components.FAULT_EXECUTABLES
            if include_mutator or job != runtime_components.MUTATOR_FAULT_BUILD
        ]
        if vm_mode == "desktop" and (not vm_case or vm_case in FILE_OPS_PROBE_CASES):
            checked_jobs.append(FILE_OPS_PROBE_JOB)
        component_jobs = [
            *runtime_components.ROOT_WORKSPACE_COMPONENTS,
            runtime_components.X_SERVER_JOB,
            runtime_components.SDSCHEDULER_JOB,
        ]
        try:
            for app in app_catalog.load_catalog(root):
                component_jobs.append(f"{runtime_components.APP_JOB_PREFIX}{app.identifier}")
        except Exception:
            pass
        wanted = tuple(dict.fromkeys((*checked_jobs, *component_jobs)))
        planned = gate_plan.plan_document(
            root, base=None, ignore_proofs=True, skip_clean_check=True,
            key_jobs=wanted, head_tree=commit,
        )
        named_environments = planned.get("named_environments") or {}
        named_keys = planned.get("named_keys") or {}
        result: dict[str, str] = {}
        checked_env = {
            job: named_environments[job]
            for job in checked_jobs
            if isinstance(named_environments.get(job), dict)
        }
        if checked_env:
            encoded = json.dumps(checked_env, sort_keys=True, separators=(",", ":"))
            if len(encoded.encode("utf-8")) <= MAX_REUSE_ENV_BYTES:
                result[checked_test_reuse.GIVEN_ENVIRONMENTS] = encoded
        component_keys = {
            job: named_keys[job]
            for job in component_jobs
            if isinstance(named_keys.get(job), str) and component_store.KEY.fullmatch(named_keys[job])
        }
        if component_keys:
            encoded = json.dumps(component_keys, sort_keys=True, separators=(",", ":"))
            if len(encoded.encode("utf-8")) <= MAX_REUSE_ENV_BYTES:
                result[runtime_components.GIVEN_KEYS_ENVIRONMENT] = encoded
        return result
    except Exception:
        return {}


def submit_command(root: Path, environment: Mapping[str, str]) -> list[str]:
    vm_mode = environment["VM_MODE"]
    vm_case = environment.get("VM_CASE", "")
    reuse_env = scheduler_reuse_environment(root, vm_mode=vm_mode, vm_case=vm_case)
    command = [
        "/usr/bin/python3", "-B", os.fspath(root / "scripts/sdscheduler_client.py"), "run",
        "--root", os.fspath(root), "--kind", "vm", "--label", f"test-vm-{vm_mode}",
        "--dirty", "--print-log", "--export-evidence",
    ]
    for name in VM_SELECTION_ENV:
        command.extend(("--pass-env", name))
    for name, value in sorted(reuse_env.items()):
        command.extend(("--env", f"{name}={value}"))
    command.extend(("--", "./scripts/test-vm.sh"))
    return command


def prepare_production(root: Path, target_directory: Path, build_id: str) -> int:
    """Restore unchanged production components from the read-only component
    store when available, then build only the missed components serially."""
    import runtime_components

    has_store = bool(
        os.environ.get("SEEDDESK_COMPONENT_STORE")
        or os.environ.get("SEEDDESK_COMPONENT_STORE_READ_ONLY")
    )
    has_keys = bool(os.environ.get(runtime_components.GIVEN_KEYS_ENVIRONMENT))
    release_builds = importlib.import_module("release-builds")
    all_components = tuple(release_builds.COMPONENT_ARTIFACTS)
    if not (has_store and has_keys):
        command = [
            os.fspath(root / "scripts/release-builds.py"),
            "--production-target-dir", os.fspath(target_directory),
            "--production-build-id", build_id,
        ]
        result = subprocess.run(command, cwd=root, close_fds=False, check=False)
        return result.returncode if result.returncode >= 0 else 128 - result.returncode

    missing: list[str] = []
    for component_name in all_components:
        job = f"build-runtime-{component_name}"
        try:
            key = runtime_components.reuse_for_focused(root, job, os.environ, build_id=build_id)
        except (runtime_components.NotReused, runtime_components.ComponentError, OSError) as error:
            print(f"{job} builds here: {error}.", flush=True)
            missing.append(component_name)
            continue
        print(f"{job} took its outputs from the runtime component store: another gate built "
              f"its key at HEAD, {key[:12]}, and kept them there.", flush=True)

    if len(missing) == len(all_components):
        command = [
            os.fspath(root / "scripts/release-builds.py"),
            "--production-target-dir", os.fspath(target_directory),
            "--production-build-id", build_id,
        ]
        result = subprocess.run(command, cwd=root, close_fds=False, check=False)
        return result.returncode if result.returncode >= 0 else 128 - result.returncode

    if missing:
        command = [os.fspath(root / "scripts/release-builds.py")]
        for component_name in missing:
            command.extend(("--component", component_name))
        command.extend((
            "--production-target-dir", os.fspath(target_directory),
            "--production-build-id", build_id,
        ))
        result = subprocess.run(command, cwd=root, close_fds=False, check=False)
        if result.returncode != 0:
            return result.returncode if result.returncode >= 0 else 128 - result.returncode

    try:
        with job_trace.span("application catalog build", kind="build"):
            apps = runtime_components.load_apps(root)
            with runtime_components.release_outputs_locked(root, report=lambda line: print(line, flush=True)):
                runtime_components.build_catalog(root, build_id, apps)
    except (runtime_components.ComponentError, OSError) as error:
        print(f"The application catalog executable cannot be prepared: {error}", file=sys.stderr, flush=True)
        return 1
    return 0


def runtime_inputs(root: Path, applications: str, *, include_mutator: bool = True) -> dict[str, object]:
    """Use on-disk contents, so a Python-only commit can reuse a dirty build too."""
    def listing(*arguments: str) -> set[bytes]:
        result = subprocess.run(
            ["git", "ls-files", "-z", *arguments], cwd=root,
            check=True, capture_output=True,
        )
        return {path for path in result.stdout.split(b"\0") if path and not path.endswith(b"/")}

    paths = listing("--cached")
    excludes = [f":(exclude,glob){path}" for path in UNTRACKED_EXCLUDES]
    for ignored in ((), ("--ignored",)):
        paths.update(listing("--others", *ignored, "--exclude-standard", "--", ".", *excludes))
    digest = hashlib.sha256()
    for name in sorted(paths):
        # Python is interpreted afresh in each invocation. Rust probes and
        # the focused-app stand-in below tests/vm are compiled runtime inputs.
        if name.startswith(b"tests/vm/") and name.endswith(b".py"):
            continue
        path = root / os.fsdecode(name)
        try:
            identity = file_identity(path)
        except FileNotFoundError:
            identity = {"missing": True}
        digest.update(name + b"\0")
        digest.update(json.dumps(identity, sort_keys=True).encode() + b"\0")
    metadata = root.stat()
    return {
        "schema": 1,
        "worktree": [str(root), metadata.st_dev, metadata.st_ino],
        "source": digest.hexdigest(),
        # A Python registry edit may change which apps must be real payloads.
        # Never reuse stand-ins for a different selection, even with no source edit.
        "applications": applications,
        "fault_mutator": include_mutator,
    }


def _fault_mutator_standin_path(root: Path) -> Path:
    import app_standin

    return app_standin.standin_path(root / "target" / "fault-mutator-standin")


def runtime_outputs(root: Path, *, include_mutator: bool = True) -> dict[str, object]:
    # One list owns the release builder's outputs, including replaceable packages.
    required = set(importlib.import_module("release-builds").RELEASE_ARTIFACTS)
    apps = applications_directory(root)
    app_outputs = {
        f"seeddesk-app-{path.name}" for path in apps.iterdir() if path.is_dir()
    } if apps.exists() else set()
    outputs = {}
    for index, relative in enumerate(RELEASE_DIRECTORIES):
        directory = root / relative
        if index == 0:
            expected = required | {"Xwayland", "sdscheduler"} | app_outputs | {
                asset.name for asset in runtime_assets.ASSETS
            }
        else:
            expected = required if include_mutator else (required - {"seeddesk-mutator"})
        # Conservatively invalidate reuse for additions as well as removals,
        # including build tools the runtime snapshot leaves out of the guest.
        names = expected | {
            path.name for path in directory.iterdir()
            if not path.is_dir() and path.lstat().st_mode & 0o111
        }
        for name in sorted(names):
            identity = file_identity(directory / name)
            if not identity["mode"] & 0o111:
                raise ValueError(f"runtime output is not executable: {directory / name}")
            outputs[f"{relative}/{name}"] = identity
    if not include_mutator and "seeddesk-mutator" in required:
        standin = _fault_mutator_standin_path(root)
        identity = file_identity(standin)
        if not identity["mode"] & 0o111:
            raise ValueError(f"fault Mutator stand-in is not executable: {standin}")
        outputs[standin.relative_to(root).as_posix()] = identity
    return outputs


def write_record(path: Path, record: dict[str, object]) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    descriptor, temporary = tempfile.mkstemp(prefix=f".{path.name}.", dir=path.parent)
    try:
        with os.fdopen(descriptor, "w", encoding="utf-8") as stream:
            json.dump(record, stream, sort_keys=True)
            stream.write("\n")
        os.replace(temporary, path)
    finally:
        Path(temporary).unlink(missing_ok=True)


def read_record(path: Path) -> object:
    descriptor = os.open(path, os.O_RDONLY | os.O_NONBLOCK | os.O_NOFOLLOW | os.O_CLOEXEC)
    with os.fdopen(descriptor, "rb") as stream:
        metadata = os.fstat(stream.fileno())
        if not stat.S_ISREG(metadata.st_mode) or metadata.st_size > 256 * 1024:
            raise ValueError("the reuse record is not a bounded regular file")
        return json.loads(stream.read(256 * 1024 + 1))


def publish(root: Path, *, build_id: str | None = None, include_mutator: bool = True) -> int:
    import runtime_components
    import runtime_snapshots

    production, fault = (root / relative for relative in RELEASE_DIRECTORIES)
    required = set(importlib.import_module("release-builds").RELEASE_ARTIFACTS)
    try:
        with runtime_components.release_outputs_locked(root):
            # Focused builds do not run the ordinary runtime composer. Carry
            # its declared data too, without rewriting already verified assets
            # during Python-only case iteration.
            try:
                assets = runtime_assets.present(production)
            except runtime_assets.AssetError:
                assets = {}
            if len(assets) != len(runtime_assets.ASSETS):
                runtime_assets.stage(root, production)
            names = runtime_snapshots.run_inputs(production, fault)
            overrides: dict[str, Path] = {}
            if not include_mutator and "seeddesk-mutator" in required:
                standin = _fault_mutator_standin_path(root)
                if not standin.is_file():
                    import app_standin
                    if build_id is None:
                        raise runtime_components.ComponentError("the fault Mutator stand-in is missing")
                    try:
                        standin = app_standin.ensure_standin(
                            root, root / "target" / "fault-mutator-standin",
                            f"{build_id}{runtime_components.FAULT_SUFFIX}",
                        )
                    except app_standin.StandinError as error:
                        raise runtime_components.ComponentError(str(error)) from error
                overrides["seeddesk-mutator"] = standin
                if "seeddesk-mutator" not in names["fault"]:
                    names["fault"] = tuple(sorted((*names["fault"], "seeddesk-mutator")))
            runtime_snapshots.publish(
                production, fault, None, names, fault_overrides=overrides)
    except (OSError, runtime_assets.AssetError, runtime_components.ComponentError,
            runtime_snapshots.SnapshotError) as error:
        print(f"The focused VM runtime cannot be published for the run: {error}", flush=True)
        return 1
    return 0


def prepare(root: Path, build_id: str, applications: str, *, include_mutator: bool = True) -> int:
    path = root / RECORD
    inputs = None
    try:
        inputs = runtime_inputs(root, applications, include_mutator=include_mutator)
        record = read_record(path)
        if (isinstance(record, dict) and record.get("inputs") == inputs
                and record.get("outputs") == runtime_outputs(root, include_mutator=include_mutator)):
            print("Reusing this worktree's focused VM runtime: inputs, application selection, "
                  "and executable contents are unchanged.", flush=True)
            return publish(root, build_id=build_id, include_mutator=include_mutator)
    except (OSError, ValueError, subprocess.SubprocessError):
        # Unreadable inputs or evidence never authorize a skip.
        pass

    # A failed or interrupted build must not leave a usable prior record.
    try:
        path.unlink(missing_ok=True)
    except OSError as error:
        print(f"The previous runtime reuse record could not be removed: {error}", flush=True)
    print("Building the focused VM runtime; no matching reusable outputs were found.", flush=True)
    command = [str(root / "scripts/build-vm-runtime.sh"), build_id]
    if applications != "COMPLETE":
        command.append(applications)
    environment = dict(os.environ)
    if include_mutator:
        environment.pop(WITHOUT_MUTATOR_ENV, None)
    else:
        environment[WITHOUT_MUTATOR_ENV] = "1"
    # Preserve the descriptors inherited by the original shell invocation,
    # including the attempt's dependency-security receipts. No capture or
    # timeout changes the build's output, concurrency or cancellation.
    result = subprocess.run(command, cwd=root, env=environment, close_fds=False, check=False)
    if result.returncode:
        return result.returncode if result.returncode > 0 else 128 - result.returncode
    status = publish(root, build_id=build_id, include_mutator=include_mutator)
    if status:
        return status
    try:
        if inputs is None or runtime_inputs(root, applications, include_mutator=include_mutator) != inputs:
            print("The runtime inputs changed during the build; no reuse record was saved.", flush=True)
        else:
            write_record(
                path,
                {"inputs": inputs, "outputs": runtime_outputs(root, include_mutator=include_mutator)},
            )
    except (OSError, ValueError, subprocess.SubprocessError) as error:
        print(f"The runtime was built, but its reuse record could not be saved: {error}", flush=True)
    return 0


def main(argv: list[str] | None = None) -> int:
    args = sys.argv[1:] if argv is None else list(argv)
    root = Path(__file__).resolve().parents[1]
    if args[:1] == ["submit"]:
        command = submit_command(root, os.environ)
        os.execv(command[0], command)
    if args[:1] == ["cargo-jobs-budget"]:
        print(focused_cargo_jobs_budget(os.environ))
        return 0
    if args[:1] == ["prepare-production"]:
        parser = argparse.ArgumentParser(prog="focused_vm_runtime.py prepare-production")
        parser.add_argument("--target-dir", type=Path, required=True)
        parser.add_argument("build_id")
        parsed = parser.parse_args(args[1:])
        return prepare_production(root, parsed.target_dir.resolve(), parsed.build_id)

    parser = argparse.ArgumentParser(prog="focused_vm_runtime.py")
    parser.add_argument("--without-mutator", action="store_true")
    parser.add_argument("--mode", default="")
    parser.add_argument("--case", default="")
    parser.add_argument("build_id")
    parser.add_argument("applications")
    parsed = parser.parse_args(args)
    include_mutator = not parsed.without_mutator
    if parsed.mode:
        include_mutator = include_mutator and fault_mutator_needed(parsed.mode, parsed.case)
    return prepare(root, parsed.build_id, parsed.applications, include_mutator=include_mutator)


if __name__ == "__main__":
    raise SystemExit(main())
