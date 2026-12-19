from __future__ import annotations

from dataclasses import dataclass
from pathlib import Path
import ctypes
import errno
import hashlib
import json
import os
import shlex
import shutil
import signal
import stat
import subprocess
import tempfile
import threading
import time

import host_repair
import host_requirements

from .guest_recipes import selected_guest_recipe

from .configuration import (
    BACKGROUND_WORK_ALLOWED_CPUS_ENV,
    BACKGROUND_WORK_CONTROL_GROUP,
    BACKGROUND_WORK_CPU_IDLE_ENV,
    BACKGROUND_WORK_MINIMUM_NICE_ENV,
    CACHE,
    ROOT,
)

_ACTIVE_VM_ARTIFACT_RUN = threading.local()


def _active_vm_artifact_pass_fds() -> tuple[int, ...]:
    descriptor = getattr(_ACTIVE_VM_ARTIFACT_RUN, "descriptor", None)
    return () if descriptor is None else (descriptor,)


def run(command: list[str], *, check: bool = True, capture: bool = False, timeout: int | None = None) -> subprocess.CompletedProcess[str]:
    completed = subprocess.run(
        command,
        check=False,
        text=True,
        capture_output=capture,
        timeout=timeout,
        pass_fds=_active_vm_artifact_pass_fds(),
    )
    if check and completed.returncode != 0:
        raise RuntimeError(
            f"command failed with exit status {completed.returncode}: {command!r}\n"
            f"stdout:\n{completed.stdout or ''}\nstderr:\n{completed.stderr or ''}"
        )
    return completed


def create_private_file(path: Path) -> None:
    """Create path empty with 0600 so qemu-img preserves the mode instead of creating 0644,
    preventing other accounts from reading guest SSH host private keys even half-built.
    """
    os.close(os.open(path, os.O_WRONLY | os.O_CREAT | os.O_EXCL | os.O_NOFOLLOW | os.O_CLOEXEC, 0o600))


def detached_guest_process(arguments: list[str], log_path: str) -> str:
    """Detach a guest command and redirect all three stdio descriptors; setsid -f grandchildren
    still inherit SSH fds otherwise, hanging SSH until harness timeout.
    """
    if not arguments:
        raise ValueError("a detached guest process needs a program")
    return (
        f"setsid -f {shlex.join(arguments)} </dev/null "
        f">{shlex.quote(log_path)} 2>&1"  # atomic-write: exempt the detached process's own captured output, a live log
    )


def require(condition: bool, missing: str, repair: str, verify: str) -> None:
    if not condition:
        raise RuntimeError(f"{missing}. Repair: {repair}. Verify: {verify}")


