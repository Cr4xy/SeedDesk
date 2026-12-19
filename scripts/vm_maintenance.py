#!/usr/bin/env python3
"""Prebuild and component-store reuse for the VM maintenance fixture binaries.

    vm_maintenance.py prepare

Every VM guest stages two maintenance binaries outside the production runtime:

- `maintenance-controller`: the isolated root controller (`root/Cargo.toml`,
  `seeddeskctl-root`), which is built from its own independent Cargo workspace.
- `maintenance-account-bridge`: the account-mode setup controller
  (`seeddeskctl --release --locked --no-default-features`), retained in
  `target/maintenance-controller/` where `scripts/maintenance_controller.py`
  and the account-install fixture also select it.

Neither binary belongs to `build-runtime` or the frozen runtime a passing gate
hands over. `build-vm-maintenance` prepares both ahead of `build-runtime-fault`
in parallel with the other runtime component builds, reusing verified outputs
from `SEEDDESK_COMPONENT_STORE` (or `SEEDDESK_COMPONENT_STORE_READ_ONLY` in
ad-hoc/dirty runs) and depositing clean freshly compiled outputs back to the
writable store. Each binary has its own content-addressed store key and full
compiler-input witness (`scripts/production_build_inputs.py`), so unrelated
commits reuse both in milliseconds and root-package changes still reuse
`maintenance-controller`.
"""
from __future__ import annotations

import argparse
from contextlib import ExitStack, contextmanager
from dataclasses import dataclass
import hashlib
import json
import os
from pathlib import Path
import selectors
import stat
import subprocess
import sys
import tempfile
import tomllib
from typing import Callable, Mapping

SCRIPTS = Path(__file__).resolve().parent
if os.fspath(SCRIPTS) not in sys.path:
    sys.path.insert(0, os.fspath(SCRIPTS))

import atomic_file  # noqa: E402
import build_identity  # noqa: E402
import build_inputs  # noqa: E402
import component_store  # noqa: E402
import maintenance_controller  # noqa: E402
import native_programs  # noqa: E402
import production_build_inputs  # noqa: E402
import runtime_components  # noqa: E402
from lock_context import LockMode, LockPurpose, describe_lock, held_flock, publish_exclusive_context  # noqa: E402
from process_scope import command_main  # noqa: E402

#: The Test Job that prepares both VM maintenance binaries ahead of VM runs.
JOB = "build-vm-maintenance"
#: Below `.artifacts/`, which every Mutator broker knows is generated, and
#: outside every Cargo target, so no `cargo clean` unlinks it while held.
LANE_LOCK = Path(".artifacts/vm-fixture-locks/maintenance.lock")
#: Cargo target directory for `root/Cargo.toml` (`seeddeskctl-root`).
CONTROLLER_TARGET = Path("target/native/maintenance")
#: Retained clean copy and receipts for `seeddeskctl-root`, kept apart from
#: Cargo's own target directory so a relink never replaces a retained inode.
CONTROLLER_RETAINED_DIRECTORY = Path("target/native/maintenance-retained")
CONTROLLER_RECEIPT = "build-v1.json"
#: Workspace-scoped dirty witness receipt, read only by VM fixture staging and
#: never by `scripts/maintenance_controller.py`'s clean-only setup selection.
DIRTY_RECEIPT = "dirty-v1.json"

CONTROLLER_OUTPUT = "maintenance-controller"
BRIDGE_OUTPUT = "maintenance-account-bridge"
CONTROLLER_ROLE = "seeddesk-root-controller-v1\n"
#: `root/controller/crash_report.rs` embeds optional crash-report metadata from
#: `SEEDDESK_BUILD_ID` (unset -> `"unknown"` in real root setup) rather than a
#: stamped runtime identity slot; no other varying variable is allowed.
CONTROLLER_ALLOWED_VARYING_ENVIRONMENT = frozenset(("SEEDDESK_BUILD_ID",))

RECEIPT_SCHEMA = 1
STORE_SCHEMA = 1
MAX_RECEIPT_BYTES = 64 * 1024
MAX_DIRTY_RECEIPT_BYTES = 4 * 1024 * 1024
MAX_CARGO_LINE_BYTES = 1024 * 1024
PROBE_TIMEOUT_SECONDS = 60.0
SKIP_TREE_DIRECTORIES = frozenset(("target", ".git", "__pycache__", ".artifacts"))
SKIP_TREE_FILES = frozenset(("tjm.json",))


class MaintenanceBuildError(RuntimeError):
    """A VM maintenance binary could not be verified or prepared."""


@dataclass(frozen=True)
class PreparedArtifact:
    path: Path
    outcome: str  # "retained" | "reused" | "built"
    store_key: str
    deposit_words: str = ""


