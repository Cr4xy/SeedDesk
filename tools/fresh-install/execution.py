from contextlib import contextmanager
import datetime
import json
import os
from pathlib import Path
import shutil
import stat
import tempfile

import atomic_file
import private_directories
from lock_context import LockMode, LockPurpose, held_flock, published_holder
import sdscheduler_client as sds

GIB = 1024 ** 3
SCHEMA_VERSION = 1
# A run works on GUEST_DISK. With --desktop-checks-after-footprint it goes on from that disk on two more, and nothing
# writes to GUEST_DISK again. UEFI guests keep their variables beside each disk.
GUEST_DISK = "guest.qcow2"
FOOTPRINT_DISK = "guest-footprint.qcow2"
DESKTOP_CHECKS_DISK = "guest-desktop-checks.qcow2"
FIRMWARE_SUFFIX = ".vars.fd"
WORKING_DISK_FILES = tuple(disk + suffix for disk in (GUEST_DISK, FOOTPRINT_DISK, DESKTOP_CHECKS_DISK)
                           for suffix in ("", FIRMWARE_SUFFIX))


class HostUnavailable(RuntimeError):
    """The host cannot run this diagnostic; not a verdict on its source."""


def disk_usage(paths: dict[str, Path]) -> dict:
    """Measure apparent and allocated bytes of stopped diagnostic images.

    A qcow2 virtual capacity and the admission allowance are neither of these.
    Keep absent files explicit, and never follow a substituted symlink.
    """
    result = {}
    for name, path in paths.items():
        try:
            info = path.lstat()
        except FileNotFoundError:
            result[name] = None
            continue
        if not stat.S_ISREG(info.st_mode):
            raise OSError(f"cannot measure non-regular diagnostic image: {path}")
        result[name] = {"apparent_bytes": info.st_size, "allocated_bytes": info.st_blocks * 512}
    return result


def sds_cache_dir() -> Path | None:
    value = os.environ.get("SDSCHEDULER_CACHE_DIR")
    return Path(value) if value else None


def sds_cache_disk_dir() -> Path | None:
    value = os.environ.get("SDSCHEDULER_CACHE_DISK_DIR")
    return Path(value) if value else None


def sds_cache_working_root(sds_cache_root: Path | None = None) -> Path | None:
    disk_dir = sds_cache_disk_dir()
    if disk_dir is not None:
        return disk_dir / "working"
    cache_root = sds_cache_root if sds_cache_root is not None else sds_cache_dir()
    if cache_root is not None:
        return cache_root / "working"
    return None


def sds_cache_parts(sds_cache_root: Path | None = None) -> list[Path]:
    parts: list[Path] = []
    seen: set[Path] = set()

    def add(candidate: Path) -> None:
        if candidate.is_symlink() or not candidate.is_dir():
            return
        resolved = candidate.resolve()
        if resolved in seen:
            return
        seen.add(resolved)
        parts.append(candidate)

    parts_root_env = os.environ.get("SDSCHEDULER_CACHE_PARTS_DIR")
    if parts_root_env:
        parts_root = Path(parts_root_env)
        if parts_root.is_dir() and not parts_root.is_symlink():
            for entry in sorted(parts_root.iterdir()):
                add(entry)
    disk_dir = sds_cache_disk_dir()
    if disk_dir is not None:
        add(disk_dir)
    cache_root = sds_cache_root if sds_cache_root is not None else sds_cache_dir()
    if cache_root is not None:
        add(cache_root)
    return parts


def sds_cache_working_roots(sds_cache_root: Path | None = None) -> list[Path]:
    return [part / "working" for part in sds_cache_parts(sds_cache_root)]


def find_kept_working_directory(recorded: Path, *, sds_cache_root: Path | None = None) -> Path:
    if recorded.is_symlink() or recorded.is_dir():
        return recorded
    run_name = recorded.name
    if not run_name or run_name in (".", ".."):
        return recorded
    matches: list[Path] = []
    for working_root in sds_cache_working_roots(sds_cache_root):
        candidate = working_root / run_name
        if candidate.is_symlink():
            continue
        if candidate.is_dir():
            matches.append(candidate)
    if len(matches) == 1:
        return matches[0]
    if len(matches) > 1:
        joined = ", ".join(str(path) for path in matches)
        raise ValueError(f"Multiple cache parts contain kept working directory {run_name}: {joined}")
    return recorded


