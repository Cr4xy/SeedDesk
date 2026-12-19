from __future__ import annotations

from dataclasses import dataclass
from pathlib import Path
from lock_context import acquire_flock
from lock_context import LockMode
from lock_context import LockProvenance
from lock_context import LockPurpose
from lock_context import publish_exclusive_context
from lock_context import release_flock
from .overlay_placement import retire_overlay
from .staging_placement import retire as retire_staging, staged_directory
import hashlib
import os
import shlex
import shutil
import stat
import struct
import sys
from typing import TYPE_CHECKING
import uuid
import zlib

if TYPE_CHECKING:
    from .guest import Guest

from .configuration import (
    ARTIFACTS,
    USES_FAILURE_STORES,
    MAX_RETAINED_PPM_BYTES,
)
from .core import require
from .causal_trace import vm_failure_detail
from .visual import ppm_image
from .vm_config import REQUIRED_VM_APPLICATIONS
import atomic_file


def artifact_store() -> Path:
    output = os.environ.get("SEEDDESK_JOB_OUTPUT_DIRECTORY")
    # SDScheduler binds an isolated per-run vm-artifacts folder onto ARTIFACTS
    # and collects only that folder on failure before removing SDSCHEDULER_WORK_DIR.
    if (
        output
        and os.environ.get("SEEDDESK_VM_RETAIN_FAILURES") == "1"
        and not os.environ.get("SDSCHEDULER_WORK_DIR")
    ):
        directory = Path(output) / "vm-failures"
        directory.mkdir(parents=True, exist_ok=True)
        return directory
    return ARTIFACTS


def retain_dnd_probe_evidence(guest: Guest, directory: str, name: str) -> None:
    quoted_directory = shlex.quote(directory)
    command = (
        f"if test -d {quoted_directory}; then "
        f"find {quoted_directory} -maxdepth 1 -type f "
        "-printf '%f %s bytes\\n' | sort; "
        "for entry in probe.log status source-events pointer-events received; do "
        f"if test -f {quoted_directory}/\"$entry\"; then "
        "printf '\\n== %s ==\\n' \"$entry\"; "
        f"tail -c 32768 {quoted_directory}/\"$entry\"; printf '\\n'; "
        "fi; done; fi"
    )
    destination = guest.work / f"{name}-probe-state.txt"
    try:
        result = guest.ssh(command, check=False)
        contents = result.stdout
        if result.stderr:
            contents += f"\n== ssh stderr ==\n{result.stderr}"
        atomic_file.write_text(destination, contents, encoding="utf-8")
    except Exception as error:
        try:
            atomic_file.write_text(destination,
                f"Could not retain probe evidence: {error}\n", encoding="utf-8"
            )
        except OSError:
            pass

MAX_VM_ARTIFACT_JANITOR_ENTRIES = 4096


@dataclass(frozen=True)
class VmActiveArtifactJanitorResult:
    removed: int
    active: int
    legacy_without_lease: int
    errors: tuple[str, ...]


@dataclass
class VmArtifactRunLease:
    """Kernel liveness authority for one unpublished VM artifact directory."""

    active: Path
    retained: Path
    path: Path
    descriptor: int

    def close(self) -> None:
        descriptor, self.descriptor = self.descriptor, -1
        if descriptor < 0:
            return
        problem: Exception | None = None
        try:
            # Do not explicitly unlock a lease shared with forked helpers:
            # LOCK_UN would release the lock on their shared open-file
            # description too. Closing only this descriptor preserves the
            # lease until the last inherited QEMU or SSH descriptor closes.
            os.close(descriptor)
        except Exception as error:
            problem = error
        if problem is None:
            try:
                _retire_inactive_vm_artifact_lease(self.path, self.active)
            except Exception as error:
                problem = error
        if problem is not None:
            print(
                f"VM artifact run lease cleanup left a harmless janitor record: {problem}",
                file=sys.stderr,
            )


def _owned_real_vm_artifact_store() -> os.stat_result | None:
    try:
        metadata = artifact_store().stat(follow_symlinks=False)
    except FileNotFoundError:
        return None
    if not stat.S_ISDIR(metadata.st_mode) or metadata.st_uid != os.geteuid():
        raise RuntimeError(
            f"VM artifact store {artifact_store()} is not a real directory owned by this user"
        )
    return metadata