def require_background_work_process_priority(pid: int) -> None:

    declared = os.environ.get(BACKGROUND_WORK_MINIMUM_NICE_ENV)
    if declared is None:
        return
    try:
        minimum = int(declared)
    except ValueError:
        minimum = -1
    require(
        0 <= minimum <= 19,
        "Mutator work declared an invalid host scheduling priority",
        "preserve the Mutator worker's validated nice-value declaration",
        f"echo ${BACKGROUND_WORK_MINIMUM_NICE_ENV}",
    )
    actual = os.getpriority(os.PRIO_PROCESS, pid)
    require(
        actual >= minimum,
        f"the authoritative VM host process ran at nice value {actual}, below its required background value {minimum}",
        "preserve the Mutator authoritative-gate priority when launching QEMU",
        f"ps -o ni= -p {pid}",
    )

    declared_idle = os.environ.get(BACKGROUND_WORK_CPU_IDLE_ENV)
    declared_cpus = os.environ.get(BACKGROUND_WORK_ALLOWED_CPUS_ENV)
    if declared_idle is None and declared_cpus is None:
        return
    require(
        declared_idle == "1" and bool(declared_cpus),
        "Mutator work declared an incomplete host CPU policy",
        "preserve both the Mutator worker's idle-class and allowed-CPU declarations",
        f"echo ${BACKGROUND_WORK_CPU_IDLE_ENV} ${BACKGROUND_WORK_ALLOWED_CPUS_ENV}",
    )
    try:
        # Parse to validate syntax only without comparing against live CPUs: desktop core grants
        # dynamically take and return CPUs from the background cgroup during a gate, so cgroup
        # membership suffices.
        parse_cpu_list(declared_cpus)
        actual_idle = int(
            (BACKGROUND_WORK_CONTROL_GROUP / "cpu.idle").read_text().strip()
        )
        parse_cpu_list(
            (
                BACKGROUND_WORK_CONTROL_GROUP / "cpuset.cpus.effective"
            ).read_text()
        )
        maximum = (
            BACKGROUND_WORK_CONTROL_GROUP / "cpu.max"
        ).read_text().strip()
        # Inspect cgroup.procs (plus child cgroups for worker/per-test cgroups) over
        # /proc/<pid>/cgroup: bwrap cgroupns makes enrolled processes show 0::/, whereas
        # cgroup.procs is absolute and pidns-translated.
        # Ignore ENOENT (pre-lookup) and ENODEV (open-to-read race) only on vanished child cgroups
        # since the kernel only removes empty cgroups; standing dirs must still fail.
        enrolled = set(
            (BACKGROUND_WORK_CONTROL_GROUP / "cgroup.procs").read_text().split()
        )
        for roll in BACKGROUND_WORK_CONTROL_GROUP.rglob("cgroup.procs"):
            try:
                enrolled.update(roll.read_text().split())
            except OSError as error:
                if error.errno not in (errno.ENOENT, errno.ENODEV) or roll.parent.exists():
                    raise
    except (OSError, ValueError) as error:
        raise RuntimeError(
            "the Mutator worker's aggregate CPU controls could not be read"
        ) from error
    require(
        actual_idle == 1
        and maximum.partition(" ")[0] == "max"
        and str(pid) in enrolled,
        "a Mutator VM host process escaped its shared idle-class CPU partition",
        "enter the broker-owned background group before launching the worker sandbox and preserve its CPU policy for QEMU",
        f"cat {BACKGROUND_WORK_CONTROL_GROUP}/cpu.{{idle,max}} "
        f"{BACKGROUND_WORK_CONTROL_GROUP}/cpuset.cpus.effective; "
        f"grep -rFx --include=cgroup.procs {pid} {BACKGROUND_WORK_CONTROL_GROUP}",
    )


def parse_cpu_list(document: str) -> set[int]:

    cpus: set[int] = set()
    for component in document.strip().split(","):
        if not component:
            raise ValueError("empty CPU-list component")
        bounds = component.split("-")
        if len(bounds) == 1:
            first = last = int(bounds[0])
        elif len(bounds) == 2:
            first, last = (int(bound) for bound in bounds)
        else:
            raise ValueError("invalid CPU-list range")
        if first < 0 or last < first:
            raise ValueError("invalid CPU-list bounds")
        cpus.update(range(first, last + 1))
    if not cpus:
        raise ValueError("empty CPU list")
    return cpus


def sha256_file(path: Path) -> str:
    hasher = hashlib.sha256()
    with path.open("rb") as source:
        for chunk in iter(lambda: source.read(1024 * 1024), b""):
            hasher.update(chunk)
    return hasher.hexdigest()


@dataclass(frozen=True)
class FileIdentity:

    device: int
    inode: int
    mode: int
    links: int
    uid: int
    gid: int
    size: int
    modified_ns: int
    changed_ns: int

    @classmethod
    def from_stat(cls, metadata: os.stat_result) -> FileIdentity:
        return cls(
            device=metadata.st_dev,
            inode=metadata.st_ino,
            mode=metadata.st_mode,
            links=metadata.st_nlink,
            uid=metadata.st_uid,
            gid=metadata.st_gid,
            size=metadata.st_size,
            modified_ns=metadata.st_mtime_ns,
            changed_ns=metadata.st_ctime_ns,
        )

    def as_record(self) -> dict[str, object]:
        return {
            "device": self.device,
            "inode": self.inode,
            "mode": stat.filemode(self.mode),
            "links": self.links,
            "uid": self.uid,
            "gid": self.gid,
            "size": self.size,
            "modified": _utc_nanoseconds(self.modified_ns),
            "changed": _utc_nanoseconds(self.changed_ns),
        }