@dataclass(frozen=True)
class PreparedSet:
    controller: PreparedArtifact
    bridge: PreparedArtifact


@contextmanager
def fixture_lane(root: Path, *, lane: Path = LANE_LOCK):
    """
    Hold this checkout's maintenance fixture lock across build, selection, and staging so parallel
    VM job guests sharing `target/` get exact verified bytes.
    Staged hard links preserve those verified bytes even if a later build relinks `target/` outputs.
    """
    path = root / lane
    path.parent.mkdir(parents=True, exist_ok=True)
    descriptor = os.open(path, os.O_CREAT | os.O_RDWR | os.O_NOFOLLOW | os.O_CLOEXEC, 0o600)
    try:
        def waiting():
            print("Waiting for this checkout's VM maintenance fixture build. Requested purpose=acceptance_build_lane. "
                  f"Published acquisition: {describe_lock(path)}", file=sys.stderr, flush=True)

        with held_flock(descriptor, LockMode.EXCLUSIVE, purpose=LockPurpose.ACCEPTANCE_BUILD_LANE, on_wait=waiting):
            publish_exclusive_context(descriptor, LockPurpose.ACCEPTANCE_BUILD_LANE)
            yield
    finally:
        os.close(descriptor)


def maintenance_program(root: Path) -> native_programs.Program:
    for program in native_programs.load(root):
        if program.id == "maintenance":
            return program
    raise MaintenanceBuildError("config/programs.json declares no maintenance program")


def _file_sha256(path: Path) -> str:
    """Hash a regular file without following symlinks, verifying bytes stayed stable."""
    descriptor = os.open(path, os.O_RDONLY | os.O_NOFOLLOW | os.O_CLOEXEC)
    try:
        before = os.fstat(descriptor)
        if not stat.S_ISREG(before.st_mode):
            raise MaintenanceBuildError(f"{path} is not a regular file")
        digest = hashlib.sha256()
        total = 0
        while block := os.read(descriptor, component_store.READ_BLOCK_BYTES):
            digest.update(block)
            total += len(block)
        after = os.fstat(descriptor)
        if not component_store.same_bytes(before, after) or total != before.st_size:
            raise MaintenanceBuildError(f"{path} changed while reading its bytes")
        return digest.hexdigest()
    finally:
        os.close(descriptor)


def _dependency_tables(document: Mapping[str, object]) -> list[Mapping[str, object]]:
    tables: list[Mapping[str, object]] = []
    for key in ("dependencies", "build-dependencies"):
        section = document.get(key)
        if isinstance(section, Mapping):
            tables.append(section)
    targets = document.get("target")
    if isinstance(targets, Mapping):
        for target_table in targets.values():
            if not isinstance(target_table, Mapping):
                continue
            for key in ("dependencies", "build-dependencies"):
                section = target_table.get(key)
                if isinstance(section, Mapping):
                    tables.append(section)
    return tables


def _transitive_non_optional_path_deps(root: Path, manifest: Path) -> list[Path]:
    resolved_root = root.resolve()
    workspace_doc = tomllib.loads(manifest.read_text(encoding="utf-8"))
    workspace_deps = workspace_doc.get("workspace", {}).get("dependencies", {})
    if not isinstance(workspace_deps, Mapping):
        workspace_deps = {}
    patch_crates_io = workspace_doc.get("patch", {}).get("crates-io", {})
    if not isinstance(patch_crates_io, Mapping):
        patch_crates_io = {}
    workspace_dir = manifest.parent.resolve()

    visited_manifests: set[Path] = {manifest.resolve()}
    queue: list[Path] = [manifest.resolve()]
    directories: set[Path] = set()
    while queue:
        current = queue.pop(0)
        try:
            document = workspace_doc if current == manifest.resolve() else tomllib.loads(current.read_text(encoding="utf-8"))
        except (OSError, ValueError):
            continue
        for table in _dependency_tables(document):
            for name, spec in table.items():
                if isinstance(spec, Mapping) and spec.get("optional") is True:
                    continue
                raw_path = None
                base_dir = current.parent
                if isinstance(spec, Mapping):
                    raw_path = spec.get("path")
                    if raw_path is None and spec.get("workspace") is True:
                        ws_spec = workspace_deps.get(name)
                        if isinstance(ws_spec, Mapping):
                            raw_path = ws_spec.get("path")
                            base_dir = workspace_dir
                    package_name = spec.get("package") if isinstance(spec.get("package"), str) else name
                else:
                    package_name = name
                if raw_path is None:
                    patch_spec = patch_crates_io.get(package_name)
                    if isinstance(patch_spec, Mapping) and isinstance(patch_spec.get("path"), str):
                        raw_path = patch_spec["path"]
                        base_dir = workspace_dir
                if not isinstance(raw_path, str):
                    continue
                dep_dir = (base_dir / raw_path).resolve()
                if not dep_dir.is_relative_to(resolved_root) or not dep_dir.is_dir():
                    continue
                directories.add(dep_dir)
                dep_manifest = dep_dir / "Cargo.toml"
                if dep_manifest.is_file() and dep_manifest not in visited_manifests:
                    visited_manifests.add(dep_manifest)
                    queue.append(dep_manifest)
    return sorted(directories)