def _require_same_vm_artifact_store(expected: os.stat_result) -> None:
    current = _owned_real_vm_artifact_store()
    if current is None or (current.st_dev, current.st_ino) != (
        expected.st_dev,
        expected.st_ino,
    ):
        raise RuntimeError(f"VM artifact store {artifact_store()} changed during cleanup")


def _open_vm_artifact_lease(path: Path, *, create: bool) -> int:
    flags = os.O_RDWR | os.O_CLOEXEC
    if hasattr(os, "O_NOFOLLOW"):
        flags |= os.O_NOFOLLOW
    if create:
        flags |= os.O_CREAT | os.O_EXCL
    descriptor = os.open(path, flags, 0o600)
    try:
        metadata = os.fstat(descriptor)
        if not stat.S_ISREG(metadata.st_mode) or metadata.st_uid != os.geteuid():
            raise RuntimeError(
                f"VM artifact run lease {path} is not a regular file owned by this user"
            )
        if create:
            os.fchmod(descriptor, 0o600)
        return descriptor
    except BaseException:
        os.close(descriptor)
        raise


def _unlink_exact_vm_artifact_lease(path: Path, descriptor: int) -> None:
    opened = os.fstat(descriptor)
    try:
        named = path.stat(follow_symlinks=False)
    except FileNotFoundError:
        return
    if (
        not stat.S_ISREG(named.st_mode)
        or named.st_uid != os.geteuid()
        or (named.st_dev, named.st_ino) != (opened.st_dev, opened.st_ino)
    ):
        raise RuntimeError(f"VM artifact run lease {path} changed while held")
    path.unlink()


def new_vm_artifact_directory(mode: str) -> VmArtifactRunLease:
    """Create one unpublished attempt only after publishing its live lease."""

    if mode not in REQUIRED_VM_APPLICATIONS:
        raise ValueError(f"unknown VM artifact mode {mode!r}")
    store_metadata = _owned_real_vm_artifact_store()
    if store_metadata is None:
        raise RuntimeError(f"VM artifact store {artifact_store()} does not exist")
    for _attempt in range(16):
        token = str(uuid.uuid4())
        retained = artifact_store() / f"{mode}-{token}"
        active = artifact_store() / f".{retained.name}.active"
        lease_path = artifact_store() / f".{retained.name}.lease"
        try:
            descriptor = _open_vm_artifact_lease(lease_path, create=True)
        except FileExistsError:
            continue
        try:
            if not acquire_flock(
                descriptor,
                LockMode.EXCLUSIVE,
                blocking=True,
                purpose=LockPurpose.VM_ARTIFACT_RUN,
            ):
                raise RuntimeError("blocking VM artifact run lease reported contention")
            publish_exclusive_context(
                descriptor,
                LockPurpose.VM_ARTIFACT_RUN,
                provenance=LockProvenance.FORK_INHERITED_PROCESS_TREE_ORIGIN,
            )
            _require_same_vm_artifact_store(store_metadata)
            active.mkdir()
        except BaseException:
            try:
                _unlink_exact_vm_artifact_lease(lease_path, descriptor)
            finally:
                # No helper has inherited a lease that was never returned,
                # so unlock it rather than leave it to a close.
                _release_and_close(descriptor)
            raise
        return VmArtifactRunLease(active, retained, lease_path, descriptor)
    raise RuntimeError("could not allocate a unique VM artifact run lease")


def _vm_active_artifact_identity(path: Path) -> tuple[str, str] | None:
    name = path.name
    if not name.startswith(".") or not name.endswith(".active"):
        return None
    candidate = name[1 : -len(".active")]
    for mode in REQUIRED_VM_APPLICATIONS:
        prefix = f"{mode}-"
        if not candidate.startswith(prefix):
            continue
        token = candidate[len(prefix) :]
        try:
            parsed = uuid.UUID(token)
        except ValueError:
            return None
        return (mode, token) if str(parsed) == token else None
    return None


def _vm_artifact_lease_identity(path: Path) -> tuple[str, str] | None:
    name = path.name
    if not name.startswith(".") or not name.endswith(".lease"):
        return None
    candidate = name[1 : -len(".lease")]
    for mode in REQUIRED_VM_APPLICATIONS:
        prefix = f"{mode}-"
        if not candidate.startswith(prefix):
            continue
        token = candidate[len(prefix) :]
        try:
            parsed = uuid.UUID(token)
        except ValueError:
            return None
        return (mode, token) if str(parsed) == token else None
    return None