def _utc_nanoseconds(value: int) -> str:
    seconds, nanoseconds = divmod(value, 1_000_000_000)
    return time.strftime("%Y-%m-%dT%H:%M:%S", time.gmtime(seconds)) + f".{nanoseconds:09d}Z"


#: The identity fields a reader can change without changing a sealed file's
#: bytes: `utime` moves both times, and a hard link moves the link count and
#: the status-change time. The cache janitor's recency mark is the first.
METADATA_ONLY_FIELDS = frozenset({"links", "modified_ns", "changed_ns"})


def identity_differences(
    before: FileIdentity, after: FileIdentity
) -> list[tuple[str, str]]:

    described = {
        "device": ("device", str),
        "inode": ("inode", str),
        "mode": ("mode", stat.filemode),
        "links": ("link count", str),
        "uid": ("owner", str),
        "gid": ("group", str),
        "size": ("size in bytes", str),
        "modified_ns": ("modification time", _utc_nanoseconds),
        "changed_ns": ("status-change time", _utc_nanoseconds),
    }
    differences = []
    for field, (label, render) in described.items():
        old, new = getattr(before, field), getattr(after, field)
        if old != new:
            differences.append((field, f"{label} {render(old)} became {render(new)}"))
    return differences


class CacheFileChanged(RuntimeError):
    """Raised when a validated cache file changes; retry_expected is True only for metadata-only
    changes (sealed bytes intact) and False if size, mode, or owner changed (file rewritten).
    """

    def __init__(
        self,
        message: str,
        *,
        path: Path,
        description: str,
        expected: FileIdentity,
        descriptor: FileIdentity | None,
        named: FileIdentity | None,
        retry_expected: bool,
    ):
        super().__init__(message)
        self.path = path
        self.description = description
        self.expected = expected
        self.descriptor = descriptor
        self.named = named
        self.retry_expected = retry_expected

    def compared(self) -> dict[str, object]:
        return {
            "file": self.description,
            "path": os.fspath(self.path),
            "validated": self.expected.as_record(),
            "open_descriptor_now": None if self.descriptor is None else self.descriptor.as_record(),
            "path_now": None if self.named is None else self.named.as_record(),
        }


