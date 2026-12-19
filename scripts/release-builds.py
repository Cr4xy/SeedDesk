#!/usr/bin/env python3
"""
Build and validate runtime component release executables (ThinLTO, panic="abort", line tables) in
isolated COMPONENT_TARGET_LEAF dirs so --component jobs build concurrently and warm complete builds,
then atomically publish into target/release under the release-build lock.
Fault twins are checked builds (scripts/runtime_components.py fault), not release builds; binaries
are verified for build identity and zero test-only features.
"""

from __future__ import annotations

import host_storage
import argparse
from dataclasses import dataclass
import errno
import hashlib
import json
import math
import os
from pathlib import Path
import queue
import secrets
import selectors
import shutil
import signal
import stat
import subprocess
import sys
import tempfile
import threading
import time
from typing import BinaryIO
import build_inputs
import job_trace
import production_build_inputs
from process_scope import cancellation_boundary, current_cancellation, command_main


from bounded_scheduler import (
    SchedulerError,
    await_exits,
    collect_bounded_output,
    kill_and_reap_process_group,
    observe_process_exit,
    process_group_has_live_members,
)

from dependency_security_attempt import (
    ATTEMPT_REQUIRED_ENVIRONMENT,
    AttemptError,
    inherited_attempt_descriptors,
)
from lock_context import (
    acquire_flock,
    describe_lock,
    LockMode,
    LockPurpose,
    publish_exclusive_context,
    release_flock,
)
from runtime_components import test_only_features


ROOT = Path(__file__).resolve().parents[1]
CHAIN_ORDER = ("production",)
LOCK_LEAF = ".seeddesk-release-build.lock"
#: Below the production target, each component's own production Cargo target.
#: `scripts/build_cache.py` declares the layout and collects it.
COMPONENT_TARGET_LEAF = "seeddesk-component-targets"
TERMINATE_GRACE_SECONDS = 2.0
KILL_GRACE_SECONDS = 2.0
LOCK_POLL_SECONDS = 0.1
PROBE_TIMEOUT_SECONDS = 30.0
MAX_ARTIFACT_BYTES = 256 * 1024 * 1024
COPY_BLOCK_BYTES = 1024 * 1024

# Every executable emitted by the release commands. Repository
# applications and Xwayland are built by disjoint complete-gate lanes.
RELEASE_ARTIFACTS = (
    "seeddesk-mutator",
    "seeddesk-desktop",
    "seeddesk-session-bus-holder",
    "seeddesk-renderer",
    "seeddesk",
    "seeddeskctl",
    "seeddesk-recorder",
    "seeddesk-app-catalog",
    "seeddesk-merge-manager",
    "seeddesk_vm_wayland_probe",
    "seeddesk_vm_shutdown_probe",
    "seeddesk_vm_mutator_seed",
)

# Per-component artifacts in build order (kept in sync with scripts/runtime_components.py); root
# excludes the app catalog executable so app manifest changes never rebuild the broker.
COMPONENT_ARTIFACTS = {
    "mutator": ("seeddesk-mutator", "seeddesk_vm_mutator_seed"),
    "desktop": ("seeddesk-desktop", "seeddesk-session-bus-holder"),
    "renderer": ("seeddesk-renderer",),
    "root": (
        "seeddesk",
        "seeddeskctl",
        "seeddesk-recorder",
        "seeddesk_vm_wayland_probe",
        "seeddesk_vm_shutdown_probe",
    ),
    "merge-manager": ("seeddesk-merge-manager",),
}
# Components built by single-package Cargo invocations to prevent feature unification across
# packages (notably merge-manager must link the root library without native); others use lane
# scripts.
COMPONENT_PACKAGES = {
    "root": ("seeddesk", "root release build"),
    "renderer": ("seeddesk-renderer", "render daemon release build"),
    "merge-manager": ("seeddesk-merge-manager", "merge-manager release build"),
}
MANIFEST_PROBES = (
    ("seeddesk-desktop", "--seeddesk-manifest"),
    ("seeddesk-renderer", "--seeddesk-manifest"),
    ("seeddesk-app-catalog", "--seeddesk-app-catalog"),
)

class ReleaseBuildError(RuntimeError):
    """An invalid or internally inconsistent release-build request."""


class ReleaseBuildCancelled(RuntimeError):
    """The coordinator was interrupted outside a child process."""


@dataclass(frozen=True)
class ArtifactSnapshot:
    name: str
    sha256: str
    size: int


@dataclass(frozen=True)
class VariantSnapshot:
    name: str
    directory: Path
    artifacts: tuple[ArtifactSnapshot, ...]


@dataclass(frozen=True)
class ChainResult:
    name: str
    returncode: int
    cancelled: bool


def _normalized_target(path: Path, label: str) -> Path:
    if not path.is_absolute():
        raise ReleaseBuildError(f"the {label} target directory must be absolute")
    return path.resolve(strict=False)


def _validate_build_id(value: str, label: str) -> str:
    if not value or "\n" in value or "\r" in value or len(value) > 200:
        raise ReleaseBuildError(f"the {label} build identity is invalid")
    return value