def _release_and_close(descriptor: int) -> None:
    """Unlock before closing non-inherited cleanup claims or unreturned leases: a concurrent
    fork-to-exec child holds a copy of the fd and would keep the flock held until exec. Inherited
    run leases end by close alone via VmArtifactRunLease.
    """

    try:
        release_flock(descriptor)
    finally:
        os.close(descriptor)


def _retire_inactive_vm_artifact_lease(lease_path: Path, active: Path) -> bool:
    """Remove one unlocked lease only while its unpublished directory is absent."""

    store_metadata = _owned_real_vm_artifact_store()
    if store_metadata is None:
        return False
    try:
        active_metadata = active.stat(follow_symlinks=False)
    except FileNotFoundError:
        active_metadata = None
    if active_metadata is not None:
        return False
    try:
        descriptor = _open_vm_artifact_lease(lease_path, create=False)
    except FileNotFoundError:
        return False
    try:
        if not acquire_flock(
            descriptor,
            LockMode.EXCLUSIVE,
            blocking=False,
            purpose=LockPurpose.VM_ARTIFACT_CLEANUP,
        ):
            return False
        publish_exclusive_context(descriptor, LockPurpose.VM_ARTIFACT_CLEANUP)
        try:
            active.stat(follow_symlinks=False)
        except FileNotFoundError:
            _require_same_vm_artifact_store(store_metadata)
            _unlink_exact_vm_artifact_lease(lease_path, descriptor)
            return True
        return False
    finally:
        _release_and_close(descriptor)


def prune_orphaned_vm_active_artifacts() -> VmActiveArtifactJanitorResult:
    """Remove only active directories whose exact kernel lease is claimable."""

    store_metadata = _owned_real_vm_artifact_store()
    if store_metadata is None:
        return VmActiveArtifactJanitorResult(0, 0, 0, ())
    entries: list[Path] = []
    try:
        for entry in artifact_store().iterdir():
            entries.append(entry)
            if len(entries) > MAX_VM_ARTIFACT_JANITOR_ENTRIES:
                raise RuntimeError(
                    "VM artifact directory exceeds its bounded janitor entry limit"
                )
    except FileNotFoundError:
        return VmActiveArtifactJanitorResult(0, 0, 0, ())

    removed = 0
    active_count = 0
    legacy_without_lease = 0
    errors: list[str] = []
    for entry in entries:
        identity = _vm_active_artifact_identity(entry)
        if identity is None:
            continue
        try:
            initial = entry.stat(follow_symlinks=False)
            if not stat.S_ISDIR(initial.st_mode) or initial.st_uid != os.geteuid():
                raise RuntimeError(
                    "matching active artifact path is not an owned real directory"
                )
            mode, token = identity
            lease_path = artifact_store() / f".{mode}-{token}.lease"
            try:
                descriptor = _open_vm_artifact_lease(lease_path, create=False)
            except FileNotFoundError:
                # A runner from before per-run leases may still be alive. No
                # PID or age observation can prove otherwise, so preserve it.
                legacy_without_lease += 1
                continue
            try:
                if not acquire_flock(
                    descriptor,
                    LockMode.EXCLUSIVE,
                    blocking=False,
                    purpose=LockPurpose.VM_ARTIFACT_CLEANUP,
                ):
                    active_count += 1
                    continue
                try:
                    publish_exclusive_context(descriptor, LockPurpose.VM_ARTIFACT_CLEANUP)
                except OSError:
                    pass  # Kernel ownership is enough, even when the disk is full.
                opened = os.fstat(descriptor)
                try:
                    named_lease = lease_path.stat(follow_symlinks=False)
                except FileNotFoundError:
                    continue
                if (
                    not stat.S_ISREG(named_lease.st_mode)
                    or named_lease.st_uid != os.geteuid()
                    or (named_lease.st_dev, named_lease.st_ino)
                    != (opened.st_dev, opened.st_ino)
                ):
                    raise RuntimeError("VM artifact run lease changed before cleanup")
                try:
                    current = entry.stat(follow_symlinks=False)
                except FileNotFoundError:
                    _unlink_exact_vm_artifact_lease(lease_path, descriptor)
                    continue
                if (
                    not stat.S_ISDIR(current.st_mode)
                    or current.st_uid != os.geteuid()
                    or (current.st_dev, current.st_ino)
                    != (initial.st_dev, initial.st_ino)
                ):
                    raise RuntimeError(
                        "active artifact directory changed before cleanup"
                    )
                _require_same_vm_artifact_store(store_metadata)
                # The exact unlocked lease proves every inherited guest/helper
                # released this run. Keep its small evidence, including runs
                # killed before a causal trace could be created.
                retire_bulky_vm_run_inputs(entry)
                retained = artifact_store() / f"{mode}-{token}"
                entry.rename(retained)
                try:
                    atomic_file.write_text(retained / "failure-summary.txt",
                        "The runner exited before reporting an outcome. This is unfinished evidence, not a passing run.\n",
                        encoding="utf-8",
                    )
                except OSError:
                    pass
                prune_vm_failure_artifacts(mode, retained)
                removed += 1
                _unlink_exact_vm_artifact_lease(lease_path, descriptor)
            finally:
                _release_and_close(descriptor)
        except Exception as error:
            errors.append(f"could not inspect {entry.name}: {error}")
    # A normal run removes or publishes its active directory before closing
    # the lease. If a forked helper outlives that close, its inherited lock
    # keeps the small lease record until a later janitor can prove it free.
    for entry in entries:
        identity = _vm_artifact_lease_identity(entry)
        if identity is None:
            continue
        mode, token = identity
        active = artifact_store() / f".{mode}-{token}.active"
        try:
            _retire_inactive_vm_artifact_lease(entry, active)
        except Exception as error:
            errors.append(f"could not inspect {entry.name}: {error}")
    return VmActiveArtifactJanitorResult(
        removed,
        active_count,
        legacy_without_lease,
        tuple(errors),
    )