class ExactCacheFile:
    """An exact regular file, held open across validation and consumption."""

    def __init__(self, path: Path, description: str):
        self.path = path
        self.description = description
        self.descriptor = -1
        path_descriptor = -1
        try:
            path_flags = os.O_CLOEXEC | os.O_NOFOLLOW
            if hasattr(os, "O_PATH"):
                path_flags |= os.O_PATH
            else:
                path_flags |= os.O_RDONLY | os.O_NONBLOCK
            path_descriptor = os.open(path, path_flags)
            path_metadata = os.fstat(path_descriptor)
            require(
                stat.S_ISREG(path_metadata.st_mode),
                f"{description} is not a regular file",
                f"replace exactly {path} with the expected regular file",
                f"stat {shlex.quote(os.fspath(path))}",
            )
            self.descriptor = os.open(
                f"/proc/self/fd/{path_descriptor}",
                os.O_RDONLY | os.O_CLOEXEC | os.O_NONBLOCK,
            )
            metadata = os.fstat(self.descriptor)
            before = FileIdentity.from_stat(path_metadata)
            after = FileIdentity.from_stat(metadata)
            if after != before:
                differences = "; ".join(
                    sentence for _, sentence in identity_differences(before, after)
                )
                raise CacheFileChanged(
                    f"{description} changed while it was opened: {differences}. Repair: let "
                    "the current cache operation finish, then retry the gate. Verify: "
                    f"stat {shlex.quote(os.fspath(path))}",
                    path=path,
                    description=description,
                    expected=before,
                    descriptor=after,
                    named=None,
                    retry_expected=True,
                )
            self.identity = after
        except OSError as error:
            self.close()
            if error.errno == errno.ELOOP:
                raise RuntimeError(f"{description} must not be a symbolic link: {path}") from error
            raise RuntimeError(f"the exact {description} cannot be opened: {error}") from error
        except Exception:
            self.close()
            raise
        finally:
            if path_descriptor >= 0:
                os.close(path_descriptor)

    def assert_intact(self) -> None:
        verify = f"stat {shlex.quote(os.fspath(self.path))}"
        try:
            descriptor_identity = FileIdentity.from_stat(os.fstat(self.descriptor))
        except OSError as error:
            raise RuntimeError(
                f"the validated {self.description} is no longer available: {error}"
            ) from error
        try:
            path_metadata = os.stat(self.path, follow_symlinks=False)
        except OSError as error:
            raise CacheFileChanged(
                f"the validated {self.description} is no longer available: {error}. "
                "Another checkout's cache janitor or builder retired or replaced it while it "
                "was validated. Repair: validate the cache again once that operation has "
                f"finished. Verify: {verify}",
                path=self.path,
                description=self.description,
                expected=self.identity,
                descriptor=descriptor_identity,
                named=None,
                retry_expected=True,
            ) from error
        named_identity = FileIdentity.from_stat(path_metadata)
        if not (
            stat.S_ISREG(path_metadata.st_mode)
            and (path_metadata.st_dev, path_metadata.st_ino)
            == (self.identity.device, self.identity.inode)
        ):
            differences = "; ".join(
                sentence
                for _, sentence in identity_differences(self.identity, named_identity)
            )
            raise CacheFileChanged(
                f"the validated {self.description} path was replaced: {differences}. "
                "Another checkout's cache builder or janitor republished or retired it "
                "while it was validated. Repair: validate the cache again once that "
                f"operation has finished. Verify: {verify}",
                path=self.path,
                description=self.description,
                expected=self.identity,
                descriptor=descriptor_identity,
                named=named_identity,
                retry_expected=True,
            )
        if descriptor_identity == self.identity and named_identity == self.identity:
            return
        changed = identity_differences(self.identity, descriptor_identity)
        changed += [
            difference
            for difference in identity_differences(self.identity, named_identity)
            if difference not in changed
        ]
        metadata_only = {field for field, _ in changed} <= METADATA_ONLY_FIELDS
        if metadata_only:
            consequence = (
                "Its size, mode and owner are unchanged, so its bytes were most likely "
                "untouched: another process marked or linked the sealed file while it was "
                "validated. Repair: validate it again once that operation has finished"
            )
        else:
            consequence = (
                "Repair: stop every guest using this cache entry and rebuild it"
            )
        raise CacheFileChanged(
            f"the validated {self.description} was modified while it was validated: "
            f"{'; '.join(sentence for _, sentence in changed)}. {consequence}. "
            f"Verify: {verify}",
            path=self.path,
            description=self.description,
            expected=self.identity,
            descriptor=descriptor_identity,
            named=named_identity,
            retry_expected=metadata_only,
        )

    def descriptor_target(self) -> str:
        return f"/proc/{os.getpid()}/fd/{self.descriptor}"

    def close(self) -> None:
        if self.descriptor >= 0:
            os.close(self.descriptor)
            self.descriptor = -1


class ExactCacheReferences:
    """Private names through which subprocesses reach already-open files."""

    def __init__(self, files: dict[str, ExactCacheFile]):
        self.directory = Path(
            tempfile.mkdtemp(prefix="seeddesk-vm-cache-session-", dir="/tmp")
        )
        self.paths: dict[str, Path] = {}
        try:
            for name, exact in files.items():
                path = self.directory / name
                path.symlink_to(exact.descriptor_target())
                self.paths[name] = path
        except Exception:
            self.close()
            raise

    def close(self) -> None:
        shutil.rmtree(self.directory, ignore_errors=True)


