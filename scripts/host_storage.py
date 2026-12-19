#!/usr/bin/env python3
"""Declared gate disk headroom and a host-condition outcome, never acceptance.

These are admission estimates, not reservations against other disk writers.
Recheck at expensive boundaries and preserve the same outcome for late ENOSPC.
"""

from __future__ import annotations

import argparse
from dataclasses import dataclass
import errno
import hashlib
import json
import os
from pathlib import Path
import re
import sys
import tempfile
from typing import BinaryIO, Callable, Sequence
from itertools import chain

SCRIPTS_DIRECTORY = Path(__file__).resolve().parent
if os.fspath(SCRIPTS_DIRECTORY) not in sys.path:
    sys.path.insert(0, os.fspath(SCRIPTS_DIRECTORY))

from app_location import application_directory  # noqa: E402

GIB = 1024 ** 3
HOST_UNAVAILABLE_STATUS = 78
HOST_UNUSABLE_PREFIX = "SeedDesk host unusable: "
VM_LAYER_BYTES = 12 * GIB
BOOKKEEPING_BYTES = 4 * GIB
COLD_TARGET_BYTES = 32 * GIB
WARM_TARGET_BYTES = 4 * GIB
# Measured compilations reserve 1.5x last written_bytes plus 2 GiB for dirty pages not yet counted
# in cgroup io.stat at exit.
# Cold/warm defaults apply only to jobs never measured.
MEASURED_WRITE_MARGIN = 1.5
MEASURED_WRITE_SLACK = 2 * GIB
# Proofs, gate logs and retained builds grow by what a gate records, not by
# what each of its running jobs writes: concurrent jobs on one device share
# that one bookkeeping reservation.
BOOKKEEPING_DOMAIN = "bookkeeping"
SCRATCH_BYTES = GIB
# Recognize actual exhaustion, rather than merely a smaller admission margin.
MINIMUM_FREE_BYTES = 256 * 1024 * 1024
# release-builds.py builds each runtime component in its own Cargo target (root is largest);
# release/ only receives published copies.
# Fault binaries are built by checked builds under the same target and copied via
# scripts/runtime_components.py fault, needing no own target.
COMPONENT_COMPILATION_CACHES = (Path("seeddesk-component-targets/root"),)
# Unmeasured publication-growth priors only, never enforced cache caps; measured jobs use total
# observed writes.
# Streaming store publishers independently check real free bytes and inodes throughout publication.
COMPONENT_STORE_BYTES = 2 * GIB
CHECKED_TEST_STORE_BYTES = 3 * GIB
# Cargo links the main binary here first and then copies it up to release/.
LINKED_MAIN_BINARY = re.compile(r"seeddesk-[0-9a-f]{16}")


class HostStorageUnavailable(RuntimeError):
    """The host cannot hold the requested work; the candidate was not judged."""


@dataclass(frozen=True)
class Need:
    purpose: str
    path: Path
    bytes: int
    shared: str | None = None


def allocated_outputs(path: Path | Sequence[Path], *, maximum_entries: int | None = None,
                      stopped: Callable[[], bool] | None = None) -> dict | None:
    """
    Mixed-time allocated-file scan (hard links once, no sparse holes or cross-checkout symlinks;
    call outside worker decision lock).
    Returns None if incomplete or `stopped()` returns true before a directory read; directory sums
    are not simultaneous peak retention.
    """
    from component_store import StoreError, admit_memory
    pending, seen, devices, count = [], set(), {}, 0
    pending_bytes = 0
    queued = 0
    batch_path_bytes = 0

    def path_bytes(item):
        return len(os.fspath(item)) * 4 + 512

    def enqueue(item):
        nonlocal pending_bytes, queued, batch_path_bytes
        size = path_bytes(item)
        # Reserve the next bounded batch before consuming a wide directory;
        # a larger path immediately refreshes that estimate. No prefix of a
        # refused scan is ever returned as a complete observation.
        if queued % 256 == 0 or size > batch_path_bytes:
            batch_path_bytes = max(batch_path_bytes, size)
            admit_memory(sys.getsizeof(seen) * 4 + len(seen) * 112 + pending_bytes + 256 * batch_path_bytes)
        pending.append(item)
        pending_bytes += size
        queued += 1
    try:
        for item in ([path] if isinstance(path, Path) else path):
            enqueue(item)
        while pending:
            item = pending.pop()
            pending_bytes -= path_bytes(item)
            try:
                info = item.lstat()
            except FileNotFoundError:
                continue
            count += 1
            if maximum_entries is not None and count > maximum_entries:
                return None
            if count % 256 == 0:
                admit_memory(sys.getsizeof(seen) * 4 + len(seen) * 112 + pending_bytes)
            key = info.st_dev, info.st_ino
            if key in seen:
                continue
            seen.add(key)
            devices[str(info.st_dev)] = devices.get(str(info.st_dev), 0) + info.st_blocks * 512
            import stat
            if stat.S_ISDIR(info.st_mode):
                if stopped is not None and stopped():
                    return None
                with os.scandir(item) as entries:
                    for entry in entries:
                        if maximum_entries is not None and len(pending) + count >= maximum_entries:
                            return None
                        enqueue(Path(entry.path))
        return {"allocated_bytes": sum(devices.values()), "filesystems": devices, "entries": count}
    except (OSError, StoreError):
        return None