def _record_file_entry(root: Path, relative: str, entries: dict[str, tuple[str, str]]) -> None:
    path = root / relative
    try:
        metadata = path.lstat()
    except FileNotFoundError:
        entries[relative] = ("missing", "")
        return
    if stat.S_ISLNK(metadata.st_mode):
        entries[relative] = ("symlink", os.readlink(path))
    elif stat.S_ISREG(metadata.st_mode):
        entries[relative] = ("file", _file_sha256(path))
    else:
        entries[relative] = ("other", str(stat.S_IFMT(metadata.st_mode)))


def _record_tree_entries(root: Path, directory: Path, entries: dict[str, tuple[str, str]]) -> None:
    resolved_root = root.resolve()
    try:
        rel = directory.resolve().relative_to(resolved_root).as_posix()
    except ValueError:
        rel = os.path.relpath(directory, resolved_root).replace(os.sep, "/")
    if not directory.exists() or directory.is_symlink():
        entries[rel] = ("missing-dir", "")
        return
    for current, dirs, files in os.walk(directory, followlinks=False):
        dirs[:] = sorted(name for name in dirs if name not in SKIP_TREE_DIRECTORIES)
        current_path = Path(current)
        for name in sorted(files):
            if name in SKIP_TREE_FILES or name.endswith(".pyc"):
                continue
            full = current_path / name
            relative = full.relative_to(resolved_root).as_posix()
            _record_file_entry(resolved_root, relative, entries)
        for name in dirs:
            full = current_path / name
            if full.is_symlink():
                relative = full.relative_to(resolved_root).as_posix()
                entries[relative] = ("symlink", os.readlink(full))


def controller_store_key(root: Path, program: native_programs.Program | None = None) -> str:
    resolved = root.resolve()
    program = program or maintenance_program(resolved)
    manifest = resolved / program.manifest
    manifest_dir = Path(program.manifest).parent
    entries: dict[str, tuple[str, str]] = {}
    for relative in (
        program.manifest,
        (manifest_dir / "Cargo.lock").as_posix(),
        (manifest_dir / "rust-toolchain.toml").as_posix(),
        "rust-toolchain.toml",
        native_programs.DECLARATION,
        "scripts/cargo.sh",
        "scripts/native_programs.py",
        "scripts/vm_maintenance.py",
    ):
        _record_file_entry(resolved, relative, entries)
    source_root = (resolved / manifest_dir).resolve()
    for subdir in ("controller", "config"):
        candidate = source_root / subdir
        if candidate.is_dir():
            _record_tree_entries(resolved, candidate, entries)
    for dep_dir in _transitive_non_optional_path_deps(resolved, manifest):
        _record_tree_entries(resolved, dep_dir, entries)
    return build_inputs.digest({
        "kind": CONTROLLER_OUTPUT,
        "schema": STORE_SCHEMA,
        "arch": os.uname().machine,
        "manifest": program.manifest,
        "binary": program.binary,
        "inputs": [[name, kind, value] for name, (kind, value) in sorted(entries.items())],
    })


def bridge_store_key(root: Path) -> str:
    resolved = root.resolve()
    manifest = resolved / "Cargo.toml"
    entries: dict[str, tuple[str, str]] = {}
    for relative in (
        "Cargo.toml",
        "Cargo.lock",
        "rust-toolchain.toml",
        "build.rs",
        "scripts/cargo.sh",
        "scripts/maintenance_controller.py",
        "scripts/third_party_notices.py",
        "scripts/vm_maintenance.py",
    ):
        _record_file_entry(resolved, relative, entries)
    for subdir in ("src", "protocols", "config"):
        candidate = resolved / subdir
        if candidate.is_dir():
            _record_tree_entries(resolved, candidate, entries)
    for dep_dir in _transitive_non_optional_path_deps(resolved, manifest):
        _record_tree_entries(resolved, dep_dir, entries)
    return build_inputs.digest({
        "kind": BRIDGE_OUTPUT,
        "schema": STORE_SCHEMA,
        "arch": os.uname().machine,
        "arguments": list(maintenance_controller.CONTROLLER_ARGUMENTS),
        "inputs": [[name, kind, value] for name, (kind, value) in sorted(entries.items())],
    })