class LayerTermination(BaseException):

    def __init__(self, signum: int):
        self.signum = signum
        super().__init__(f"VM layer interrupted by {signal.Signals(signum).name}")


class HostUnavailable(BaseException):
    """This machine cannot run the check at all, whatever the candidate does.

    It is deliberately not an `Exception`: a layer's ordinary failure handling
    publishes candidate evidence and answers "this check failed", which is the
    one thing this is not. Passing straight through that handling to the
    scheduler keeps the two apart, and the scheduler stops the whole attempt
    rather than reaching the same verdict once per remaining layer.
    """


def arm_parent_death_signal(expected_parent: int) -> None:

    libc = ctypes.CDLL(None, use_errno=True)
    if libc.prctl(1, signal.SIGTERM, 0, 0, 0) != 0:
        error = ctypes.get_errno()
        raise OSError(error, os.strerror(error))
    if os.getppid() != expected_parent:
        raise RuntimeError("the provisioned-image validation session holder died")


def require_host(condition: bool, missing: str, repair: str, verify: str) -> None:
    """Like `require`, for a fact about the machine rather than the candidate."""

    if not condition:
        raise HostUnavailable(f"{missing}. Repair: {repair}. Verify: {verify}")


def preflight() -> None:
    selected_guest_recipe()
    commands = {
        "qemu-system-x86_64": "acceptance-virtual-machine",
        "qemu-img": "virtual-machine-disks",
        "cloud-localds": "virtual-machine-provisioning",
        "curl": "source-downloads",
        "ssh": "ssh-client",
        "ssh-keygen": "ssh-client",
        "genisoimage": "virtual-machine-seed-iso",
    }
    for command, need in commands.items():
        if shutil.which(command) is None:
            try:
                repair = host_repair.repair(host_requirements.load(ROOT), (need,))
            except host_requirements.RequirementsError as error:
                raise HostUnavailable(f"missing required VM command {command}; host repair could not be resolved: {error}") from error
            require_host(False, f"missing required VM command {command}", repair, f"command -v {command}")
    require_host(Path("/dev/kvm").is_char_device(), "/dev/kvm is unavailable", "enable virtualization and load KVM", "test -c /dev/kvm")
    require_host(os.access("/dev/kvm", os.R_OK | os.W_OK), "the invoking user cannot access /dev/kvm", "add the user to the kvm group and start a new login session", "test -r /dev/kvm && test -w /dev/kvm")


def cached_image() -> Path:
    recipe = selected_guest_recipe()
    if base_image_builder(recipe) is not None:
        raise RuntimeError(f"the {recipe.name} recipe installs its base disk; it has no image to download")
    return pinned_file(CACHE / recipe.base_image_name, recipe.image_url, recipe.image_sha256,
                       "pinned VM base image", archived=recipe.image_archive_urls)


# What curl's --fail exit status means: the server answered with an HTTP error.
CURL_HTTP_ERROR = 22
# HTTP statuses saying the file is gone from that address, not that the
# server is struggling: retrying cannot help, a new pin can.
UNPUBLISHED_HTTP_STATUSES = ("404", "410")


def pinned_file(path: Path, url: str, sha256: str, description: str, *, archived: tuple[str, ...] = ()) -> Path:
    """Download url once into path (resuming partials and retrying transient errors) and verify
    sha256; on 404/410 fall back through archived URLs (required by
    scripts/durable_download_check.py), failing as a stale pin if none have it.
    """
    CACHE.mkdir(parents=True, exist_ok=True)
    path.parent.mkdir(parents=True, exist_ok=True)
    if not os.path.lexists(path):
        partial = path.with_suffix(".partial")
        if os.path.lexists(partial):
            partial_file = ExactCacheFile(partial, f"partial {description}")
            partial_file.close()
        addresses = (url, *archived)
        for address in addresses:
            if _download(partial, address, description, last=address == addresses[-1]):
                break
        partial.rename(path)
    exact = ExactCacheFile(path, description)
    references: ExactCacheReferences | None = None
    try:
        references = ExactCacheReferences({path.name: exact})
        digest = sha256_file(references.paths[path.name])
        require(digest == sha256, f"{description} checksum is {digest}, expected {sha256}", f"delete {path} and allow the exact file to download again", f"sha256sum {path}")
        exact.assert_intact()
    finally:
        if references is not None:
            references.close()
        exact.close()
    return path