def _attempt_descriptors() -> tuple[int, ...]:
    required_value = os.environ.get(ATTEMPT_REQUIRED_ENVIRONMENT)
    if required_value not in {None, "1"}:
        raise ReleaseBuildError(
            "the dependency-security attempt requirement is malformed"
        )
    try:
        return inherited_attempt_descriptors(required=required_value == "1")
    except AttemptError as error:
        raise ReleaseBuildError(
            f"the dependency-security attempt is unavailable: {error}"
        ) from error


def _owned_real_directory(path: Path, label: str) -> None:
    try:
        path.mkdir(mode=0o755, parents=True, exist_ok=True)
    except FileExistsError:
        pass  # Something else stands there, which the check below names.
    metadata = path.lstat()
    if (
        not stat.S_ISDIR(metadata.st_mode)
        or stat.S_ISLNK(metadata.st_mode)
        or metadata.st_uid != os.geteuid()
    ):
        raise ReleaseBuildError(
            f"the {label} must be a real directory owned by this user: {path}"
        )


def _open_regular_lock(path: Path) -> int:
    flags = os.O_RDWR | os.O_CREAT | getattr(os, "O_CLOEXEC", 0)
    flags |= getattr(os, "O_NOFOLLOW", 0)
    descriptor = os.open(path, flags, 0o600)
    metadata = os.fstat(descriptor)
    if not stat.S_ISREG(metadata.st_mode) or metadata.st_uid != os.geteuid():
        os.close(descriptor)
        raise ReleaseBuildError(
            f"the release compilation lock is not a regular file owned by this user: {path}"
        )
    return descriptor


def _remove_temporary_directory(path: Path, parent: Path, prefix: str) -> None:
    if path.parent != parent or not path.name.startswith(prefix):
        raise ReleaseBuildError(
            f"refusing to remove an unexpected release-build temporary directory: {path}"
        )
    try:
        metadata = path.lstat()
    except FileNotFoundError:
        return
    if not stat.S_ISDIR(metadata.st_mode) or stat.S_ISLNK(metadata.st_mode):
        raise ReleaseBuildError(
            f"release-build temporary output is not a real directory: {path}"
        )
    shutil.rmtree(path)


def _sha256_file(path: Path) -> str:
    flags = os.O_RDONLY | getattr(os, "O_CLOEXEC", 0)
    flags |= getattr(os, "O_NOFOLLOW", 0)
    descriptor = os.open(path, flags)
    try:
        digest = hashlib.sha256()
        while block := os.read(descriptor, COPY_BLOCK_BYTES):
            digest.update(block)
        return digest.hexdigest()
    finally:
        os.close(descriptor)


def check_test_only_features(directory: Path, names: tuple[str, ...]) -> None:
    """Refuse a production executable carrying a test-only feature
    (`scripts/runtime_components.py` reads the markers)."""
    for name in names:
        carried = test_only_features(directory / name)
        if carried:
            raise ReleaseBuildError(
                f"production release artifact {name} carries the test-only "
                f"feature {', '.join(sorted(carried))}; a production executable must "
                "never link code built with it. `scripts/cargo.sh tree -e features "
                "--release -i seeddesk` shows which dependency or feature enables it"
            )