def last_guest_disk(working: Path) -> Path:
    """The kept disk that holds a run's last state: its footprint branch where the run went on from a fork."""
    branch = working / FOOTPRINT_DISK
    return branch if branch.is_symlink() or branch.exists() else working / GUEST_DISK


def require_admission() -> None:
    if not (sds.inside_scheduler_job() or os.environ.get(sds.PLACED_ENV) == "1"):
        raise RuntimeError("--admitted requires a live SDScheduler placement (SEEDDESK_SDSCHEDULER_PLACED=1)")


def artifacts_for(root: Path, command: str, requested: Path | None = None) -> Path:
    if requested is not None:
        # Never combine two attempts or overwrite an earlier report.
        requested.mkdir(parents=True)
        return requested.resolve()
    parent = root / ".artifacts" / "fresh-install"
    parent.mkdir(parents=True, exist_ok=True)
    stamp = datetime.datetime.now().strftime("%Y%m%d-%H%M%S")
    return Path(tempfile.mkdtemp(prefix=f"{stamp}-{command}-", dir=parent))


def disk_preflight(cache: Path, artifacts: Path, command: str, free_gib: int, *, working: Path | None = None) -> list[dict]:
    cache.mkdir(parents=True, exist_ok=True)
    budgets = [(cache, 40 if command == "base" else 1)]
    if working is None or working == artifacts:
        budgets.append((artifacts, 1 if command == "base" else free_gib))
    else:
        budgets.extend([(artifacts, 1), (working, 1 if command == "base" else free_gib)])
    filesystems = {}
    for path, gib in budgets:
        device = path.stat().st_dev
        entry = filesystems.setdefault(device, {"path": str(path), "required_bytes": 0,
                                                "available_bytes": shutil.disk_usage(path).free})
        entry["required_bytes"] += gib * GIB
    measured = list(filesystems.values())
    for entry in measured:
        if entry["available_bytes"] < entry["required_bytes"]:
            raise HostUnavailable(f"{entry['path']} has {entry['available_bytes'] / GIB:.1f} GiB free; "
                               f"fresh-install {command} needs {entry['required_bytes'] / GIB:.0f} GiB. "
                               "Free space or choose a larger cache, artifact or working filesystem.")
    return measured


@contextmanager
def cache_lock(cache: Path, name: str, *, shared: bool = False):
    cache.mkdir(parents=True, exist_ok=True)
    path = cache / (name + ".lock")
    mode = LockMode.SHARED if shared else LockMode.EXCLUSIVE
    purpose = LockPurpose.VM_CACHE_READ if shared else LockPurpose.VM_CACHE_PROVISION
    with path.open("a+b") as file, held_flock(file, mode, purpose=purpose,
            on_wait=lambda: print(f"Waiting for the fresh-install cache lock: {name}", flush=True)), \
            published_holder(path, purpose, mode):
        yield


def report(path: Path, *, mode: str, profile: str, verdict: str, status: int | None,
           started: str, error: str | None = None, **fields) -> None:
    summary = json.loads(path.read_text()) if path.exists() else {}
    summary.update(fields)
    summary.update(schema_version=SCHEMA_VERSION, mode=mode, profile=profile, verdict=verdict,
                   exit_status=status, started_at=started,
                   finished_at=None if verdict == "running" else datetime.datetime.now(datetime.timezone.utc).isoformat(),
                   error=error if error is not None else summary.get("error"))
    summary.setdefault("revision", None)
    summary.setdefault("steps", [])
    atomic_file.write_text(path, json.dumps(summary, indent=2) + "\n")