def _download(partial: Path, url: str, description: str, *, last: bool) -> bool:
    """Fetch `url` into `partial`, resuming it: True once it is there, False
    when the server says it no longer publishes the file and `last` is False
    (the next address is tried). Every other failure refuses."""
    curl_base = [
        "curl", "--fail", "--location",
        "--connect-timeout", "30",
        "--speed-limit", "65536", "--speed-time", "60",
        "--retry", "5", "--retry-all-errors", "--retry-delay", "5",
    ]
    completed = run(
        [*curl_base, "--continue-at", "-", "--output", str(partial), url],
        check=False,
    )
    if completed.returncode == 33 and os.path.lexists(partial):
        # HTTP range error (server refused resume or partial exceeded remote): restart cleanly once.
        partial.unlink()
        completed = run(
            [*curl_base, "--output", str(partial), url],
            check=False,
        )
    if completed.returncode == CURL_HTTP_ERROR:
        status = published_status(url)
        if status in UNPUBLISHED_HTTP_STATUSES:
            if not last:
                return False
            require_host(
                False,
                f"the {description} pinned at {url} is no longer published there (HTTP {status})",
                "the recipe's pin needs refreshing: pin a file its upstream still publishes, "
                "as docs/agents/reference/VM_GUEST_RECIPES.md describes; retrying cannot help",
                f"curl --head --location {shlex.quote(url)}",
            )
        require_host(
            False,
            f"the server refused the {description} pinned at {url} "
            f"(HTTP {status or 'status unavailable'}, curl exit {completed.returncode})",
            "retry once the server answers again; if it keeps refusing, the recipe's pin "
            "needs refreshing, as docs/agents/reference/VM_GUEST_RECIPES.md describes",
            f"curl --head --location {shlex.quote(url)}",
        )
    if completed.returncode != 0:
        require_host(
            False,
            f"downloading the {description} from {url} failed (curl exit {completed.returncode})",
            "check outbound network connectivity, then retry",
            f"curl --head --location {shlex.quote(url)}",
        )
    return True


def published_status(url: str) -> str | None:
    probe = run(
        ["curl", "--silent", "--head", "--location", "--output", "/dev/null",
         "--write-out", "%{http_code}", "--connect-timeout", "30", "--max-time", "120", url],
        check=False,
        capture=True,
    )
    status = (probe.stdout or "").strip()
    return status if probe.returncode == 0 and status.isdecimal() and status != "000" else None


def base_image_builder(recipe):
    """The recipe's `BuiltBaseImage` side, or None for a downloaded base disk.

    A built base is one whose recipe declares the digest of its inputs.
    """
    return recipe if isinstance(getattr(recipe, "base_inputs_sha256", None), str) else None


def built_base_manifest(recipe, image: Path) -> dict[str, object] | None:
    try:
        manifest = json.loads(image.with_suffix(".json").read_text(encoding="utf-8"))
    except (OSError, ValueError):
        return None
    if (not isinstance(manifest, dict) or manifest.get("schema") != BUILT_BASE_SCHEMA
            or manifest.get("inputs_sha256") != recipe.base_inputs_sha256
            or not isinstance(manifest.get("base_image_sha256"), str)
            or not isinstance(manifest.get("packages"), list)):
        return None
    return manifest


def expected_base_sha256(recipe, image: Path) -> str | None:
    """Return the expected base disk SHA-256: static pin for downloaded disks, or this machine's
    locally sealed manifest digest for built disks (which vary across machines; None until built).
    """
    if base_image_builder(recipe) is None:
        return recipe.image_sha256
    manifest = built_base_manifest(recipe, image)
    return None if manifest is None else manifest["base_image_sha256"]


BUILT_BASE_SCHEMA = 1