def verify_controller(path: Path, *, timeout_seconds: float | None = None) -> None:
    with runtime_components.executable_descriptor(path) as (descriptor, _metadata):
        features = runtime_components.test_only_features(path, descriptor=descriptor)
    if features:
        raise MaintenanceBuildError(
            f"maintenance controller carries test-only features: {', '.join(sorted(features))}"
        )
    limit = PROBE_TIMEOUT_SECONDS if timeout_seconds is None else timeout_seconds
    try:
        kind = subprocess.check_output(
            [os.fspath(path), "--seeddesk-root-controller-kind"],
            cwd="/",
            env={"PATH": "/usr/bin:/bin"},
            text=True,
            timeout=limit,
        )
    except subprocess.TimeoutExpired as stalled:
        raise MaintenanceBuildError(
            f"the maintenance controller's role probe timed out after {limit:.1f}s"
        ) from stalled
    except (OSError, subprocess.SubprocessError) as error:
        raise MaintenanceBuildError(f"the maintenance controller role probe failed: {error}") from error
    if kind != CONTROLLER_ROLE:
        raise MaintenanceBuildError("the VM maintenance fixture has the wrong root-controller role")


def verify_bridge(path: Path, expected_build_id: str) -> None:
    with runtime_components.executable_descriptor(path) as (descriptor, _metadata):
        features = runtime_components.test_only_features(path, descriptor=descriptor)
    if features:
        raise MaintenanceBuildError(
            f"maintenance account bridge carries test-only features: {', '.join(sorted(features))}"
        )
    try:
        carried = build_identity.read_build_id(path)
    except (build_identity.BuildIdentityError, OSError) as error:
        raise MaintenanceBuildError(f"maintenance account bridge has no valid build identity: {error}") from error
    if carried != expected_build_id:
        raise MaintenanceBuildError(
            f"maintenance account bridge carries build identity {carried!r}, not {expected_build_id!r}"
        )
    try:
        runtime_components.require_identity(path, expected_build_id)
    except runtime_components.ComponentError as error:
        raise MaintenanceBuildError(str(error)) from error


def retain_controller(root: Path, source: Path, program: native_programs.Program, build_id: str) -> Path:
    verify_controller(source)
    directory = root / CONTROLLER_RETAINED_DIRECTORY
    directory.mkdir(parents=True, exist_ok=True)
    candidate = directory / program.binary
    with runtime_components.executable_descriptor(source) as (descriptor, metadata):
        digest = hashlib.sha256()
        with atomic_file.replacing(candidate, "wb") as output:
            os.fchmod(output.fileno(), 0o555)
            for block in runtime_components.executable_chunks(descriptor, metadata, source):
                digest.update(block)
                output.write(block)
    verify_controller(candidate)
    receipt = {
        "schema": RECEIPT_SCHEMA,
        "build_id": build_id,
        "manifest": program.manifest,
        "binary": program.binary,
        "sha256": digest.hexdigest(),
    }
    with atomic_file.replacing(directory / CONTROLLER_RECEIPT) as output:
        os.fchmod(output.fileno(), 0o600)
        output.write(json.dumps(receipt, sort_keys=True) + "\n")
    return candidate


def retained_controller(root: Path, program: native_programs.Program, build_id: str) -> Path | None:
    directory = root / CONTROLLER_RETAINED_DIRECTORY
    receipt_path = directory / CONTROLLER_RECEIPT
    candidate = directory / program.binary
    try:
        meta = receipt_path.lstat()
        if not stat.S_ISREG(meta.st_mode) or meta.st_size > MAX_RECEIPT_BYTES:
            return None
        receipt = json.loads(receipt_path.read_bytes())
        if (
            not isinstance(receipt, dict)
            or receipt.get("schema") != RECEIPT_SCHEMA
            or receipt.get("build_id") != build_id
            or receipt.get("manifest") != program.manifest
            or receipt.get("binary") != program.binary
            or not isinstance(receipt.get("sha256"), str)
        ):
            return None
        if _file_sha256(candidate) != receipt["sha256"]:
            return None
        verify_controller(candidate)
        return candidate
    except (OSError, ValueError, MaintenanceBuildError, runtime_components.ComponentError):
        return None


def _write_dirty_receipt(path: Path, *, store_key: str, build_id: str, binary: str, digest: str, inputs: dict) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    document = {
        "schema": RECEIPT_SCHEMA,
        "store_key": store_key,
        "build_id": build_id,
        "binary": binary,
        "sha256": digest,
        "inputs": inputs,
    }
    try:
        with atomic_file.replacing(path, "wb") as output:
            os.fchmod(output.fileno(), 0o600)
            for block in component_store.json_chunks(document, canonical=True):
                output.write(block)
    except (OSError, component_store.StoreError):
        pass  # Best effort: missing dirty receipt only costs a rebuild.