class ChainCoordinator:

    def __init__(
        self,
        production_target: Path,
        production_build_id: str,
        attempt_descriptors: tuple[int, ...],
        components: tuple[str, ...] | None = None,
    ) -> None:
        # components=None builds all components plus the app catalog; named components build only
        # their own binaries, each published individually alongside other components' outputs.
        self.components = components
        self.selected = components or tuple(COMPONENT_ARTIFACTS)
        if components is None:
            self.artifacts = RELEASE_ARTIFACTS
        else:
            selected = {name for component in components for name in COMPONENT_ARTIFACTS[component]}
            self.artifacts = tuple(name for name in RELEASE_ARTIFACTS if name in selected)
        self.targets = {"production": production_target}
        self.component_targets = {
            "production": {component: production_target / COMPONENT_TARGET_LEAF / component
                           for component in self.selected},
        }
        self.build_ids = {"production": production_build_id}
        self.attempt_descriptors = attempt_descriptors
        self.stop_requested = threading.Event()
        self.publication_lock = threading.RLock()
        self.publication_committed = False
        self.state_lock = threading.Lock()
        #: Notified whenever a command leaves `active`.
        self.active_changed = threading.Condition(self.state_lock)
        self.output_lock = threading.Lock()
        self.results: queue.Queue[ChainResult] = queue.Queue()
        self.active: dict[str, subprocess.Popen[bytes]] = {}
        self.cancelled_chains: set[str] = set()
        self.signal_number: int | None = None
        self.input_observations = {}
        self.component_inputs = {}
        self.output_broken = False
        self.storage_failures: dict[str, str] = {}
        self.snapshots: dict[str, VariantSnapshot] = {}
        self.lock_descriptors: list[int] = []

    def note_signal(self, signum: int) -> None:
        with self.publication_lock:
            # Publication is the transaction's commit point. A signal received
            # after it cannot undo a valid, independently checked generation,
            # so let the successful coordinator return normally.
            if self.publication_committed:
                return
            if self.signal_number is None:
                self.signal_number = signum
            self.stop_requested.set()

    def _emit(self, chain: str, payload: bytes) -> None:
        if host_storage.storage_text(payload.decode("utf-8", errors="replace")):
            self.storage_failures[chain] = payload.decode("utf-8", errors="replace")[:2048]
        prefix = f"[{chain}] ".encode("ascii")
        with self.output_lock:
            if self.output_broken:
                return
            output = sys.stdout.buffer
            try:
                output.write(prefix)
                output.write(payload)
                if not payload.endswith((b"\n", b"\r")):
                    output.write(b"\n")
                output.flush()
            except (BrokenPipeError, OSError):
                self.output_broken = True

    def _stream_output(self, chain: str, stream: BinaryIO, process: subprocess.Popen[bytes]) -> None:
        # Bound partial records and drain only available output after the
        # leader exits. A fork-inherited pipe in another process must never
        # hold this worker open, and a missing newline must not grow memory.
        pending = b""
        drained_after_exit = 0
        os.set_blocking(stream.fileno(), False)
        with selectors.DefaultSelector() as selector:
            selector.register(stream, selectors.EVENT_READ)
            while True:
                exited = observe_process_exit(process) is not None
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
                    endings = [position for position in (pending.find(b"\n"), pending.find(b"\r")) if position >= 0]
                    if endings:
                        end = min(min(endings) + 1, 1024 * 1024)
                    elif len(pending) >= 1024 * 1024:
                        end = 1024 * 1024
                    else:
                        break
                    line = pending[:end]
                    observation = getattr(self, "input_observations", {}).get(chain)
                    if observation is not None:
                        if end == 1024 * 1024 and not line.endswith((b"\n", b"\r")):
                            observation.unavailable = "a Cargo message exceeded the input observer bound"
                        line = observation.line(line)
                    while line:
                        self._emit(chain, line[:65536])
                        line = line[65536:]
                    pending = pending[end:]
                if exited:
                    drained_after_exit += len(chunk)
                    if drained_after_exit >= 4 * 1024 * 1024:
                        break
        if pending:
            observation = getattr(self, "input_observations", {}).get(chain)
            if observation is not None:
                pending = observation.line(pending)
            while pending:
                self._emit(chain, pending[:65536])
                pending = pending[65536:]

    def _cargo_target(self, chain: str, component: str) -> Path:
        return self.component_targets[chain][component]

    def _artifact_source(self, chain: str, name: str) -> Path:
        """Where Cargo leaves the executable `name` for `chain`.
        The catalog, which no component names, is the root build's."""
        component = next((component for component in self.selected
                          if name in COMPONENT_ARTIFACTS[component]), "root")
        return self._cargo_target(chain, component) / "release" / name

    def _commands(self, chain: str) -> tuple[tuple[str, list[str]], ...]:
        build_id = self.build_ids[chain]

        def command(component: str) -> tuple[str, list[str]]:
            target = os.fspath(self._cargo_target(chain, component))
            if component not in COMPONENT_PACKAGES:
                lane = {"mutator": ("Mutator release build", "scripts/mutator-lane.sh"),
                        "desktop": ("desktop generation release build", "scripts/desktop-lane.sh")}
                label, script = lane[component]
                return label, [
                    os.fspath(ROOT / script),
                    "--build-only",
                    "--observe-build-inputs",
                    "--target-dir",
                    target,
                    "--build-id",
                    build_id,
                ]
            package, label = COMPONENT_PACKAGES[component]
            arguments = [
                os.fspath(ROOT / "scripts/cargo.sh"),
                "--target-dir",
                target,
                "--build-id",
                build_id,
                "build",
                "-p",
                package,
                "--release",
                "--locked",
                "--message-format=json-render-diagnostics",
            ]
            if self.components is None:
                arguments.append("--bins")
            else:
                for name in COMPONENT_ARTIFACTS[component]:
                    arguments.extend(("--bin", name))
            return label, arguments

        return tuple(
            command(component) for component in COMPONENT_ARTIFACTS if component in self.selected
        )

    def _run_command(self, chain: str, label: str, command: list[str]) -> tuple[int, bool]:
        if self.stop_requested.is_set():
            return 128 + signal.SIGTERM, True
        self.storage_failures.pop(chain, None)
        self._emit(chain, f"Starting {label}.\n".encode("utf-8"))
        trace_id = job_trace.start(label, kind="build")
        returncode = 1
        cancelled = False
        try:
            process = subprocess.Popen(
                command,
                cwd=ROOT,
                stdout=subprocess.PIPE,
                stderr=subprocess.STDOUT,
                start_new_session=True,
                pass_fds=self.attempt_descriptors,
            )
            cancel_now = False
            with self.state_lock:
                self.active[chain] = process
                if self.stop_requested.is_set():
                    self.cancelled_chains.add(chain)
                    cancel_now = True
            if cancel_now:
                self._signal_process_group(process, signal.SIGTERM)
            assert process.stdout is not None
            try:
                self._stream_output(chain, process.stdout, process)
                while observe_process_exit(process) is None:
                    await_exits((process,), None)
            finally:
                process.stdout.close()
                # Signal before reaping, and serialize that final reap/removal
                # against the coordinator's cancellation signals. A copied Popen
                # whose PID has been freed is never a safe later signal target.
                with self.state_lock:
                    self._signal_process_group(process, signal.SIGKILL)
                next_report = time.monotonic() + 60
                while process_group_has_live_members(process):
                    if time.monotonic() >= next_report:
                        self._emit(chain, b"Waiting for killed command processes to finish kernel cleanup.\n")
                        next_report = time.monotonic() + 60
                    await_exits((process,), max(0.0, next_report - time.monotonic()))
                with self.state_lock:
                    returncode = process.wait()
                    if self.active.get(chain) is process:
                        del self.active[chain]
                        self.active_changed.notify_all()
                    cancelled = chain in self.cancelled_chains
            if returncode < 0:
                returncode = 128 - returncode
            if returncode and not cancelled and chain in self.storage_failures:
                returncode = host_storage.report(self.storage_failures[chain])
            return returncode, cancelled
        finally:
            job_trace.finish(trace_id, returncode == 0 and not cancelled)

    @staticmethod
    def _signal_process_group(process: subprocess.Popen[bytes], signum: int) -> None:
        try:
            os.killpg(process.pid, signum)
        except ProcessLookupError:
            pass

    def _cancel_active(self) -> None:
        self.stop_requested.set()
        with self.state_lock:
            for chain, process in self.active.items():
                self.cancelled_chains.add(chain)
                self._signal_process_group(process, signal.SIGTERM)
        with self.state_lock:
            if self.active_changed.wait_for(lambda: not self.active, TERMINATE_GRACE_SECONDS):
                return
            for process in self.active.values():
                self._signal_process_group(process, signal.SIGKILL)

    def _acquire_release_caches(self) -> None:
        _owned_real_directory(self.targets["production"], "production target")
        # A build holds only its components' own Cargo targets while it
        # compiles; the shared release outputs are locked for its publication
        # alone.
        caches = [self._cargo_target(chain, component)
                  for chain in CHAIN_ORDER for component in self.selected]
        for cache in caches:
            _owned_real_directory(cache, "runtime component release compilation cache")
        self.lock_descriptors = self._lock_exclusively(cache / LOCK_LEAF for cache in caches)

    def _lock_exclusively(self, paths) -> list[int]:
        lock_paths = sorted(set(paths), key=os.fspath)
        acquired: list[int] = []
        try:
            for lock_path in lock_paths:
                descriptor = _open_regular_lock(lock_path)
                announced = False
                try:
                    while not acquire_flock(
                        descriptor,
                        LockMode.EXCLUSIVE,
                        blocking=False,
                        purpose=LockPurpose.ACCEPTANCE_BUILD_LANE,
                    ):
                        if not announced:
                            self._emit(
                                "release-builds",
                                (
                                    "Waiting for another release build to finish using "
                                    "a shared output or compilation cache; this build "
                                    "continues automatically when it is free. Requested "
                                    "purpose=acceptance_build_lane. Published acquisition: "
                                    f"{describe_lock(lock_path)}\n"
                                ).encode("utf-8"),
                            )
                            announced = True
                        if self.stop_requested.wait(LOCK_POLL_SECONDS):
                            raise ReleaseBuildCancelled
                    publish_exclusive_context(
                        descriptor, LockPurpose.ACCEPTANCE_BUILD_LANE
                    )
                except BaseException:
                    # Unlocking a description that holds nothing changes
                    # nothing; one whose publication failed is unlocked.
                    try:
                        release_flock(descriptor)
                    finally:
                        os.close(descriptor)
                    raise
                acquired.append(descriptor)
        except BaseException:
            self._unlock(acquired)
            raise
        return acquired

    @staticmethod
    def _unlock(descriptors: list[int]) -> None:
        for descriptor in reversed(descriptors):
            try:
                release_flock(descriptor)
            finally:
                os.close(descriptor)

    def _release_release_caches(self) -> None:
        descriptors, self.lock_descriptors = self.lock_descriptors, []
        self._unlock(descriptors)

    def _copy_artifact(self, source: Path, destination: Path) -> ArtifactSnapshot:
        input_flags = os.O_RDONLY | getattr(os, "O_CLOEXEC", 0)
        input_flags |= getattr(os, "O_NOFOLLOW", 0)
        source_descriptor = os.open(source, input_flags)
        temporary = destination.with_name(
            f".{destination.name}.copy-{os.getpid()}-{secrets.token_hex(8)}"
        )
        try:
            metadata = os.fstat(source_descriptor)
            if (
                not stat.S_ISREG(metadata.st_mode)
                or metadata.st_mode & 0o111 == 0
                or metadata.st_size <= 0
                or metadata.st_size > MAX_ARTIFACT_BYTES
            ):
                raise ReleaseBuildError(
                    f"release artifact is not a bounded executable regular file: {source}"
                )
            linked = self._link_artifact(source, source_descriptor, metadata, temporary)
            if linked is not None:
                os.replace(temporary, destination)
                return ArtifactSnapshot(destination.name, linked, metadata.st_size)
            # Copy in a child process and never open temporary writable here: another thread's
            # fork-before-exec inherits all parent FDs (even O_CLOEXEC), which would cause ETXTBSY
            # on the snapshot probe until the child is reaped.
            self._copy_in_child(source_descriptor, temporary)
            copy_descriptor = os.open(temporary, input_flags)
            try:
                copy_metadata = os.fstat(copy_descriptor)
                if not stat.S_ISREG(copy_metadata.st_mode) or copy_metadata.st_size != metadata.st_size:
                    raise ReleaseBuildError(
                        f"release artifact changed size while it was copied: {source}"
                    )
                digest = self._descriptor_digest(copy_descriptor, source)
                # Changing a mode needs ownership, not a writable descriptor.
                os.fchmod(copy_descriptor, metadata.st_mode & 0o777)
            finally:
                os.close(copy_descriptor)
            source_digest = self._descriptor_digest(source_descriptor, source)
            copied_metadata = os.fstat(source_descriptor)
            if source_digest != digest or (
                copied_metadata.st_dev,
                copied_metadata.st_ino,
                copied_metadata.st_size,
                copied_metadata.st_mtime_ns,
                copied_metadata.st_ctime_ns,
            ) != (
                metadata.st_dev,
                metadata.st_ino,
                metadata.st_size,
                metadata.st_mtime_ns,
                metadata.st_ctime_ns,
            ):
                raise ReleaseBuildError(
                    f"release artifact changed while it was copied: {source}"
                )
            # No fsync, as for a stamped executable (scripts/build_identity.py):
            # the rename keeps readers from a partial copy, and a copy lost to
            # a power cut is made again by the next build.
            os.replace(temporary, destination)
            return ArtifactSnapshot(destination.name, digest, metadata.st_size)
        finally:
            os.close(source_descriptor)
            temporary.unlink(missing_ok=True)

    def _copy_in_child(self, source_descriptor: int, destination: Path) -> None:
        """Copy read-only source_descriptor to destination via child stdin so concurrent path
        replacement cannot swap the file; bounded by file size and cancellation rather than a
        wall-clock timeout.
        """
        process = subprocess.Popen(
            ["cp", "--", "/dev/stdin", os.fspath(destination)],
            cwd="/",
            env={
                "PATH": "/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin",
                "LANG": "C.UTF-8",
                "LC_ALL": "C.UTF-8",
            },
            stdin=source_descriptor,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            start_new_session=True,
        )

        def check_cancelled() -> None:
            if self.stop_requested.is_set():
                raise ReleaseBuildCancelled

        try:
            _stdout, stderr = collect_bounded_output(
                process, timeout_seconds=math.inf,
                max_output_bytes=64 * 1024, check_cancelled=check_cancelled,
            )
        except SchedulerError as error:
            raise ReleaseBuildError(str(error)) from error
        finally:
            kill_and_reap_process_group(process)
        if process.returncode != 0:
            detail = stderr[:512].decode("utf-8", errors="replace").strip()
            raise ReleaseBuildError(
                f"could not copy a release artifact to {destination}: status "
                f"{process.returncode}: {detail}"
            )

    def _descriptor_digest(self, descriptor: int, source: Path) -> str:
        digest = hashlib.sha256()
        offset = 0
        while block := os.pread(descriptor, COPY_BLOCK_BYTES, offset):
            if self.stop_requested.is_set():
                raise ReleaseBuildCancelled
            offset += len(block)
            if offset > MAX_ARTIFACT_BYTES:
                raise ReleaseBuildError(
                    f"release artifact grew beyond the copy limit: {source}"
                )
            digest.update(block)
        return digest.hexdigest()

    def _link_artifact(
        self,
        source: Path,
        source_descriptor: int,
        metadata: os.stat_result,
        temporary: Path,
    ) -> str | None:
        """Hard-link snapshot (returning None to fall back to copy) to avoid rewriting unchanged
        binaries: Cargo, scripts/build_identity.py, and publication always replace via
        unlink/rename, never in-place, and digest/probes still verify the inode.
        """
        try:
            os.link(source, temporary, follow_symlinks=False)
        except OSError as error:
            if error.errno in (errno.EXDEV, errno.EPERM, errno.EMLINK, errno.ENOTSUP):
                return None
            raise
        linked = os.lstat(temporary)
        if not stat.S_ISREG(linked.st_mode) or (linked.st_dev, linked.st_ino) != (
            metadata.st_dev,
            metadata.st_ino,
        ):
            raise ReleaseBuildError(f"release artifact changed while it was linked: {source}")
        digest = hashlib.sha256()
        while block := os.read(source_descriptor, COPY_BLOCK_BYTES):
            if self.stop_requested.is_set():
                raise ReleaseBuildCancelled
            digest.update(block)
        after = os.fstat(source_descriptor)
        if (after.st_size, after.st_mtime_ns) != (metadata.st_size, metadata.st_mtime_ns):
            raise ReleaseBuildError(f"release artifact changed while it was linked: {source}")
        return digest.hexdigest()

    def _run_probe(self, path: Path, argument: str) -> bytes:
        # No writable descriptor to a snapshot is ever open in this process
        # (`_copy_artifact` copies in a child), so a probe another worker is
        # starting cannot make this exec fail with ETXTBSY.
        process = subprocess.Popen(
            [os.fspath(path), argument],
            cwd="/",
            env={
                "PATH": "/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin",
                "LANG": "C.UTF-8",
                "LC_ALL": "C.UTF-8",
            },
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            start_new_session=True,
        )

        def check_cancelled() -> None:
            if self.stop_requested.is_set():
                raise ReleaseBuildCancelled

        try:
            stdout, stderr = collect_bounded_output(
                process, timeout_seconds=PROBE_TIMEOUT_SECONDS,
                max_output_bytes=1024 * 1024, check_cancelled=check_cancelled,
            )
        except subprocess.TimeoutExpired as error:
            raise ReleaseBuildError("release artifact build-identity probe timed out") from error
        except SchedulerError as error:
            raise ReleaseBuildError(str(error)) from error
        finally:
            kill_and_reap_process_group(process)
        if process.returncode != 0:
            detail = stderr[:512].decode("utf-8", errors="replace").strip()
            raise ReleaseBuildError(
                f"release artifact probe failed for {path} with status "
                f"{process.returncode}: {detail}"
            )
        if len(stdout) > 1024 * 1024:
            raise ReleaseBuildError(f"release artifact probe output is oversized: {path}")
        return stdout

    def _validate_snapshot(self, snapshot: VariantSnapshot) -> None:
        expected_build_id = self.build_ids[snapshot.name]
        expected = {artifact.name: artifact for artifact in snapshot.artifacts}
        if set(expected) != set(self.artifacts):
            raise ReleaseBuildError(
                f"the {snapshot.name} release snapshot has an incomplete artifact set"
            )
        for name in self.artifacts:
            if self.stop_requested.is_set():
                raise ReleaseBuildCancelled
            artifact = expected[name]
            path = snapshot.directory / name
            metadata = path.lstat()
            if (
                not stat.S_ISREG(metadata.st_mode)
                or stat.S_ISLNK(metadata.st_mode)
                or metadata.st_mode & 0o111 == 0
                or metadata.st_size != artifact.size
            ):
                raise ReleaseBuildError(
                    f"the {snapshot.name} release snapshot changed after copying: {path}"
                )
            digest = _sha256_file(path)
            if digest != artifact.sha256:
                raise ReleaseBuildError(
                    f"the {snapshot.name} release snapshot digest changed: {path}"
                )
            identity = self._run_probe(path, "--seeddesk-build-id")
            try:
                reported = identity.decode("utf-8").strip()
            except UnicodeDecodeError as error:
                raise ReleaseBuildError(
                    f"release artifact returned a non-UTF-8 build identity: {path}"
                ) from error
            if reported != expected_build_id:
                raise ReleaseBuildError(
                    f"{snapshot.name} release artifact {name} reported build identity "
                    f"{reported!r}, expected {expected_build_id!r}"
                )

        for name, argument in MANIFEST_PROBES:
            if name not in self.artifacts:
                continue
            if self.stop_requested.is_set():
                raise ReleaseBuildCancelled
            path = snapshot.directory / name
            try:
                manifest = json.loads(self._run_probe(path, argument))
            except (json.JSONDecodeError, UnicodeDecodeError) as error:
                raise ReleaseBuildError(
                    f"{snapshot.name} release artifact {name} returned an invalid manifest"
                ) from error
            if not isinstance(manifest, dict) or manifest.get("build_id") != expected_build_id:
                raise ReleaseBuildError(
                    f"{snapshot.name} release artifact {name} returned a manifest for "
                    "another build identity"
                )

    def _snapshot_variant(self, chain: str) -> None:
        parent = self.targets[chain]
        prefix = f".seeddesk-{chain}-release-"
        directory = Path(tempfile.mkdtemp(prefix=prefix, dir=parent))
        try:
            artifacts = tuple(
                self._copy_artifact(
                    self._artifact_source(chain, name),
                    directory / name,
                )
                for name in self.artifacts
            )
            snapshot = VariantSnapshot(chain, directory, artifacts)
            self._validate_snapshot(snapshot)
            check_test_only_features(directory, self.artifacts)
        except BaseException:
            _remove_temporary_directory(directory, parent, prefix)
            raise
        self.snapshots[chain] = snapshot
        self._emit(
            chain,
            b"Copied and independently validated the exact release artifacts.\n",
        )

    def _publish_component_snapshots(self) -> None:
        """Atomically rename each validated binary individually into the shared release dir (never
        replacing the whole dir since other component jobs publish concurrently) and re-probe it in
        place under the target release-build lock.
        """
        if self.stop_requested.is_set():
            raise ReleaseBuildCancelled
        held = self._lock_exclusively(target / LOCK_LEAF for target in self.targets.values())
        try:
            for chain in CHAIN_ORDER:
                _owned_real_directory(self.targets[chain] / "release", f"{chain} release output")
            for chain in CHAIN_ORDER:
                snapshot = self.snapshots[chain]
                release = self.targets[chain] / "release"
                for artifact in snapshot.artifacts:
                    os.replace(snapshot.directory / artifact.name, release / artifact.name)
            for chain in CHAIN_ORDER:
                self._validate_snapshot(VariantSnapshot(
                    chain, self.targets[chain] / "release", self.snapshots[chain].artifacts))
            with self.publication_lock:
                if self.stop_requested.is_set():
                    raise ReleaseBuildCancelled
                self.publication_committed = True
            for component, inputs in self.component_inputs.items():
                try:
                    outputs = {name: _sha256_file(self.targets["production"] / "release" / name)
                               for name in COMPONENT_ARTIFACTS[component]}
                    production_build_inputs.write_receipt(self.targets["production"], component,
                                                          self.build_ids["production"], inputs, outputs)
                except (OSError, ValueError, KeyError, TypeError, build_inputs.Ineligible) as error:
                    self._emit("production", f"{component} input receipt unavailable for shared reuse: {error}\n".encode())
        finally:
            self._unlock(held)

    def _publish_snapshots(self) -> None:
        self._publish_component_snapshots()

    def _cleanup_snapshots(self) -> None:
        for chain, snapshot in tuple(self.snapshots.items()):
            prefix = f".seeddesk-{chain}-release-"
            try:
                # The production snapshot is the live release directory itself.
                if snapshot.directory != self.targets[chain] / "release":
                    _remove_temporary_directory(
                        snapshot.directory, self.targets[chain], prefix
                    )
            finally:
                self.snapshots.pop(chain, None)

    def _run_chain(self, chain: str) -> None:
        try:
            components = [component for component in COMPONENT_ARTIFACTS if component in self.selected]
            for component, (label, command) in zip(components, self._commands(chain), strict=True):
                receipt = production_build_inputs.receipt_path(self.targets[chain], component)
                try:
                    receipt.unlink(missing_ok=True)
                except OSError as error:
                    self._emit(chain, f"Could not retire a previous input receipt: {error}\n".encode())
                observation = production_build_inputs.Observation()
                self.input_observations[chain] = observation
                returncode, cancelled = self._run_command(chain, label, command)
                self.input_observations.pop(chain, None)
                if returncode != 0 or cancelled:
                    self.results.put(ChainResult(chain, returncode, cancelled))
                    return
                try:
                    collection_cpu = time.process_time()
                    collection_started = time.monotonic()
                    self.component_inputs[component] = production_build_inputs.collect(
                        ROOT, self._cargo_target(chain, component), observation, COMPONENT_ARTIFACTS[component])
                    inputs = self.component_inputs[component]
                    self._emit(chain, (f"Collected {component} compiler input evidence: {len(inputs['units'])} units, "
                                       f"{len(inputs['inputs'])} inputs, {time.monotonic() - collection_started:.3f} s, "
                                       f"{time.process_time() - collection_cpu:.3f} CPU-s.\n").encode())
                except (OSError, ValueError, KeyError, TypeError, build_inputs.Ineligible) as error:
                    self._emit(chain, f"{component} was built; input evidence unavailable for shared reuse: {error}\n".encode())
            self._snapshot_variant(chain)
            self.results.put(ChainResult(chain, 0, False))
        except ReleaseBuildCancelled:
            self.results.put(
                ChainResult(chain, 128 + signal.SIGTERM, True)
            )
        except BaseException as error:
            self._emit(
                chain,
                f"Release-build chain failed internally: {error}\n".encode(),
            )
            self.results.put(ChainResult(chain, host_storage.report(error) if host_storage.storage_error(error) else 1, False))

    def _join_workers(self, workers: list[threading.Thread]) -> None:
        # Releasing compilation locks while a daemon worker still copies or
        # probes a snapshot lets a later attempt mutate its live resources.
        # Keep ownership until cleanup actually finishes, with useful output.
        next_report = time.monotonic() + 60
        while any(worker.is_alive() for worker in workers):
            for worker in workers:
                worker.join(0.1)
            if self.stop_requested.is_set():
                with self.state_lock:
                    for process in self.active.values():
                        self._signal_process_group(process, signal.SIGKILL)
            if time.monotonic() >= next_report:
                self._emit("release-builds", b"Waiting for release workers to finish before releasing their caches.\n")
                next_report = time.monotonic() + 60

    def _publish_completed_snapshots(self) -> int:
        try:
            self._publish_snapshots()
        except ReleaseBuildCancelled:
            return 128 + (self.signal_number or signal.SIGTERM)
        except BaseException as error:
            self._emit(
                "release-builds",
                f"Could not publish the validated release executables: {error}\n".encode(),
            )
            return host_storage.report(error) if host_storage.storage_error(error) else 1
        return 0

    def run(self) -> int:
        try:
            self._acquire_release_caches()
        except ReleaseBuildCancelled:
            return 128 + (self.signal_number or signal.SIGTERM)
        except BaseException as error:
            self._emit(
                "release-builds",
                f"Could not acquire the release compilation caches: {error}\n".encode(),
            )
            return host_storage.report(error) if host_storage.storage_error(error) else 1

        workers = [
            threading.Thread(
                target=self._run_chain,
                args=(chain,),
                name=f"{chain}-release-builds",
                daemon=True,
            )
            for chain in CHAIN_ORDER
        ]
        started_workers = []
        try:
            for worker in workers:
                worker.start()
                started_workers.append(worker)
        except RuntimeError:
            self._cancel_active()
            self._join_workers(started_workers)
            try:
                self._cleanup_snapshots()
            finally:
                self._release_release_caches()
            raise

        completed: list[ChainResult] = []
        original_failure: ChainResult | None = None
        try:
            while len(completed) < len(workers):
                if self.signal_number is not None:
                    break
                try:
                    result = self.results.get(timeout=0.05)
                except queue.Empty:
                    continue
                completed.append(result)
                if result.returncode != 0 and not result.cancelled:
                    original_failure = result
                    break

            if self.signal_number is not None or original_failure is not None:
                self._cancel_active()
            self._join_workers(workers)

            while True:
                try:
                    completed.append(self.results.get_nowait())
                except queue.Empty:
                    break
            if self.signal_number is not None:
                return 128 + self.signal_number
            if original_failure is not None:
                self._emit(
                    original_failure.name,
                    (
                        "Release-build chain failed with status "
                        f"{original_failure.returncode}; nothing was published, "
                        "and the release directory keeps what it held before "
                        "this build.\n"
                    ).encode(),
                )
                return original_failure.returncode
            failures = [result for result in completed if result.returncode != 0]
            if failures:
                return failures[0].returncode
            if len(completed) != len(workers):
                self._emit(
                    "release-builds",
                    b"The release-build workers returned incomplete results.\n",
                )
                return 1
            return self._publish_completed_snapshots()
        finally:
            # Unexpected coordinator exceptions obey the same ownership rule
            # as ordinary cancellation: no cache unlock while a worker lives.
            if any(worker.is_alive() for worker in workers):
                self._cancel_active()
                self._join_workers(workers)
            try:
                self._cleanup_snapshots()
            finally:
                self._release_release_caches()