def run_vm_artifact_janitor() -> None:
    """Run best-effort disposable-artifact maintenance without changing a verdict."""

    try:
        janitor = prune_orphaned_vm_active_artifacts()
        if janitor.removed:
            print(
                f"VM artifact janitor retired {janitor.removed} abandoned active run(s).",
                flush=True,
            )
        if janitor.legacy_without_lease:
            print(
                "VM artifact janitor preserved "
                f"{janitor.legacy_without_lease} pre-lease active run(s) because "
                "their liveness cannot be proved automatically.",
                file=sys.stderr,
            )
        for error in janitor.errors:
            print(f"VM artifact janitor skipped cleanup: {error}", file=sys.stderr)
    except Exception as error:
        print(f"VM artifact janitor skipped cleanup: {error}", file=sys.stderr)


def _png_chunk(kind: bytes, payload: bytes) -> bytes:
    checksum = zlib.crc32(kind)
    checksum = zlib.crc32(payload, checksum) & 0xFFFF_FFFF
    return (
        struct.pack(">I", len(payload))
        + kind
        + payload
        + struct.pack(">I", checksum)
    )


def _ppm_png_bytes(path: Path) -> bytes:
    metadata = path.stat(follow_symlinks=False)
    require(
        stat.S_ISREG(metadata.st_mode)
        and metadata.st_uid == os.geteuid()
        and metadata.st_size <= MAX_RETAINED_PPM_BYTES,
        f"retained VM frame {path} is not a bounded regular file owned by this user",
        "inspect the failure-artifact directory before removing the unsafe entry",
        f"stat {shlex.quote(os.fspath(path))}",
    )
    width, height, pixels = ppm_image(path)
    require(
        width > 0
        and height > 0
        and len(pixels) == width * height * 3,
        f"retained VM frame {path} has an invalid PPM payload",
        "inspect the QEMU screendump retained with this failure",
        f"file {shlex.quote(os.fspath(path))}",
    )
    row_bytes = width * 3
    scanlines = bytearray((row_bytes + 1) * height)
    for row in range(height):
        output = row * (row_bytes + 1)
        source = row * row_bytes
        scanlines[output + 1 : output + 1 + row_bytes] = pixels[
            source : source + row_bytes
        ]
    header = struct.pack(">IIBBBBB", width, height, 8, 2, 0, 0, 0)
    return (
        b"\x89PNG\r\n\x1a\n"
        + _png_chunk(b"IHDR", header)
        + _png_chunk(b"IDAT", zlib.compress(scanlines, level=1))
        + _png_chunk(b"IEND", b"")
    )