def _read_dirty_artifact(
    root: Path,
    receipt_path: Path,
    candidate: Path,
    *,
    store_key: str,
    build_id: str,
    binary: str,
) -> Path | None:
    try:
        meta = receipt_path.lstat()
        if not stat.S_ISREG(meta.st_mode) or meta.st_size > MAX_DIRTY_RECEIPT_BYTES:
            return None
        receipt = json.loads(receipt_path.read_bytes())
        if (
            not isinstance(receipt, dict)
            or receipt.get("schema") != RECEIPT_SCHEMA
            or receipt.get("store_key") != store_key
            or receipt.get("build_id") != build_id
            or receipt.get("binary") != binary
            or not isinstance(receipt.get("sha256"), str)
        ):
            return None
        if production_build_inputs.compare(root, receipt.get("inputs")) is not None:
            return None
        if _file_sha256(candidate) != receipt["sha256"]:
            return None
        return candidate
    except (OSError, ValueError, MaintenanceBuildError):
        return None


def _readable_stores(environment: Mapping[str, str]) -> tuple[Path, ...]:
    stores: list[Path] = []
    for variable in (component_store.STORE_ENVIRONMENT, component_store.READ_ONLY_STORE_ENVIRONMENT):
        try:
            store = component_store.from_environment(environment, variable=variable)
        except component_store.StoreError:
            continue
        if store is not None and store not in stores:
            stores.append(store)
    return tuple(stores)


def _writable_store(environment: Mapping[str, str]) -> Path | None:
    try:
        return component_store.from_environment(environment, variable=component_store.STORE_ENVIRONMENT)
    except component_store.StoreError:
        return None


def _restore_controller_from_stores(
    root: Path,
    program: native_programs.Program,
    key: str,
    build_id: str,
    *,
    clean: bool,
    stores: tuple[Path, ...],
) -> tuple[Path, dict] | None:
    for store in stores:
        temporary: Path | None = None
        try:
            with component_store.leased(store, key) as entry:
                if entry.job != JOB:
                    continue
                if set(entry.outputs["production"]) != {CONTROLLER_OUTPUT} or entry.outputs["fault"]:
                    continue
                inputs = entry.input_snapshot()
                if production_build_inputs.compare(root, inputs) is not None:
                    continue
                staging_dir = root / (CONTROLLER_RETAINED_DIRECTORY if clean else CONTROLLER_TARGET / "release")
                staging_dir.mkdir(parents=True, exist_ok=True)
                destination = staging_dir / program.binary
                temporary = runtime_components.stage_output(
                    destination, entry.iter_output("production", CONTROLLER_OUTPUT)
                )
            verify_controller(temporary)
            if clean:
                retained = retain_controller(root, temporary, program, build_id)
                return retained, inputs
            os.replace(temporary, destination)
            temporary = None
            _write_dirty_receipt(
                root / CONTROLLER_RETAINED_DIRECTORY / DIRTY_RECEIPT,
                store_key=key,
                build_id=build_id,
                binary=program.binary,
                digest=_file_sha256(destination),
                inputs=inputs,
            )
            return destination, inputs
        except (
            component_store.Miss,
            component_store.StoreError,
            runtime_components.ComponentError,
            MaintenanceBuildError,
            OSError,
        ):
            continue
        finally:
            if temporary is not None:
                temporary.unlink(missing_ok=True)
    return None


def _restore_bridge_from_stores(
    root: Path,
    key: str,
    build_id: str,
    *,
    clean: bool,
    stores: tuple[Path, ...],
) -> tuple[Path, dict] | None:
    for store in stores:
        temporary: Path | None = None
        try:
            with component_store.leased(store, key) as entry:
                if entry.job != JOB:
                    continue
                if set(entry.outputs["production"]) != {BRIDGE_OUTPUT} or entry.outputs["fault"]:
                    continue
                inputs = entry.input_snapshot()
                if production_build_inputs.compare(root, inputs) is not None:
                    continue
                staging_dir = (
                    root / maintenance_controller.RETAINED_DIRECTORY
                    if clean
                    else root / maintenance_controller.RETAINED_DIRECTORY / "cargo/release"
                )
                staging_dir.mkdir(parents=True, exist_ok=True)
                destination = staging_dir / "seeddeskctl"
                temporary = runtime_components.stage_output(
                    destination,
                    entry.iter_output("production", BRIDGE_OUTPUT),
                    identity=build_id,
                    shared=build_id,
                )
            verify_bridge(temporary, build_id)
            if clean:
                retained = maintenance_controller.retain_controller(root, temporary, build_id)
                return retained, inputs
            os.replace(temporary, destination)
            temporary = None
            _write_dirty_receipt(
                root / maintenance_controller.RETAINED_DIRECTORY / DIRTY_RECEIPT,
                store_key=key,
                build_id=build_id,
                binary="seeddeskctl",
                digest=_file_sha256(destination),
                inputs=inputs,
            )
            return destination, inputs
        except (
            component_store.Miss,
            component_store.StoreError,
            build_identity.BuildIdentityError,
            runtime_components.ComponentError,
            MaintenanceBuildError,
            OSError,
            ValueError,
        ):
            continue
        finally:
            if temporary is not None:
                temporary.unlink(missing_ok=True)
    return None