def parse_arguments() -> argparse.Namespace:
    parser = argparse.ArgumentParser(
        description=(
            "build exact SeedDesk production releases, each runtime component in a "
            "Cargo target of its own, and publish them into the release directory"
        )
    )
    parser.add_argument("--production-target-dir", type=Path, required=True)
    parser.add_argument("--production-build-id")
    parser.add_argument(
        "--component", action="append", choices=tuple(COMPONENT_ARTIFACTS), default=[],
        help=(
            "build only this runtime component's executables and publish them beside the other "
            "components'; without it every release executable builds. Without a build identity the "
            "checkout's own is used: HEAD, followed by -dirty when it has uncommitted changes"
        ),
    )
    return parser.parse_args()


def checkout_build_id() -> str:
    """This checkout's build identity, as every other build of it spells it."""

    try:
        head = subprocess.run(
            ["git", "-C", os.fspath(ROOT), "rev-parse", "--verify", "HEAD"],
            check=True, capture_output=True, text=True,
        ).stdout.strip()
        status = subprocess.run(
            ["git", "-C", os.fspath(ROOT), "status", "--porcelain", "--untracked-files=normal"],
            check=True, capture_output=True, text=True,
        ).stdout
    except (OSError, subprocess.CalledProcessError) as error:
        raise ReleaseBuildError(f"the checkout's build identity cannot be read: {error}") from error
    return head + ("-dirty" if status.strip() else "")


@cancellation_boundary(polling=True)
def main() -> int:
    args = parse_arguments()
    try:
        production_target = _normalized_target(
            args.production_target_dir, "production"
        )
        components = tuple(dict.fromkeys(args.component)) or None
        if args.production_build_id is None:
            if components is None:
                raise ReleaseBuildError("a complete release build names its build identity")
            args.production_build_id = checkout_build_id()
        production_build_id = _validate_build_id(
            args.production_build_id, "production"
        )
        attempt_descriptors = _attempt_descriptors()
    except ReleaseBuildError as error:
        print(error, file=sys.stderr)
        return 2

    coordinator = ChainCoordinator(
        production_target,
        production_build_id,
        attempt_descriptors,
        components,
    )

    try:
        with current_cancellation().subscribe(coordinator.note_signal):
            return coordinator.run()
    except BaseException as error:
        if host_storage.storage_error(error):
            return host_storage.report(error)
        raise


if __name__ == "__main__":
    raise SystemExit(command_main(main))