def filesystem_needs(needs: Sequence[Need]) -> dict[int, tuple[Path, int]]:
    """Additional writes, once per purpose and backing filesystem."""
    grouped: dict[int, tuple[Path, dict[str, int]]] = {}
    for need in needs:
        path = existing_path(need.path)
        _, purposes = grouped.setdefault(path.stat().st_dev, (path, {}))
        purposes[need.purpose] = max(purposes.get(need.purpose, 0), need.bytes)
    return {device: (path, sum(purposes.values())) for device, (path, purposes) in grouped.items()}


def _delivery_integer(value, label):
    if isinstance(value, bool) or not isinstance(value, int) or value < 0:
        raise ValueError(f"delivery manifest has no nonnegative integer for {label}")
    return value


def _delivery_sizes(value, label):
    if not isinstance(value, (tuple, list)):
        raise ValueError(f"delivery manifest has no size list for {label}")
    for size in value:
        _delivery_integer(size, label)
    return value


def _manifest_bytes(path, sizes, *, directories=0, record_bytes=0):
    measured = os.statvfs(existing_path(path))
    block = measured.f_frsize or measured.f_bsize
    allocated = 0
    count = 0
    for size in sizes:
        allocated += ((size + block - 1) // block) * block
        count += 1
    # Keep inode/directory and record allocation rounding, including the
    # private record file. This estimates writes, never format validity.
    allocated += (directories + count + 1) * block
    allocated += ((record_bytes + block - 1) // block) * block
    return allocated


def _delivery_needs(root, environment, manifest, delivery_root):
    if not isinstance(manifest, dict):
        raise ValueError("delivery manifest must be a trusted size mapping")
    sizes = _delivery_sizes(manifest.get("bundle_sizes", ()), "bundle_sizes")
    tar_size = _delivery_integer(manifest.get("tar_size", 0), "tar_size")
    directories = _delivery_integer(manifest.get("bundle_directories", 0), "bundle_directories")
    destination = root / ".artifacts" if delivery_root is None else Path(delivery_root)
    if sizes or tar_size:
        amount = _manifest_bytes(destination, chain(sizes, (tar_size,)), directories=directories)
        yield Need("delivered bundle and private capsule", destination, amount + MINIMUM_FREE_BYTES)
    stores = manifest.get("stores", {})
    if not isinstance(stores, dict) or set(stores) - {"components", "checked-tests"}:
        raise ValueError("delivery manifest names an unknown output store")
    base = environment.get("SEEDDESK_COMPONENT_STORE")
    if stores and not base:
        raise ValueError("delivery manifest requires the configured component output store")
    for name, record in stores.items():
        if not isinstance(record, dict):
            raise ValueError("delivery output store needs a size mapping")
        sizes = _delivery_sizes(record.get("output_sizes", ()), "store output_sizes")
        record_bytes = _delivery_integer(record.get("record_bytes", 0), "store record_bytes")
        namespace = Path(base) if name == "components" else Path(base) / "checked-tests"
        leaves = ("entries", "incoming", "retired") if name == "components" else ("entries", "incoming", "retired", "objects")
        paths = [namespace / leaf for leaf in leaves]
        # One complete staged publication per manifest. Alias paths count once
        # per backing device; independent producers' unbounded growth adds.
        key = hashlib.sha256(os.fsencode(namespace.absolute())).hexdigest()
        for path in paths:
            amount = _manifest_bytes(path, sizes, directories=3, record_bytes=record_bytes)
            yield Need("delivered retained outputs " + key, path, amount + MINIMUM_FREE_BYTES)


def pool_needs(root: Path, kind: str, environment: dict[str, str], *, compile_check: bool = False,
               target: Path | None = None, job=None, admission=None,
               written: int | None = None, delivery_manifest: dict | None = None,
               delivery_root: Path | None = None) -> tuple[Need, ...]:
    """
    Upper remaining-write budgets kept until completion (no age decay; format is unreserved);
    measured jobs use `written`, VMs keep estimates.
    Test Job runs SeedDesk's Cargo wrapper under root/target ignoring inherited CARGO_TARGET_DIR
    (which may be a sandbox tmpfs-masked scratch dir), so callers pass `target` when known.
    """
    if kind == "format":
        return ()
    if target is None:
        target = Path(environment.get("CARGO_TARGET_DIR", str(root / "target")))
    if delivery_manifest is not None and not isinstance(delivery_manifest, dict):
        raise ValueError("delivery manifest must be a trusted size mapping")
    needs = [Need("temporary scratch", Path(environment.get("TMPDIR", tempfile.gettempdir())), SCRATCH_BYTES)]
    if kind == "build" or compile_check:
        compiler = compilation_target(root, job, target)
        if written is not None and written >= 0:
            needs.append(Need("compiler outputs", compiler, measured_write_need(written)))
        else:
            needs.append(target_need(compiler, "compiler outputs"))
        # A production component compiles in its own target and publishes
        # executables into the enclosing release tree. Either can be mounted
        # separately. Keep the existing warm output bound for publication.
        if compiler.parent.name == "seeddesk-component-targets":
            needs.append(Need("compiler outputs" if written is not None and written >= 0 else "published compiler outputs",
                              compiler.parent.parent, measured_write_need(written) if written is not None and written >= 0
                              else WARM_TARGET_BYTES))
    elif kind == "vm":
        needs.extend([Need("VM layer", root / "tests/vm/artifacts", VM_LAYER_BYTES),
                      Need("VM cache growth", vm_cache_directory(root), VM_LAYER_BYTES)])
    elif kind == "restore":
        destination = compilation_target(root,job,target)
        destinations = {}
        for path in (destination, root / 'target/test-jobs/rust',
                     *(root/path for path in getattr(admission,'output_paths',()))):
            existing = existing_path(path)
            destinations[existing.stat().st_dev] = existing
        amount = WARM_TARGET_BYTES
        sizes = getattr(admission,"output_sizes",None)
        directories = getattr(admission,"output_directories",0)
        record_bytes = getattr(admission,"record_bytes",0)
        if sizes is None and delivery_manifest is not None:
            sizes = _delivery_sizes(delivery_manifest.get("output_sizes", ()), "output_sizes")
            directories = _delivery_integer(delivery_manifest.get("output_directories", 0), "output_directories")
            record_bytes = _delivery_integer(delivery_manifest.get("record_bytes", 0), "record_bytes")
        if sizes is not None:
            block = max(4096,*(os.statvfs(path).f_frsize for path in destinations.values()))
            # The validated immutable manifest bounds every output written,
            # including allocation rounding, directories and its record.
            amount = (sum(((size+block-1)//block)*block for size in sizes)
                      + (directories+len(sizes)+1)*block
                      + record_bytes + MINIMUM_FREE_BYTES)
        # Charge the complete bounded manifest on each device it may write.
        # This also covers the relocated build record outside its Cargo target.
        needs.extend(Need("restored outputs",path,amount) for path in destinations.values())
    for name in ("SEEDDESK_VALIDATION_GATE_LOCK", "SEEDDESK_GATE_HISTORY_FILE", "SEEDDESK_ARTIFACT_QUARANTINE"):
        if value := environment.get(name):
            needs.append(Need("proofs, gate logs and retained builds", Path(value), BOOKKEEPING_BYTES,
                              shared=BOOKKEEPING_DOMAIN))
    if delivery_manifest is not None:
        needs.extend(_delivery_needs(root, environment, delivery_manifest, delivery_root))
    if kind == "build" and (value := environment.get("SEEDDESK_COMPONENT_STORE")):
        # Per-producer forecasts, not enforced cache caps: measured writes include publication,
        # otherwise fallback priors apply.
        # Streaming publishers still check physical admission and may explicitly refuse or retry.
        base = Path(value)
        measured = measured_write_need(written) if written is not None and written >= 0 else None
        for namespace, fallback, names in ((base, COMPONENT_STORE_BYTES, ("entries", "incoming", "retired")),
                                          (base / "checked-tests", CHECKED_TEST_STORE_BYTES,
                                           ("entries", "incoming", "retired", "objects"))):
            # Truncate to 64 bits (16 hex chars) so each store key stays short: a build's disk parts
            # share one fixed slot in the pool job table with CPU/disk readings.
            key = hashlib.sha256(os.fsencode(namespace.absolute())).hexdigest()[:16]
            estimate = fallback if measured is None else measured
            for name in names:
                # Measured write counters cover all job writes, so same-device aliases share one
                # purpose within a job instead of charging per writable tree.
                # Other producers still add because `shared` is omitted.
                purpose = "output store growth estimate " + key if measured is None else "compiler outputs"
                needs.append(Need(purpose, namespace / name, estimate))
    return tuple(needs)


def compilation_target(root: Path, job, fallback: Path) -> Path:
    """Use the actual checked/app/component target, not the entire target tree."""
    if job is None:
        return fallback
    import shlex
    import checked_test_reuse
    parsed = checked_test_reuse.parse_command(job.command) if checked_test_reuse.is_checked_test_build(job) else None
    if parsed and "--record" in parsed:
        from test_job_rust import request_for_command, RustJobError
        try:
            request = request_for_command(root, job.command)
        except (RustJobError, OSError, ValueError):
            request = None
        if request is not None:
            return request.target
    try:
        arguments = shlex.split(job.command)
        def named_path(option):
            value = arguments[arguments.index(option) + 1]
            if value.startswith("$PWD/"):
                return root / value[5:]
            if "$" not in value:
                return Path(value) if Path(value).is_absolute() else root / value
            return None
        if "--production-target-dir" in arguments and "--component" in arguments:
            component = arguments[arguments.index("--component") + 1]
            production = named_path("--production-target-dir")
            if production is not None and re.fullmatch(r"[a-z][a-z-]*", component):
                return production / "seeddesk-component-targets" / component
        if "scripts/production_check.py" in arguments:
            component = arguments[arguments.index("scripts/production_check.py") + 1]
            if re.fullmatch(r"[a-z][a-z-]*", component):
                import production_check
                return root / production_check.TARGET_DIRECTORY / (production_check.TARGET_PREFIX + component)
        if "--target-dir" in arguments:
            return named_path("--target-dir") or fallback
    except (ValueError, IndexError):
        pass
    return fallback


def existing_path(path: Path) -> Path:
    """Measure the backing filesystem even before an output directory exists."""
    path = path.absolute()
    while not path.exists():
        parent = path.parent
        if parent == path:
            raise OSError(f"cannot locate the filesystem for {path}")
        path = parent
    return path


def vm_cache_directory(root: Path) -> Path:
    """The shared VM cache: where a chat's build sandbox that boots guests shows it, else the checkout's own,
    as SDScheduler jobs, the Merge Manager and the canonical checkout have it."""
    configured = os.environ.get("SEEDDESK_VALIDATION_VM_CACHE")
    return Path(configured) if configured else root / "tests/vm/cache"


def check(needs: list[Need]) -> None:
    # Bind mounts and aliases of one device share one budget. Distinct output
    # purposes on that device add; aliases of the *same* purpose do not.
    filesystems: dict[int, tuple[Path, dict[str, int]]] = {}
    for need in needs:
        path = existing_path(need.path)
        device = path.stat().st_dev
        _, purposes = filesystems.setdefault(device, (path, {}))
        purposes[need.purpose] = max(purposes.get(need.purpose, 0), need.bytes)
    for path, purposes in filesystems.values():
        stats = os.statvfs(path)
        free = stats.f_bavail * stats.f_frsize
        needed = sum(purposes.values())
        if free < needed:
            raise HostStorageUnavailable(
                f"disk space on the filesystem holding {path}: "
                f"{free} bytes free ({free / GIB:.1f} GiB), "
                f"{needed} bytes needed ({needed / GIB:.1f} GiB) for "
                f"{', '.join(purposes)}. Reclaim this worktree's stopped VM inputs "
                "with scripts/host_storage.py clean-vm, or remove its unused build "
                "outputs after its gate stops. Keep diagnostic logs and other chats' "
                "files. Then rerun make check on the same clean commit; jobs that "
                "already passed keep their proofs and do not run again."
            )


def bookkeeping_needs(root: Path) -> list[Need]:
    environment = os.environ
    needs = [Need("temporary scratch", Path(tempfile.gettempdir()), SCRATCH_BYTES)]
    # Each is a real inode/bind mount, not the tmpfs that masks its parent in
    # an isolated gate. The pool inode shares the broker's retained logs and
    # proof store filesystem even when the worktree lives on another disk.
    for name in ("SEEDDESK_VALIDATION_GATE_LOCK", "SEEDDESK_GATE_HISTORY_FILE",
                 "SEEDDESK_ARTIFACT_QUARANTINE"):
        if value := environment.get(name):
            needs.append(Need("proofs, gate logs and retained builds", Path(value), BOOKKEEPING_BYTES))
    if value := environment.get("SEEDDESK_COMPONENT_STORE"):
        needs.append(Need("the runtime component store", Path(value), COMPONENT_STORE_BYTES))
        needs.append(Need("the checked-test builds kept for other checkouts", Path(value), CHECKED_TEST_STORE_BYTES))
    return needs


def completed_release(release: Path) -> bool:
    """Check deps/ (and build/seeddesk/<hash>/out/ in Cargo 1.100+) because the merge manager
    deletes top-level release executables before every gate.
    """
    if (release / "seeddesk").is_file():
        return True
    try:
        with os.scandir(release / "deps") as entries:
            if any(LINKED_MAIN_BINARY.fullmatch(entry.name) and entry.is_file(follow_symlinks=False)
                   for entry in entries):
                return True
    except OSError:
        pass
    try:
        with os.scandir(release / "build" / "seeddesk") as units:
            for unit in units:
                if not re.fullmatch(r"[0-9a-f]{16}", unit.name) or not unit.is_dir(follow_symlinks=False):
                    continue
                linked = Path(unit.path) / "out" / "seeddesk"
                if linked.is_file() and not linked.is_symlink():
                    return True
    except OSError:
        pass
    return False


def measured_write_need(written: int) -> int:
    return int(written * MEASURED_WRITE_MARGIN) + MEASURED_WRITE_SLACK


def measured_written(measured, job_id: str) -> int | None:
    """The bytes `job_id`'s last measured run wrote, from a requester's
    `measured()` table; None where no run measured it."""
    entry = (measured or {}).get(job_id)
    value = entry.get("written_bytes") if isinstance(entry, dict) else None
    return value if type(value) is int and value >= 0 else None


def target_need(path: Path, purpose: str) -> Need:
    # Completed release indicates a warm target (4 GiB); empty/partial targets are charged cold (32
    # GiB).
    # Checks both the target itself (`make build`) and runtime-component sub-targets below it.
    warm = completed_cargo_target(path) or any(completed_release(release) for release in
               (path / "release", *(path / cache / "release" for cache in COMPONENT_COMPILATION_CACHES)))
    return Need(purpose, path, WARM_TARGET_BYTES if warm else COLD_TARGET_BYTES)


def _has_complete_fingerprint_json(directory: str | os.PathLike[str]) -> bool:
    with os.scandir(directory) as files:
        for item in files:
            if not item.name.endswith(".json") or not item.is_file(follow_symlinks=False):
                continue
            with open(item.path, "rb") as stream:
                raw = stream.read(65537)
            try:
                record = json.loads(raw) if len(raw) <= 65536 else None
            except ValueError:
                record = None
            if isinstance(record, dict) and all(key in record for key in ("rustc", "target", "profile")):
                return True
    return False


def completed_cargo_target(path: Path) -> bool:
    """
    Require Cargo's completed JSON fingerprints and real artifacts for the 4 GiB warm allowance.
    A bare directory, partial fingerprints, another target, or a restore proof grant no warmth.
    """
    for profile in ("release", "debug"):
        directory = path / profile
        try:
            complete = False
            with os.scandir(directory / ".fingerprint") as fingerprints:
                for number, fingerprint in enumerate(fingerprints):
                    if number >= 256:
                        break
                    if not fingerprint.is_dir(follow_symlinks=False):
                        continue
                    if _has_complete_fingerprint_json(fingerprint.path):
                        complete = True
                        break
            if complete:
                with os.scandir(directory / "deps") as artifacts:
                    if any(item.is_file(follow_symlinks=False) for item in artifacts):
                        return True
        except OSError:
            pass
        try:
            checked = 0
            with os.scandir(directory / "build") as packages:
                for package in packages:
                    if checked >= 256:
                        break
                    if not package.is_dir(follow_symlinks=False):
                        continue
                    with os.scandir(package.path) as units:
                        for unit in units:
                            if checked >= 256:
                                break
                            if not re.fullmatch(r"[0-9a-f]{16}", unit.name) or not unit.is_dir(follow_symlinks=False):
                                continue
                            checked += 1
                            try:
                                if not _has_complete_fingerprint_json(os.path.join(unit.path, "fingerprint")):
                                    continue
                                with os.scandir(os.path.join(unit.path, "out")) as artifacts:
                                    if any(item.is_file(follow_symlinks=False) for item in artifacts):
                                        return True
                            except OSError:
                                continue
        except OSError:
            pass
    return False


def reservation_parts(needs: Sequence[Need]) -> list[list]:
    grouped = {}
    for need in needs:
        device = str(existing_path(need.path).stat().st_dev)
        key = (device, need.shared or need.purpose)
        prior = grouped.get(key)
        if prior is None or need.bytes > prior[2]:
            grouped[key] = [device, need.shared, need.bytes]
    return list(grouped.values())


def reserved_parts(records) -> dict[str, int]:
    """Coalesce only explicit bounded-capacity domains; legacy budgets add."""
    exclusive, shared = {}, {}
    for record in records:
        parts = record.get("disk_parts") if record.get("disk_version") == 2 else None
        if isinstance(parts, list):
            for part in parts:
                if not isinstance(part, list) or len(part) != 3:
                    continue
                device, domain, amount = part
                if not isinstance(device, str) or type(amount) is not int or amount < 0:
                    continue
                if isinstance(domain, str):
                    shared[(device, domain)] = max(shared.get((device, domain), 0), amount)
                else:
                    exclusive[device] = exclusive.get(device, 0) + amount
        else:
            for device, amount in (record.get("disk") or {}).items():
                if type(amount) is int and amount >= 0:
                    exclusive[device] = exclusive.get(device, 0) + amount
    for (device, _), amount in shared.items():
        exclusive[device] = exclusive.get(device, 0) + amount
    return exclusive


def placement_storage(root: Path, jobs, environment, admissions=None) -> dict:
    """
    Probe bounded content-free storage/admission facts outside pool locks, keeping real backing
    devices and domain sharing.
    Space figures are observations only; execution always re-measures actual admission.
    """
    capacities, requirements = {}, {}
    for job in jobs:
        for restores in (False, True) if job.kind == "build" else (False,):
            kind = "restore" if restores else job.kind
            name = job.id + (":restore" if restores else "")
            needs = pool_needs(root, kind, environment, target=root / "target", job=job,
                               admission=(admissions or {}).get(job.id) if restores else None,
                               compile_check=job.kind == "check" and job.id.startswith(("clippy-","check-production-")))
            requirements[name] = reservation_parts(needs)
            for device, (path, _) in filesystem_needs(needs).items():
                stats = os.statvfs(path)
                capacities[str(device)] = min(capacities.get(str(device), 2**63), stats.f_bavail * stats.f_frsize)
    return {"available":capacities,"jobs":requirements}


def gate_needs(root: Path, scope: str, production: Path) -> list[Need]:
    needs = bookkeeping_needs(root)
    if scope == "apps" or scope.startswith("apps "):
        for identifier in scope.split()[1:]:
            app = application_directory(root, identifier)
            if app.is_dir():
                needs.append(Need(f"application {identifier}", production / "seeddesk-app-targets" / identifier, WARM_TARGET_BYTES))
        return needs
    needs.append(target_need(production, "production build"))
    workers = 2 if scope == "full" else 1
    needs.append(Need(f"{workers} concurrent VM layer(s)", root / "tests/vm/artifacts", workers * VM_LAYER_BYTES))
    needs.append(Need("VM cache growth", vm_cache_directory(root), VM_LAYER_BYTES))
    return needs


def check_vm(root: Path, artifacts: Path) -> None:
    check([*bookkeeping_needs(root), Need("VM overlay, ISO and staged artifacts", artifacts, VM_LAYER_BYTES)])


def storage_error(error: BaseException) -> bool:
    """Inspect an actual failed operation, never arbitrary successful output."""
    seen: set[int] = set()
    while error is not None and id(error) not in seen:
        seen.add(id(error))
        if isinstance(error, HostStorageUnavailable):
            return True
        if isinstance(error, OSError) and error.errno in (errno.ENOSPC, errno.EDQUOT):
            return True
        error = error.__cause__ or error.__context__
    return False


def storage_text(text: str) -> bool:
    """Recognize diagnostics at a failed compiler boundary, never a whole lane."""
    return any(token in text for token in (
        "No space left on device", "Disk quota exceeded", "StorageFull",
        HOST_UNUSABLE_PREFIX,
    ))


def exhausted_filesystem(paths: Sequence[Path]) -> str | None:
    """Measure a failed workload's filesystems without interpreting its output."""
    for path in paths:
        try:
            statistics = os.statvfs(path)
        except OSError:
            continue  # An unavailable measurement is not evidence of exhaustion.
        free = statistics.f_bavail * statistics.f_frsize
        if free < MINIMUM_FREE_BYTES:
            return (f"the filesystem holding {path} has {free} bytes free, "
                    f"below the {MINIMUM_FREE_BYTES} bytes any remaining task needs")
        if statistics.f_files and statistics.f_favail == 0:
            return f"the filesystem holding {path} has no free file entries"
    return None


def reported_failure(line: str) -> str | None:
    """Only the component observing the failed operation may emit HOST_UNUSABLE_PREFIX; quoted test
    errors and raw compiler diagnostics are never aggregate verdicts.
    """
    return line.strip()[:2048] if line.startswith(HOST_UNUSABLE_PREFIX) else None


def failed_log_reason(log: BinaryIO) -> str | None:
    """Read explicit child verdicts without interpreting arbitrary log text."""
    offset = 0
    pending = b""
    skipping = False
    while chunk := os.pread(log.fileno(), 65536, offset):
        offset += len(chunk)
        for fragment in chunk.splitlines(keepends=True):
            if not skipping:
                pending += fragment[:max(0, 2048 - len(pending))]
                if reason := reported_failure(pending.decode("utf-8", errors="replace")):
                    return reason
                skipping = len(pending) >= len(HOST_UNUSABLE_PREFIX)
            if fragment.endswith((b"\n", b"\r")):
                pending = b""
                skipping = False
    return None


def report(reason: object) -> int:
    print(f"{HOST_UNUSABLE_PREFIX}{reason}", file=sys.stderr, flush=True)
    try:
        import job_trace
        job_trace.emit("host_unavailable", reason="reported-by-task")
    except (OSError, ImportError):
        pass  # Reporting disk exhaustion must not require another disk write.
    return HOST_UNAVAILABLE_STATUS


def run_checked(command: list[str], *, environment=None, cwd=None) -> int:
    """
    Preserves inherited authority descriptors while process_scope owns cancellation and descendant
    cleanup.
    Only an explicit host verdict crosses this boundary because commands may run passing ENOSPC test
    fixtures before failing otherwise.
    """
    from process_scope import supervise
    reason = None

    def output(line: str) -> None:
        nonlocal reason
        print(line, end="", flush=True)
        if reported := reported_failure(line):
            reason = reported

    result = supervise(command, environment=environment, cwd=cwd, output=output, merge_stderr=True)
    if result.preceding_error is not None and storage_error(result.preceding_error):
        return report(result.preceding_error)
    if result.exit_code and reason:
        return report(reason)
    return result.exit_code


def clean_vm(root: Path) -> None:
    if not (root / "tests/vm/artifacts").is_dir():
        return
    sys.path.insert(0, str(root / "tests/vm"))
    from vm_acceptance.failure_artifacts import run_vm_artifact_janitor
    run_vm_artifact_janitor()


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("operation", choices=("check", "clean-vm"))
    parser.add_argument("--root", type=Path, default=Path(__file__).resolve().parents[1])
    parser.add_argument("--scope", default="full")
    parser.add_argument("--production", type=Path)
    args = parser.parse_args()
    try:
        if args.operation == "clean-vm":
            clean_vm(args.root)
        else:
            if args.scope != "apps" and not args.scope.startswith("apps "):
                clean_vm(args.root)
            check(gate_needs(args.root, args.scope, args.production or args.root / "target"))
        return 0
    except (HostStorageUnavailable, OSError) as error:
        if isinstance(error, HostStorageUnavailable) or storage_error(error):
            return report(error)
        raise


if __name__ == "__main__":
    raise SystemExit(main())