def _compile_with_observation(
    root: Path,
    command: list[str],
    *,
    env: Mapping[str, str] | None = None,
) -> production_build_inputs.Observation:
    observation = production_build_inputs.Observation()
    process = subprocess.Popen(
        command,
        cwd=root,
        stdout=subprocess.PIPE,
        stderr=None,
        env=env,
    )
    assert process.stdout is not None
    stream = process.stdout
    pending = b""
    os.set_blocking(stream.fileno(), False)
    try:
        with selectors.DefaultSelector() as selector:
            selector.register(stream, selectors.EVENT_READ)
            while True:
                exited = process.poll() is not None
                try:
                    chunk = os.read(stream.fileno(), 65536)
                except BlockingIOError:
                    if exited:
                        break
                    selector.select(0.1)
                    continue
                if not chunk:
                    break
                pending += chunk
                while pending:
                    endings = [pos for pos in (pending.find(b"\n"), pending.find(b"\r")) if pos >= 0]
                    if endings:
                        end = min(min(endings) + 1, MAX_CARGO_LINE_BYTES)
                    elif len(pending) >= MAX_CARGO_LINE_BYTES:
                        end = MAX_CARGO_LINE_BYTES
                    else:
                        break
                    line = pending[:end]
                    if end == MAX_CARGO_LINE_BYTES and not line.endswith((b"\n", b"\r")):
                        observation.unavailable = "a Cargo message exceeded the input observer bound"
                    else:
                        rendered = observation.line(line)
                        if rendered:
                            sys.stderr.buffer.write(rendered)
                            sys.stderr.buffer.flush()
                    pending = pending[end:]
        if pending:
            rendered = observation.line(pending)
            if rendered:
                sys.stderr.buffer.write(rendered)
                sys.stderr.buffer.flush()
    finally:
        stream.close()
        returncode = process.wait()
    if returncode != 0:
        raise subprocess.CalledProcessError(returncode, command)
    return observation


def _deposit_output(
    root: Path,
    head: str,
    store: Path,
    *,
    key: str,
    output_name: str,
    path: Path,
    inputs: dict | None,
    witness_error: str | None = None,
) -> str:
    if inputs is None:
        detail = f" ({witness_error})" if witness_error else ""
        return f"; compiler input witness unavailable{detail}"
    mismatch = production_build_inputs.compare(root, inputs)
    if mismatch is not None:
        return f"; compiler input witness could not be verified ({mismatch})"
    try:
        with ExitStack() as held:
            descriptor, metadata = held.enter_context(runtime_components.executable_descriptor(path))
            digest = hashlib.sha256()
            for block in runtime_components.executable_chunks(descriptor, metadata, path):
                digest.update(block)
            expected = digest.hexdigest()

            def require_clean():
                current_head, is_clean = runtime_components.checkout_state(root)
                if not is_clean or current_head != head:
                    raise MaintenanceBuildError("sources changed before outputs could be kept")

            require_clean()

            def contents():
                yield "production", output_name, runtime_components.executable_chunks(
                    descriptor, metadata, path, expected
                )
                if not build_identity._same_image(metadata, os.fstat(descriptor)):
                    raise MaintenanceBuildError(f"{path} changed before its output could be kept")
                require_clean()

            words = component_store.publish(
                store,
                job=JOB,
                key=key,
                outputs=contents(),
                built=True,
                inputs=inputs,
            )
        component_store.collect(store)
        return words
    except (
        MaintenanceBuildError,
        runtime_components.ComponentError,
        component_store.StoreError,
        OSError,
    ) as error:
        return f"; its output could not be kept ({error})"