@contextmanager
def run_lease(directory: Path, *, blocking: bool = True):
    path = directory / ".run.lock"
    with path.open("a+b") as file, held_flock(file, LockMode.EXCLUSIVE,
            purpose=LockPurpose.VM_ARTIFACT_RUN, blocking=blocking) as held:
        if not held:
            yield held
            return
        with published_holder(path, LockPurpose.VM_ARTIFACT_RUN, LockMode.EXCLUSIVE):
            yield held


def working_for(artifacts: Path, requested: Path | None = None, *, keep: bool = False) -> Path:
    if requested is None:
        directory = artifacts
    else:
        private_directories.private_directory(requested)
        directory = requested.resolve()
    atomic_file.write_text(directory / ".attempt.json", json.dumps({
        "schema_version": SCHEMA_VERSION, "summary": str(artifacts / "summary.json"), "keep": keep,
    }) + "\n")
    return directory


def _cleanup_attempt(directory: Path, path: Path, *, keep: bool | None = None) -> None:
    lease = directory / ".run.lock"
    if (directory.is_symlink() or not directory.is_dir() or not lease.is_file() or lease.is_symlink()
            or path.is_symlink() or (keep is None and not path.is_file())):
        return
    with lease.open("r+b") as file, held_flock(file, LockMode.EXCLUSIVE,
            purpose=LockPurpose.VM_ARTIFACT_CLEANUP, blocking=False) as held:
        if not held:
            return
        try:
            summary = json.loads(path.read_text()) if path.is_file() else {}
        except (OSError, ValueError):
            summary = {}
        if not isinstance(summary, dict) or summary.get("schema_version") != SCHEMA_VERSION:
            if keep is None:
                return
            summary = {}
        # Temporary installer boot files never carry evidence or kept disks.
        # They used to be unowned /tmp/seeddesk-fresh-boot-* directories. New
        # attempts put them under this lease, so SIGKILL cannot strand them.
        for boot in directory.glob("seeddesk-fresh-boot-*"):
            if boot.is_dir() and not boot.is_symlink():
                shutil.rmtree(boot)
        if not (summary.get("keep", False) if keep is None else keep):
            for name in WORKING_DISK_FILES:
                disk = directory / name
                if disk.is_file() and not disk.is_symlink():
                    disk.unlink()
        # Reconciliation is diagnostic. A failed report write must not keep
        # tens of GiB of disposable disk alive after its exact lease is free.
        if summary.get("verdict") == "running":
            try:
                report(path, mode=summary["mode"], profile=summary["profile"], verdict="interrupted",
                       status=None, started=summary["started_at"], error="the diagnostic stopped before writing its result")
            except (OSError, KeyError):
                pass


def cleanup_working(parent: Path) -> None:
    """
    Sweep only lease-proven stopped working attempts below parent, never following directory or
    payload symlinks.
    Called after retiring a command tree; the kernel lease also protects callers whose PID namespace
    cannot see the guest.
    """
    if parent.is_symlink() or not parent.is_dir():
        return
    for directory, children, _ in os.walk(parent, followlinks=False):
        directory = Path(directory)
        children[:] = [name for name in children if not (directory / name).is_symlink()]
        receipt = directory / ".attempt.json"
        if not receipt.is_file() or receipt.is_symlink():
            continue
        try:
            value = json.loads(receipt.read_text())
            if (value.get("schema_version") != SCHEMA_VERSION or not isinstance(value.get("summary"), str)
                    or type(value.get("keep")) is not bool):
                continue
            path = Path(value["summary"])
            if not path.is_absolute() or path.name != "summary.json":
                continue
            _cleanup_attempt(directory, path, keep=value["keep"])
        except (OSError, ValueError, AttributeError):
            continue
        # A registered attempt has no nested attempts, only guest scratch.
        children[:] = []


def cleanup_stopped(root: Path) -> None:
    """After the broker reaps its namespace, keep evidence and drop disks."""
    parent = root / ".artifacts" / "fresh-install"
    if not parent.is_symlink() and parent.is_dir():
        for directory in parent.iterdir():
            _cleanup_attempt(directory, directory / "summary.json")
        cleanup_working(parent)
    for working_root in sds_cache_working_roots():
        cleanup_working(working_root)