def compact_vm_failure_frames(work: Path) -> tuple[dict[Path, Path], list[str]]:

    replacements: dict[Path, Path] = {}
    errors: list[str] = []
    for source in sorted(work.rglob("*.ppm")):
        relative = source.relative_to(work)
        target = source.with_suffix(".png")
        partial = source.with_name(f".{source.name}.{uuid.uuid4().hex}.png-partial")
        try:
            require(
                not os.path.lexists(target),
                f"retained VM frame target {target} already exists",
                "inspect both retained frames before choosing which one to keep",
                f"ls -l {shlex.quote(os.fspath(source))} {shlex.quote(os.fspath(target))}",
            )
            encoded = _ppm_png_bytes(source)
            with partial.open("xb") as output:
                output.write(encoded)
                output.flush()
                os.fsync(output.fileno())
            partial.chmod(source.stat(follow_symlinks=False).st_mode & 0o777)
            partial.replace(target)
            source.unlink()
            replacements[relative] = target.relative_to(work)
        except Exception as error:
            partial.unlink(missing_ok=True)
            errors.append(f"could not compact {relative}: {error}")
    return replacements, errors


# The artifact medium is one flat directory of host binaries and helper
# scripts. Bound its inventory the way the janitor bounds its own scan, so a
# directory that is not the expected shape fails instead of hashing forever.
MAX_ARTIFACT_MEDIUM_ENTRIES = 512

RETIRED_RUN_INPUTS_NAME = "retired-run-inputs.txt"


def artifact_medium_inventory(source: Path) -> list[str]:

    lines: list[str] = []
    for entry in sorted(source.iterdir()):
        if len(lines) >= MAX_ARTIFACT_MEDIUM_ENTRIES:
            raise RuntimeError(
                "the VM artifact medium exceeds its bounded inventory entry limit"
            )
        metadata = entry.stat(follow_symlinks=False)
        require(
            stat.S_ISREG(metadata.st_mode) and metadata.st_uid == os.geteuid(),
            f"VM artifact medium entry {entry} is not a regular file owned by this user",
            "inspect the failure-artifact directory before removing the unsafe entry",
            f"ls -l {shlex.quote(os.fspath(entry))}",
        )
        with entry.open("rb") as stream:
            digest = hashlib.file_digest(stream, "sha256").hexdigest()
        lines.append(f"{digest}  {metadata.st_size}  {entry.name}")
    return lines


def retire_bulky_vm_run_inputs(work: Path) -> bool:
    """Retire disposable inputs independently after guest reap even on a full disk (a killed ISO
    build may leave only source or a partial ISO). Best-effort notes and hashes must never make
    space reclamation depend on a successful write.
    """
    removed = []
    inventory = []
    in_ram = retire_overlay(work)
    if in_ram is not None:
        removed.append(in_ram)
    # A run staged beside its runtime records where (`staging_placement`).
    # Whatever happens to that, the rest of the run's inputs are retired.
    try:
        beside_runtime = staged_directory(work)
        if beside_runtime is not None:
            try:
                inventory = artifact_medium_inventory(beside_runtime)
            except OSError:
                inventory = []
            if retire_staging(work) is not None:
                removed.append(f"artifact-source beside the runtime ({beside_runtime})")
    except (OSError, RuntimeError):
        pass
    # checkpoint-base.qcow2 and its partial are what a run of an earlier
    # harness left beside its overlay, when a copy of the guest was kept after
    # every case; a stopped run of that age is reclaimed like any other.
    for name, directory in (("guest.qcow2", False), ("artifacts.iso", False),
                            ("checkpoint-base.qcow2", False), (".checkpoint-base.partial", False),
                            ("artifact-source", True)):
        path = work / name
        try:
            metadata = path.stat(follow_symlinks=False)
        except FileNotFoundError:
            continue
        require(
            metadata.st_uid == os.geteuid()
            and (stat.S_ISDIR(metadata.st_mode) if directory else stat.S_ISREG(metadata.st_mode)),
            f"the disposable VM input {path} has an unsafe shape",
            "inspect this run's artifact directory before removing the entry",
            f"ls -ld {shlex.quote(os.fspath(path))}",
        )
        if directory:
            try:
                inventory = artifact_medium_inventory(path)
            except OSError:
                inventory = []
            shutil.rmtree(path)
        else:
            path.unlink()
        removed.append(name if directory else f"{name} ({metadata.st_size} bytes)")
    if not removed:
        return False
    try:
        atomic_file.write_text(work / RETIRED_RUN_INPUTS_NAME,
            "Removed disposable VM run inputs: " + ", ".join(removed) + ".\n"
            "Fresh overlays use a private seeddesk-vm-cache-session lease that expires with the run. "
            "Diagnostic logs and frames remain. "
            "artifacts.iso and artifact-source are rebuilt for every guest.\n"
            "Reproduce with make test-vm VM_MODE=<mode> VM_CASE=<case>.\n"
            + "".join(f"{line}\n" for line in inventory), encoding="utf-8",
        )
    except OSError:
        pass
    return True