def ensure_controller(
    root: Path,
    *,
    environment: Mapping[str, str] | None = None,
    allow_deposit: bool = True,
    timeout_seconds: float | None = None,
    report: Callable[[str], None] = lambda line: print(line, file=sys.stderr, flush=True),
) -> PreparedArtifact:
    """Return a verified `maintenance-controller` binary, reusing retained/stored outputs first;
    caller must hold `fixture_lane(root)`.
    """
    resolved = root.resolve()
    env = os.environ if environment is None else environment
    program = maintenance_program(resolved)
    head, clean = runtime_components.checkout_state(resolved)
    build_id = runtime_components.build_id_of(head, clean)
    key = controller_store_key(resolved, program)

    if clean:
        kept = retained_controller(resolved, program, build_id)
        if kept is not None:
            return PreparedArtifact(kept, "retained", key)
    else:
        dirty_candidate = resolved / CONTROLLER_TARGET / "release" / program.binary
        dirty_kept = _read_dirty_artifact(
            resolved,
            resolved / CONTROLLER_RETAINED_DIRECTORY / DIRTY_RECEIPT,
            dirty_candidate,
            store_key=key,
            build_id=build_id,
            binary=program.binary,
        )
        if dirty_kept is not None:
            try:
                verify_controller(dirty_kept, timeout_seconds=timeout_seconds)
                return PreparedArtifact(dirty_kept, "retained", key)
            except MaintenanceBuildError:
                pass

    stores = _readable_stores(env)
    restored = _restore_controller_from_stores(resolved, program, key, build_id, clean=clean, stores=stores)
    if restored is not None:
        restored_path, _inputs = restored
        report(f"Taking {CONTROLLER_OUTPUT} from the component store ({key[:12]}).")
        return PreparedArtifact(restored_path, "reused", key)

    target = resolved / CONTROLLER_TARGET
    command = [
        os.fspath(resolved / "scripts/cargo.sh"),
        "--manifest-path",
        os.fspath(resolved / program.manifest),
        "--target-dir",
        os.fspath(target),
        "build",
        "--release",
        "--locked",
        "--bin",
        program.binary,
        "--message-format=json-render-diagnostics",
    ]
    observation = _compile_with_observation(resolved, command)
    built = target / "release" / program.binary
    verify_controller(built, timeout_seconds=timeout_seconds)

    manifest_dir = Path(program.manifest).parent
    manifest_files = (
        program.manifest,
        (manifest_dir / "Cargo.lock").as_posix(),
        (manifest_dir / "rust-toolchain.toml").as_posix(),
        "rust-toolchain.toml",
        native_programs.DECLARATION,
    )
    inputs: dict | None = None
    witness_error: str | None = None
    try:
        inputs = production_build_inputs.collect(
            resolved,
            target,
            observation,
            expected_executables=(program.binary,),
            manifest_files=manifest_files,
            allow_varying_environment=CONTROLLER_ALLOWED_VARYING_ENVIRONMENT,
        )
    except (OSError, ValueError, build_inputs.Ineligible) as error:
        inputs = None
        witness_error = str(error)

    if clean:
        final_head, final_clean = runtime_components.checkout_state(resolved)
        if not final_clean or final_head != head:
            raise MaintenanceBuildError("the checkout changed while the maintenance controller was built")
        retained = retain_controller(resolved, built, program, build_id)
        words = ""
        if allow_deposit:
            store = _writable_store(env)
            if store is not None:
                words = _deposit_output(
                    resolved,
                    head,
                    store,
                    key=key,
                    output_name=CONTROLLER_OUTPUT,
                    path=retained,
                    inputs=inputs,
                    witness_error=witness_error,
                )
        report(f"Built {CONTROLLER_OUTPUT} ({key[:12]}){words}.")
        return PreparedArtifact(retained, "built", key, words)

    if inputs is not None:
        _write_dirty_receipt(
            resolved / CONTROLLER_RETAINED_DIRECTORY / DIRTY_RECEIPT,
            store_key=key,
            build_id=build_id,
            binary=program.binary,
            digest=_file_sha256(built),
            inputs=inputs,
        )
    witness_note = "; compiler input witness verified" if inputs is not None else f"; witness unavailable ({witness_error})"
    report(f"Built {CONTROLLER_OUTPUT} (dirty {key[:12]}){witness_note}.")
    return PreparedArtifact(built, "built", key)


def ensure_bridge(
    root: Path,
    *,
    environment: Mapping[str, str] | None = None,
    allow_deposit: bool = True,
    report: Callable[[str], None] = lambda line: print(line, file=sys.stderr, flush=True),
) -> PreparedArtifact:
    """Return a verified `maintenance-account-bridge` binary, reusing retained/stored outputs first;
    caller must hold `fixture_lane(root)`.
    """
    resolved = root.resolve()
    env = os.environ if environment is None else environment
    head, clean = runtime_components.checkout_state(resolved)
    build_id = runtime_components.build_id_of(head, clean)
    key = bridge_store_key(resolved)

    if clean:
        kept = maintenance_controller.retained_controller(resolved, build_id)
        if kept is not None:
            return PreparedArtifact(kept, "retained", key)
    else:
        dirty_candidate = resolved / maintenance_controller.RETAINED_DIRECTORY / "cargo/release/seeddeskctl"
        dirty_kept = _read_dirty_artifact(
            resolved,
            resolved / maintenance_controller.RETAINED_DIRECTORY / DIRTY_RECEIPT,
            dirty_candidate,
            store_key=key,
            build_id=build_id,
            binary="seeddeskctl",
        )
        if dirty_kept is not None:
            try:
                verify_bridge(dirty_kept, build_id)
                return PreparedArtifact(dirty_kept, "retained", key)
            except MaintenanceBuildError:
                pass

    stores = _readable_stores(env)
    restored = _restore_bridge_from_stores(resolved, key, build_id, clean=clean, stores=stores)
    if restored is not None:
        restored_path, _inputs = restored
        report(f"Taking {BRIDGE_OUTPUT} from the component store ({key[:12]}).")
        return PreparedArtifact(restored_path, "reused", key)

    target = resolved / maintenance_controller.RETAINED_DIRECTORY / "cargo"
    compile_env = dict(os.environ)
    compile_env.pop("SEEDDESK_ACCEPT_KNOWN_ADVISORIES", None)
    compile_env.pop("SEEDDESK_ACCEPT_UNREADABLE_AUDITS", None)
    command = [
        os.fspath(resolved / "scripts/cargo.sh"),
        "--build-id",
        build_id,
        "--target-dir",
        os.fspath(target),
        *maintenance_controller.CONTROLLER_ARGUMENTS,
        "--message-format=json-render-diagnostics",
    ]
    observation = _compile_with_observation(resolved, command, env=compile_env)
    built = target / "release/seeddeskctl"
    verify_bridge(built, build_id)

    inputs: dict | None = None
    witness_error: str | None = None
    try:
        inputs = production_build_inputs.collect(
            resolved,
            target,
            observation,
            expected_executables=("seeddeskctl",),
            manifest_files=("Cargo.toml", "Cargo.lock", "rust-toolchain.toml"),
        )
    except (OSError, ValueError, build_inputs.Ineligible) as error:
        inputs = None
        witness_error = str(error)

    if clean:
        final_head, final_clean = runtime_components.checkout_state(resolved)
        if not final_clean or final_head != head:
            raise MaintenanceBuildError("the checkout changed while the maintenance account bridge was built")
        retained = maintenance_controller.retain_controller(resolved, built, build_id)
        words = ""
        if allow_deposit:
            store = _writable_store(env)
            if store is not None:
                words = _deposit_output(
                    resolved,
                    head,
                    store,
                    key=key,
                    output_name=BRIDGE_OUTPUT,
                    path=retained,
                    inputs=inputs,
                    witness_error=witness_error,
                )
        report(f"Built {BRIDGE_OUTPUT} ({key[:12]}){words}.")
        return PreparedArtifact(retained, "built", key, words)

    if inputs is not None:
        _write_dirty_receipt(
            resolved / maintenance_controller.RETAINED_DIRECTORY / DIRTY_RECEIPT,
            store_key=key,
            build_id=build_id,
            binary="seeddeskctl",
            digest=_file_sha256(built),
            inputs=inputs,
        )
    witness_note = "; compiler input witness verified" if inputs is not None else f"; witness unavailable ({witness_error})"
    report(f"Built {BRIDGE_OUTPUT} (dirty {key[:12]}){witness_note}.")
    return PreparedArtifact(built, "built", key)


def prepare(
    root: Path,
    *,
    environment: Mapping[str, str] | None = None,
    report: Callable[[str], None] = lambda line: print(line, flush=True),
) -> PreparedSet:
    resolved = root.resolve()
    env = os.environ if environment is None else environment
    with fixture_lane(resolved):
        controller = ensure_controller(resolved, environment=env, allow_deposit=True, report=report)
        bridge = ensure_bridge(resolved, environment=env, allow_deposit=True, report=report)
    if controller.outcome != "built" and bridge.outcome != "built":
        combined_key = build_inputs.digest({"controller": controller.store_key, "bridge": bridge.store_key})
        runtime_components.record_reuse(JOB, combined_key, env)
        report(
            f"{JOB} reused both maintenance binaries without compiling "
            f"(controller {controller.outcome} {controller.store_key[:12]}, "
            f"bridge {bridge.outcome} {bridge.store_key[:12]})."
        )
    return PreparedSet(controller=controller, bridge=bridge)


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument(
        "--root",
        type=Path,
        default=SCRIPTS.parent,
        help="the checkout; by default the one this script belongs to",
    )
    commands = parser.add_subparsers(dest="command", required=True)
    commands.add_parser("prepare", help="prepare both VM maintenance binaries ahead of VM runs")
    arguments = parser.parse_args(argv)
    try:
        prepare(arguments.root.resolve())
    except (MaintenanceBuildError, runtime_components.ComponentError, subprocess.CalledProcessError, OSError, ValueError) as error:
        print(f"The VM maintenance fixture binaries cannot be prepared: {error}", file=sys.stderr, flush=True)
        return 1
    return 0


if __name__ == "__main__":
    raise SystemExit(command_main(main))