def _vm_failure_directory_mode(path: Path) -> str | None:
    try:
        metadata = path.stat(follow_symlinks=False)
    except FileNotFoundError:
        return None
    if not stat.S_ISDIR(metadata.st_mode) or metadata.st_uid != os.geteuid():
        return None
    for mode in REQUIRED_VM_APPLICATIONS:
        prefix = f"{mode}-"
        if not path.name.startswith(prefix):
            continue
        try:
            parsed = uuid.UUID(path.name[len(prefix) :])
        except ValueError:
            return None
        return mode if str(parsed) == path.name[len(prefix) :] else None
    return None


RETAINED_FAILURES_PER_MODE = 8


def prune_vm_failure_artifacts(mode: str, keep: Path | None) -> int:
    """Keep the most recent eight failures; success never erases a failure."""

    if os.environ.get("SEEDDESK_VM_RETAIN_FAILURES") == "1" or artifact_store() != ARTIFACTS:
        return 0
    removed = 0
    entries = [entry for entry in artifact_store().iterdir()
               if _vm_failure_directory_mode(entry) == mode]
    entries.sort(key=lambda entry: (entry.stat().st_mtime_ns, entry.name), reverse=True)
    retained = set(entries[:RETAINED_FAILURES_PER_MODE])
    if keep is not None:
        retained.add(keep)
    for entry in entries:
        if entry in retained:
            continue
        shutil.rmtree(entry)
        removed += 1
    return removed


def _record_vm_artifact_janitor_errors(work: Path, errors: list[str]) -> None:
    if not errors:
        return
    path = work / "artifact-janitor-errors.txt"
    with path.open("a", encoding="utf-8") as output:
        for error in errors:
            output.write(f"{error}\n")


def publish_vm_failure_artifacts(
    mode: str, active: Path, retained: Path
) -> tuple[Path, dict[str, str]]:
    """Publish one stopped failure, then retire only older published failures."""

    errors: list[str] = []
    try:
        retire_bulky_vm_run_inputs(active)
    except Exception as error:
        errors.append(f"could not retire the rebuilt run inputs: {error}")
    replacements, compaction_errors = compact_vm_failure_frames(active)
    errors.extend(compaction_errors)
    published = active
    try:
        active.rename(retained)
        published = retained
    except Exception as error:
        errors.append(f"could not publish the completed artifact directory: {error}")

    rewritten = {
        os.fspath(active / source): os.fspath(published / target)
        for source, target in replacements.items()
    }
    rewritten[os.fspath(active)] = os.fspath(published)
    if published == retained:
        try:
            prune_vm_failure_artifacts(mode, retained)
        except Exception as error:
            errors.append(f"could not retire superseded failure artifacts: {error}")
    try:
        _record_vm_artifact_janitor_errors(published, errors)
    except Exception:
        pass
    return published, rewritten


def keep_run_records(published: Path, records: tuple[Path, ...]) -> None:
    """Failed runs in a private clone carry their timing and margin records from the clone's
    .artifacts/ into published; passed runs have no published directory and their records leave with
    the clone.
    """
    if not USES_FAILURE_STORES or not published.is_dir():
        return
    for record in records:
        if record.is_dir():
            shutil.copytree(record, published / "run-records" / record.parent.name, dirs_exist_ok=True)


def rewritten_vm_failure(error: Exception, replacements: dict[str, str]) -> str:
    text = vm_failure_detail(error, include_type=False).removesuffix("\n")
    for source in sorted(replacements, key=len, reverse=True):
        text = text.replace(source, replacements[source])
    return text
