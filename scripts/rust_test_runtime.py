#!/usr/bin/env python3
"""One Rust test execution boundary, with the gate's optional progress observer.

A Cargo test target runs every selected test in a process of its own, as many
at once as its harness would have run threads. Tests that share a process
share its descriptor table, its children, its environment and whatever state
an earlier test left there; a test's outcome must not depend on which others
happened to run beside or before it. Anything else this runner is given (a
doctest, a listing, an option it does not reproduce) runs as the one process
it names.

Every test writes only below the home, scratch and temporary directory its
process is given: the source checkout, the Cargo target directory and their
Git storage are read-only to it (`write_plan`), so a fixture kept in a place
every concurrent run of the executable shares fails on its first run rather
than flaking when two runs overlap.
Installed session services are withheld too: their persistent availability
markers must not select a host service whose socket the test cannot reach.
"""
from __future__ import annotations

import seeddesk_locations as locations

from collections import Counter, deque
from contextlib import ExitStack, contextmanager, suppress
import ctypes
import codecs
import io
from dataclasses import dataclass
import errno
import json
import mmap
import os
from pathlib import Path
import queue
import re
import secrets
import select
import signal
import subprocess
import sys
import tempfile
import threading
import time

from app_location import APPS_DIRECTORY, REPOSITORIES_DIRECTORY
import gate_history
import persistent_test_filesystem as persistent_fs
from process_scope import (
    _kill_tree, cancellation_boundary, current_cancellation, command_main, descendant_scope,
    reap_descendants, reap_exited_children, remove_tree, subreaper, supervise,
)

# `gate_plan.STORE_ENVIRONMENT`, named here rather than imported so the
# fixtures that copy this runner alone keep working;
# tests/vm/test_test_job_runner.py holds the two names together.
PROOF_STORE_ENV = "SEEDDESK_PROOF_STORE"
# `component_store.STORE_ENVIRONMENT`, named here for the same reason.
COMPONENT_STORE_ENV = "SEEDDESK_COMPONENT_STORE"
COMPONENT_STORE_READ_ONLY_ENV = "SEEDDESK_COMPONENT_STORE_READ_ONLY"
# `app_location.HOST_REPOSITORIES_ENVIRONMENT`, named here for the same reason.
ASSET_REPOSITORIES_ENV = "SEEDDESK_APP_REPOSITORIES"
PROGRESS_ENV = "SEEDDESK_GATE_PROGRESS_DIRECTORY"
# The job's cgroup, where this runtime gives each test a cgroup of its own
# (`SEEDDESK_TEST_JOB_CGROUP`, set in sdscheduler/src/host.cpp), named here for the same reason.
TEST_CGROUP_ENV = "SEEDDESK_TEST_JOB_CGROUP"
# Env vars stripped from test processes: prevents leaking gate observer/failure state, planting
# proofs in the real store (trusted by all chats), overriding builds via runtime component store,
# exposing host asset repo lists, or sharing the unsplit job cgroup.
OBSERVER_ENVIRONMENT = (
    PROGRESS_ENV, "SEEDDESK_GATE_PROGRESS_PARENT", "SEEDDESK_GATE_PROGRESS_ATTEMPT",
    gate_history.ENVIRONMENT_ENV, gate_history.FILE_ENV,
    PROOF_STORE_ENV,
    COMPONENT_STORE_ENV,
    COMPONENT_STORE_READ_ONLY_ENV,
    ASSET_REPOSITORIES_ENV,
    TEST_CGROUP_ENV,
)

# Passed to test builds (`seeddesk::lock_diagnostics::contention::SEED_VARIABLE`): decimal seed
# replays thread schedules across reruns; unset assigns a random seed, while `off` (or non-numeric)
# disables contention injection.
CONTENTION_SEED_ENV = "SEEDDESK_LOCK_CONTENTION_SEED"
# How many acquisitions in one meet a holder, when a diagnosis sets another
# rate than the build's own (`contention::RATE_VARIABLE`); a failure names it
# beside the seed, since the schedule is the two together.
CONTENTION_RATE_ENV = "SEEDDESK_LOCK_CONTENTION_RATE"

# Mirrors `test_job_runner.JOB_UMASK`, `sdscheduler/src/host.cpp`, and
# `checkpoint_unittest.world_environment` (synced by `tests/vm/test_process_scope.py`); sets
# `TZ=UTC` and umask `0o022` because Cargo/Rust job wrappers clear env without setting them.
WORLD_UMASK = 0o022
WORLD_ENVIRONMENT = {"PATH": "/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin",
                     "LANG": "C.UTF-8", "TZ": "UTC"}
# Seeds Python child processes deterministically; Rust maps always draw random keys from the kernel
# and cannot be seeded externally.
HASH_SEED_ENV = "PYTHONHASHSEED"
# One more than the largest seed a Python interpreter takes.
HASH_SEED_COUNT = 1 << 32
# Matches `checkpoint_unittest.FIXED_HASH_SEED` for deterministic runs; unaffected by
# `CONTENTION_SEED_ENV`, overridden only by caller's `PYTHONHASHSEED`.
FIXED_HASH_SEED = 0


def hash_seed(environment) -> int:

    number = environment.get(HASH_SEED_ENV, "")
    if number.isascii() and number.isdigit() and int(number) < HASH_SEED_COUNT:
        return int(number)
    return FIXED_HASH_SEED


def world_environment(environment) -> dict[str, str]:
    """Overlays `WORLD_ENVIRONMENT` and `PYTHONHASHSEED` while stripping login locales (`LANGUAGE`,
    non-matching `LC_*`) to match Cargo's wrapper and the Rust job.
    """

    world = {name: value for name, value in environment.items()
             if name != "LANGUAGE" and (not name.startswith("LC_")
                                        or name == "LC_ALL" and value == WORLD_ENVIRONMENT["LANG"])}
    world.update(WORLD_ENVIRONMENT)
    world[HASH_SEED_ENV] = str(hash_seed(environment))
    return world

# Read by `seeddesk-app-commons` `test_scratch_root` instead of persistent `OUT_DIR` (keeping
# scratch directories out of `target/`) inside the test's private home for auto-cleanup.
SCRATCH_ENV = "SEEDDESK_TEST_SCRATCH_DIRECTORY"
# `test_job_runner.SCRATCH_ENVIRONMENT`: the job's own scratch directory, which
# the job runner removes when the job ends, however this runtime ended.
JOB_SCRATCH_ENV = "SEEDDESK_JOB_SCRATCH_DIRECTORY"
# Tells nested test runtimes to create homes beside their parent's rather than under `TMPDIR`,
# keeping temporary/Unix-socket paths equally short when nested.
HOMES_ENV = "SEEDDESK_TEST_HOMES_DIRECTORY"
# Each home's own temporary directory (`TMPDIR`, `TMP` and `TEMP`).
TEMPORARY_NAME = "t"
# The highest number a home is given (`PrivateDirectories.make`): no test
# executable holds this many tests.
HOME_NUMBER_LIMIT = 999_999
# Max home root path length: `/tmp/` plus 1-char prefix (`j`/`r`) and 8-char `tempfile.mkdtemp`
# suffix under `cargo.sh`'s `TMPDIR=/tmp`.
LONGEST_ROOT = len("/tmp/") + 1 + 8

ROOT = Path(__file__).resolve().parents[1]
USER_NAMESPACE_EXEC = Path(locations.resolve("USER_NAMESPACE_EXEC"))
USER_NAMESPACE_REEXEC = "_SEEDDESK_TEST_USERNS_REEXEC"


def enter_namespace_profile() -> None:
    """Re-execs via AppArmor helper (preserving PID, fds, flags, args) before observers/namespaces
    start; skipped inside Bubblewrap (helper hidden, profile inherited) or on non-desktop accounts,
    and marker prevents loops with AppArmor off.
    """
    if os.environ.pop(USER_NAMESPACE_REEXEC, None) == "1":
        return
    if USER_NAMESPACE_EXEC.is_file() and os.access(USER_NAMESPACE_EXEC, os.X_OK, effective_ids=True):
        environment = dict(os.environ, **{USER_NAMESPACE_REEXEC: "1"})
        os.execve(USER_NAMESPACE_EXEC, [str(USER_NAMESPACE_EXEC), *sys.orig_argv], environment)


class PrivateDirectories:
    """Allocates shortest-possible `r<N>` homes (tests size Unix socket paths against home `TMPDIR`)
    under job scratch (cleaned by job runner if killed), beside parent homes, or under
    `private_root`.
    """

    def __init__(self, root: Path):
        self.root = root
        self.created = 0

    @staticmethod
    def name(number: int) -> str:
        return f"r{number}"

    def make(self) -> Path:
        """Creates a unique `r<N>` home, skipping names already taken by concurrent runners sharing
        the job scratch directory.
        """
        while True:
            self.created += 1
            if self.created > HOME_NUMBER_LIMIT:
                raise RuntimeError(f"more than {HOME_NUMBER_LIMIT} test homes in {self.root}")
            home = self.root / self.name(self.created)
            try:
                home.mkdir(mode=0o700)
            except FileExistsError:
                continue
            return home


@contextmanager
def private_root(environment: dict[str, str]):
    """Selects home root: job scratch (or a carried `/tmp` subdir when `enter_write_plan` mounts a
    `0755` tmpfs over `/tmp`, keeping the job's tmpfs size/disk backing), parent `HOMES_ENV`, or a
    self-cleaned temp dir.
    """
    parent_directory = None
    for variable in (JOB_SCRATCH_ENV, HOMES_ENV):
        directory = environment.get(variable)
        if directory and Path(directory).is_absolute() and Path(directory).is_dir():
            if real(Path(directory)) == TEMPORARY_ROOT and not temporary_root_is_private():
                parent_directory = str(TEMPORARY_ROOT)
                break
            yield PrivateDirectories(Path(directory))
            return
    root = None
    parent = None
    try:
        with current_cancellation().defer():
            root = Path(tempfile.mkdtemp(prefix="r", dir=parent_directory))
            parent = os.open(root.parent, os.O_PATH | os.O_DIRECTORY | os.O_CLOEXEC)
        yield PrivateDirectories(root)
    finally:
        with current_cancellation().defer():
            if root is not None:
                remove_private_root(root, parent)
            if parent is not None:
                os.close(parent)


def remove_private_root(root: Path, parent: int) -> None:
    """Removes the private root via host-side dirfd `parent`; inside tests' mount namespace it is a
    mount in private `/tmp` and can only be removed through its original parent directory.
    """

    for entry in list(root.iterdir()) if root.is_dir() else ():
        if entry.is_dir() and not entry.is_symlink():
            remove_tree(entry)
        else:
            entry.unlink()
    try:
        os.rmdir(root.name, dir_fd=parent)
    except FileNotFoundError:
        pass


@contextmanager
def private_test_home(directories: PrivateDirectories, environment: dict[str, str]):
    """Isolates one test's provider/config state without altering Cargo's toolchain/cache env;
    modifies test env before Rust threads start, and caller must retire descendants before exiting.
    """
    home = None
    try:
        with current_cancellation().defer():
            home = directories.make()
        yield home_environment(environment, home, directories.root)
    finally:
        with current_cancellation().defer():
            if home is not None:
                remove_tree(home)



# Sealing checkout and build `OUT_DIR` read-only forces tests writing shared fixtures to fail
# deterministically on first run instead of flaking under overlapping Flake Gate runs.

# User-requested output paths kept writable inside read-only trees: raw LLVM coverage profiles
# (`scripts/cargo.sh --rust-coverage-profile-dir`) and paint test frames
# (`seeddesk_app_commons::frame_png`).
COVERAGE_PROFILE_ENV = "LLVM_PROFILE_FILE"
FRAME_DIRECTORY_ENV = "SEEDDESK_APP_FRAME_DIR"
# And the one a job's runner names for the bounded failure evidence a failing
# sealed test keeps below the job run's output (`test_job_rust.FAILURE_EVIDENCE_ENV`).
FAILURE_EVIDENCE_ENV = "SEEDDESK_TEST_FAILURE_EVIDENCE"

# Withholds installed root spawner markers (which live outside `/run`) from all Rust test namespaces
# so host installations cannot trigger the live launch route in fixtures.
SESSION_SERVICE_DIRECTORIES = (Path("/") / locations.resolve("SPAWNER_RELATIVE_DIRECTORY"),)


class WritesUnrestricted(RuntimeError):
    """The test executable cannot be run with its checkout read-only."""


@dataclass(frozen=True)
class WritePlan:

    #: Real paths, none inside another.
    read_only: tuple[Path, ...]
    #: Real paths, each inside one of `read_only`.
    writable: tuple[Path, ...]
    #: Installed service directories replaced by empty, read-only mounts.
    withheld: tuple[Path, ...] = ()
    #: The entries of the host's `/tmp` the run reaches, carried into the
    #: private `/tmp` tests get (a tmpfs of their own); empty when
    #: `/tmp` is already private to the account, as in a sandbox.
    temporary: tuple[Path, ...] = ()


TEMPORARY_ROOT = Path("/tmp")


def temporary_root_is_private() -> bool:
    """Whether `/tmp` already belongs to this account alone, as the private
    tmpfs of a sandbox does: owned by it and writable by nobody else."""

    try:
        metadata = os.stat(TEMPORARY_ROOT)
    except OSError:
        return False
    return metadata.st_uid == os.getuid() and not metadata.st_mode & 0o022


def temporary_entries(paths) -> tuple[Path, ...]:

    entries = set()
    for path in paths:
        path = real(path)
        if path == TEMPORARY_ROOT or not path.is_relative_to(TEMPORARY_ROOT):
            continue
        entry = TEMPORARY_ROOT / path.relative_to(TEMPORARY_ROOT).parts[0]
        if os.path.lexists(entry):
            entries.add(entry)
    return tuple(sorted(entries))


def source_checkout(directory: Path) -> Path:
    """The checkout a package directory lies in: the nearest directory that
    holds a `.git`, or the package directory itself in none."""

    return persistent_fs.source_checkout(directory)


def git_storage(checkout: Path) -> list[Path]:
    """Where `checkout` keeps its Git state: its Git directory and, for a
    linked worktree, the common one, which lie outside it. As the seal's
    `git_directories` (crates/seeddesk-test-seal/src/repository.rs)."""

    marker = checkout / ".git"
    if marker.is_dir():
        directory = marker
    elif marker.is_file():
        try:
            named = marker.read_bytes().removeprefix(b"gitdir: ").rstrip(b"\r\n")
        except OSError:
            return []
        if not named:
            return []
        directory = checkout / os.fsdecode(named)
    else:
        return []
    storage = [directory]
    try:
        common = (directory / "commondir").read_bytes().rstrip(b"\r\n")
    except OSError:
        common = b""
    if common:
        storage.append(directory / os.fsdecode(common))
    return [path for path in storage if path.is_dir()]


def _is_cargo_build_out_dir(directory: Path) -> bool:
    """Whether `directory` is Cargo 1.100+'s `<profile>/build/<pkg>/<hash>/out`."""

    return (
        directory.name == "out"
        and len(directory.parents) >= 3
        and directory.parents[2].name == "build"
        and re.fullmatch(r"[0-9a-f]{16}", directory.parent.name) is not None
    )


def cargo_target(executable: Path) -> Path | None:
    """The Cargo target directory a test executable was linked into, from
    where Cargo puts one: `<target>[/<triple>]/<profile>/deps/<name>` or
    `<target>[/<triple>]/<profile>/build/<pkg>/<hash>/out/<name>`."""

    if executable.parent.name == "deps" and len(executable.parents) >= 4:
        return executable.parents[2]
    if _is_cargo_build_out_dir(executable.parent) and len(executable.parents) >= 7:
        return executable.parents[5]
    return None


def real(path: Path) -> Path:
    return Path(os.path.realpath(path))


def pinned_toolchains(environment: dict[str, str]) -> dict[str, Path]:
    """Resolves only the runner's exact pinned rustup release while descriptors are available;
    excludes settings, credentials, update state, and custom toolchains.
    """
    home = environment.get("RUSTUP_HOME", "")
    selected = environment.get("RUSTUP_TOOLCHAIN", "")
    if not os.path.isabs(home) or not re.fullmatch(r"[0-9]+\.[0-9]+\.[0-9]+(?:-[a-zA-Z0-9_-]+)?", selected):
        return {}
    try:
        directory = Path(home).resolve(strict=True) / "toolchains"
        return {path.name: path.resolve(strict=True) for path in sorted(directory.iterdir())
                if (path.name == selected or path.name.startswith(selected + "-"))
                and (path / "bin/rustc").is_file()}
    except OSError:
        return {}


def software_vulkan_drivers(environment: dict[str, str]) -> list[str]:
    """Selects Mesa lavapipe manifests for `VK_DRIVER_FILES` so host rendering tests match GPU-less
    sandboxes instead of picking host GPUs whose rounding differs from lavapipe.
    """

    from test_capability_probes import vulkan_manifests
    drivers = []
    for manifest in vulkan_manifests(environment=environment):
        try:
            library = json.loads(manifest.read_text())["ICD"]["library_path"]
        except (OSError, ValueError, KeyError, TypeError):
            continue
        if isinstance(library, str) and os.path.basename(library).startswith("libvulkan_lvp"):
            drivers.append(str(manifest))
    return drivers


def write_plan(executable: str, environment: dict[str, str], homes: Path) -> WritePlan:
    """Seals checkouts, Git storage, and Cargo targets read-only while pre-creating and keeping
    writable `COVERAGE_PROFILE_ENV`, `FRAME_DIRECTORY_ENV`, and `FAILURE_EVIDENCE_ENV`; `homes` must
    lie outside all sealed paths.
    """

    checkouts = [ROOT]
    manifest = environment.get("CARGO_MANIFEST_DIR", "")
    if os.path.isabs(manifest):
        checkouts.append(source_checkout(real(Path(manifest))))
    protected = list(pinned_toolchains(environment).values())
    for checkout in checkouts:
        protected += [checkout, *git_storage(checkout)]
    target = environment.get("CARGO_TARGET_DIR", "")
    if os.path.isabs(target):
        protected.append(Path(target))
    built = cargo_target(Path(os.path.abspath(executable)))
    if built is not None:
        protected.append(built)
    protected = sorted({real(path) for path in protected if path.is_dir()})
    read_only = tuple(path for path in protected
                      if not any(path != other and path.is_relative_to(other) for other in protected))

    def inside(path: Path) -> bool:
        return any(path.is_relative_to(directory) for directory in read_only)

    if inside(real(homes)):
        raise WritesUnrestricted(
            f"the directory test homes are made in, {homes}, lies in the read-only "
            f"{next(directory for directory in read_only if real(homes).is_relative_to(directory))}; "
            "give the run a temporary directory outside the checkout and its build output")
    outputs = []
    profile = environment.get(COVERAGE_PROFILE_ENV, "")
    if os.path.isabs(profile):
        outputs.append((COVERAGE_PROFILE_ENV, Path(profile).parent))
    for variable in (FRAME_DIRECTORY_ENV, FAILURE_EVIDENCE_ENV):
        named = environment.get(variable, "")
        if os.path.isabs(named):
            outputs.append((variable, Path(named)))
    writable = []
    for variable, output in outputs:
        if not inside(real(output)):
            continue
        contained = [path for path in protected if path.is_relative_to(real(output))]
        if contained:
            raise WritesUnrestricted(
                f"{variable} names {output}, which holds the read-only {contained[0]}; "
                "name a directory of its own for the output")
        try:
            output.mkdir(parents=True, exist_ok=True)
        except OSError as error:
            raise WritesUnrestricted(f"{variable} names {output}, which cannot be made: {error}") from error
        writable.append(real(output))
    withheld = tuple(real(path) for path in SESSION_SERVICE_DIRECTORIES if path.is_dir())
    temporary = ()
    if not temporary_root_is_private():
        named = [Path(part) for value in environment.values()
                 for part in value.split(os.pathsep) if os.path.isabs(part)]
        temporary = temporary_entries([
            homes, *read_only, *writable, *withheld, Path(os.path.abspath(executable)),
            Path(os.getcwd()), *named])
    return WritePlan(read_only, tuple(sorted(set(writable))), withheld, temporary)


# linux/mount.h and linux/fcntl.h. The three mount system calls are numbered
# alike on every architecture but alpha.
_OPEN_TREE = 428
_MOVE_MOUNT = 429
_MOUNT_SETATTR = 442
_OPEN_TREE_CLONE = 0x1
_AT_FDCWD = -100
_AT_EMPTY_PATH = 0x1000
_AT_RECURSIVE = 0x8000
_MOVE_MOUNT_F_EMPTY_PATH = 0x4
_MOUNT_ATTR_RDONLY = 0x1
_MS_RDONLY = 0x1
_MS_NOSUID = 0x2
_MS_NODEV = 0x4
_MS_NOEXEC = 0x8
_MS_REC = 0x4000
_MS_PRIVATE = 0x40000


class _MountAttributes(ctypes.Structure):
    """`struct mount_attr` (MOUNT_ATTR_SIZE_VER0)."""

    _fields_ = [("set", ctypes.c_uint64), ("clear", ctypes.c_uint64),
                ("propagation", ctypes.c_uint64), ("user_namespace", ctypes.c_uint64)]


def enter_write_plan(plan: WritePlan, filesystems=None) -> None:
    """Enters a single-uid/gid user+mount namespace (must run single-threaded) locking `read_only`
    submounts against nested sealed tests and mounting a private `/tmp` tmpfs (avoids overflow-uid
    ownership failures). Pre-opened descriptors remain writable via `/proc/self/fd/N`.
    """

    libc = ctypes.CDLL(None, use_errno=True)
    libc.syscall.restype = ctypes.c_long
    libc.mount.argtypes = (ctypes.c_char_p, ctypes.c_char_p, ctypes.c_char_p,
                           ctypes.c_ulong, ctypes.c_void_p)

    def failed(what: str) -> OSError:
        number = ctypes.get_errno()
        return OSError(number, f"{what}: {os.strerror(number)}")

    def clone(path: Path) -> int:
        tree = libc.syscall(ctypes.c_long(_OPEN_TREE), ctypes.c_int(_AT_FDCWD),
                            ctypes.c_char_p(os.fsencode(path)),
                            ctypes.c_uint(_OPEN_TREE_CLONE | os.O_CLOEXEC | _AT_RECURSIVE))
        if tree < 0:
            raise failed(f"copy the mounts at {path}")
        return tree

    def attach(tree: int, path: Path) -> None:
        try:
            if libc.syscall(ctypes.c_long(_MOVE_MOUNT), ctypes.c_int(tree), ctypes.c_char_p(b""),
                            ctypes.c_int(_AT_FDCWD), ctypes.c_char_p(os.fsencode(path)),
                            ctypes.c_uint(_MOVE_MOUNT_F_EMPTY_PATH)) < 0:
                raise failed(f"mount over {path}")
        finally:
            os.close(tree)

    try:
        uid, gid = os.getuid(), os.getgid()
        try:
            os.unshare(os.CLONE_NEWUSER | os.CLONE_NEWNS)
        except OSError as error:
            if error.errno == errno.EINVAL:
                raise WritesUnrestricted(
                    "the runtime started a thread before it made the checkout read-only, and a "
                    "process with threads cannot enter a user namespace") from error
            raise WritesUnrestricted(
                f"this machine refuses an unprivileged user namespace ({error.strerror}); the "
                "checkout is made read-only for tests in one, as every sealed test needs") from error
        for path, contents in (("/proc/self/setgroups", "deny"),
                               ("/proc/self/uid_map", f"{uid} {uid} 1\n"),
                               ("/proc/self/gid_map", f"{gid} {gid} 1\n")):
            descriptor = os.open(path, os.O_WRONLY | os.O_CLOEXEC)
            try:
                os.write(descriptor, contents.encode())
            finally:
                os.close(descriptor)
        if libc.mount(None, b"/", None, _MS_REC | _MS_PRIVATE, None) != 0:
            raise failed("make every mount private")
        if filesystems is not None:
            try:
                filesystems.enter_namespace()
            except RuntimeError as error:
                raise WritesUnrestricted(str(error)) from error
        if not temporary_root_is_private():
            carried = [(clone(path), path, path.is_dir() and not path.is_symlink())
                       for path in plan.temporary]
            if libc.mount(b"tmpfs", os.fsencode(TEMPORARY_ROOT), b"tmpfs",
                          _MS_NOSUID | _MS_NODEV, b"mode=0755") != 0:
                error = failed(f"give tests a private {TEMPORARY_ROOT}")
                for tree, _, _ in carried:
                    os.close(tree)
                raise error
            for tree, path, directory in carried:
                if directory:
                    path.mkdir(mode=0o700)
                else:
                    path.touch(mode=0o600)
                attach(tree, path)
        # Copied before anything is read-only, so each keeps its own access.
        kept = [(clone(path), path) for path in plan.writable]
        read_only = _MountAttributes(set=_MOUNT_ATTR_RDONLY)
        for path in plan.read_only:
            tree = clone(path)
            if libc.syscall(ctypes.c_long(_MOUNT_SETATTR), ctypes.c_int(tree), ctypes.c_char_p(b""),
                            ctypes.c_uint(_AT_EMPTY_PATH | _AT_RECURSIVE), ctypes.byref(read_only),
                            ctypes.c_size_t(ctypes.sizeof(read_only))) < 0:
                error = failed(f"make {path} read-only")
                os.close(tree)
                raise error
            attach(tree, path)
        for tree, path in kept:
            attach(tree, path)
        for path in plan.withheld:
            if libc.mount(b"tmpfs", os.fsencode(path), b"tmpfs",
                          _MS_RDONLY | _MS_NOSUID | _MS_NODEV | _MS_NOEXEC, b"mode=0755") != 0:
                raise failed(f"withhold the installed session service at {path}")
    except OSError as error:
        raise WritesUnrestricted(str(error)) from error


def progress_through_descriptor() -> None:
    """Points the progress observer at a pre-opened `/proc/self/fd/N` dirfd so per-event path opens
    stay writable after the checkout becomes read-only; `CLOEXEC` hides it from tests.
    """

    directory = os.environ.get(PROGRESS_ENV)
    if not directory:
        return
    try:
        descriptor = os.open(directory, os.O_PATH | os.O_DIRECTORY | os.O_CLOEXEC)
    except OSError:
        return
    os.environ[PROGRESS_ENV] = f"/proc/self/fd/{descriptor}"


def home_environment(environment: dict[str, str], home: Path, root: Path) -> dict[str, str]:
    """Isolates `HOME`/XDG/temp dirs inside disposable `home` so `std::env::temp_dir()` writes are
    removed on exit or kill; sets `HOMES_ENV` to `root`.
    """

    isolated = environment.copy()
    # The job's scratch directory is the runtime's to share out, never a test's.
    isolated.pop(JOB_SCRATCH_ENV, None)
    isolated[HOMES_ENV] = str(root)
    isolated["HOME"] = str(home)
    for variable, relative in (
        ("CLAUDE_CONFIG_DIR", ".claude"), ("CODEX_HOME", ".codex"),
        ("CARGO_HOME", ".cargo"), ("RUSTUP_HOME", ".rustup"),
        ("XDG_CONFIG_HOME", ".config"), ("XDG_CACHE_HOME", ".cache"),
        ("XDG_DATA_HOME", ".local/share"), ("XDG_STATE_HOME", ".local/state"),
    ):
        # Each directory on the way is made private here: `mkdir(parents=True)`
        # gives the parents (`.local`) the caller's file mask, group-writable
        # under a shell's usual 002, and the account runtime refuses such a home.
        state = home
        for part in Path(relative).parts:
            state = state / part
            if state.is_dir() and state != home / relative:
                continue
            state.mkdir()
            state.chmod(0o700)
        isolated[variable] = str(state)
    scratch = home / "scratch"
    scratch.mkdir(mode=0o700)
    isolated[SCRATCH_ENV] = str(scratch)
    temporary = home / TEMPORARY_NAME
    temporary.mkdir(mode=0o700)
    for variable in ("TMPDIR", "TMP", "TEMP"):
        isolated[variable] = str(temporary)
    # Unsealed tests may query the pinned compiler, but get none of the
    # developer's rustup settings or update state. write_plan made these
    # compiler directories read-only before any test starts.
    if tools := pinned_toolchains(environment):
        directory = home / ".rustup/toolchains"
        directory.mkdir(mode=0o700)
        for name, toolchain in tools.items():
            (directory / name).symlink_to(toolchain, target_is_directory=True)
    # Gives test children private state instead of linking developer tool stores; compilation keeps
    # the wrapper's cache because `/proc/self/fd/N` cannot survive children closing descriptors or
    # replacing `/proc` and `/tmp`.
    return isolated


def identity_prefix(environment: dict[str, str] | None = None) -> str | None:
    """Returns `scripts/check_identity.py` prefix (`root:<package>::` for root/replaceable crates,
    `app:<package>::` for repository apps/crates), or `None` when not invoked via Cargo.
    """

    values = os.environ if environment is None else environment
    package = values.get("CARGO_PKG_NAME")
    manifest = values.get("CARGO_MANIFEST_DIR")
    if not package or not manifest or "::" in package or " " in package:
        return None
    relative = checkout_relative(Path(manifest))
    if relative is None:
        return None
    tier = "app" if relative.startswith(
        (f"{APPS_DIRECTORY}/", f"{REPOSITORIES_DIRECTORY}/", "crates/apps/")
    ) else "root"
    return f"{tier}:{package}::"


def checkout_relative(directory: Path) -> str | None:
    """Returns checkout-relative path with trailing slash; does not follow the
    `REPOSITORIES_DIRECTORY` symlink for asset-repo apps so their name matches the job model.
    """

    try:
        return directory.resolve().relative_to(ROOT).as_posix() + "/"
    except (OSError, ValueError):
        pass
    named = Path(os.path.abspath(directory))
    for ancestor in named.parents:
        try:
            if ancestor.resolve() != ROOT:
                continue
        except OSError:
            return None
        relative = named.relative_to(ancestor).as_posix() + "/"
        return relative if relative.startswith(f"{REPOSITORIES_DIRECTORY}/") else None
    return None


# libtest begins every JSON record it writes with this. A test that lets a child
# write part of a line — a copy of its own executable killed mid-line, say —
# leaves that text in front of libtest's next record, on the same line.
LIBTEST_RECORD_START = '{ "type": '


def libtest_record(line: str) -> tuple[str, dict | None]:
    """Splits any partial child output from a trailing libtest JSON record on the same line;
    whole-line parsing would drop the test's `ok` and falsely report a crash.
    """

    try:
        record = json.loads(line)
    except ValueError:
        record = None
    if isinstance(record, dict):
        return "", record
    start = line.rfind(LIBTEST_RECORD_START)
    if start > 0:
        try:
            record = json.loads(line[start:])
        except ValueError:
            record = None
        if isinstance(record, dict) and record.get("type") in ("test", "suite"):
            return line[:start], record
    return line, None


# A Cargo test target is `deps/<crate>-<metadata hash>`. Doctests reach this
# runner as well, as standalone programs in a temporary directory.
CARGO_TEST_EXECUTABLE = re.compile(r"[A-Za-z0-9_]+-[0-9a-f]{16}")
# Only a libtest harness reads this variable. A `harness = false` target has
# no listing, and asking it for one would run its whole program.
LIBTEST_MARKER = b"RUST_TEST_THREADS"
# Only libtest uses this escape hatch, for its JSON records. A compiler a test
# spawns cannot gain unstable features for its own real crate through it.
LIBTEST_JSON_BOOTSTRAP = "seeddesk_test_progress_harness"
LIBTEST_JSON = ("-Z", "unstable-options", "--report-time", "--format=json")
# libtest's own status for a run with a failed test.
LIBTEST_FAILED = 101
# How long the loop sleeps when no test process has anything to report. Every
# exit and every line of output ends the sleep at once.
IDLE_WAKE_SECONDS = 0.25


@dataclass(frozen=True)
class PerTestPlan:
    """How one libtest invocation is reproduced with one process per test."""

    #: What libtest's own listing is asked, so it selects exactly as before.
    selection: tuple[str, ...]
    #: What every one-test process keeps from the invocation.
    each: tuple[str, ...]
    #: How many test processes run at once: the harness's thread count.
    workers: int


def contention_seed(environment: dict[str, str]) -> str:

    seed = environment.get(CONTENTION_SEED_ENV, "")
    return seed if seed else str(secrets.randbits(64))


def report_contention_seed(environment: dict[str, str]) -> None:

    seed = environment.get(CONTENTION_SEED_ENV, "")
    if not (seed.isascii() and seed.isdigit()):
        return
    rate = environment.get(CONTENTION_RATE_ENV, "")
    setting = f"{CONTENTION_SEED_ENV}={seed}" + (f" {CONTENTION_RATE_ENV}={rate}" if rate else "")
    print(f"lock contention seed: {seed}{f', one in {rate}' if rate else ''}; rerun with {setting} to give "
          "every test the same schedule", flush=True)


def links_libtest(executable: Path) -> bool:
    try:
        with executable.open("rb") as stream, \
                mmap.mmap(stream.fileno(), 0, access=mmap.ACCESS_READ) as image:
            return image.find(LIBTEST_MARKER) >= 0
    except (OSError, ValueError):
        return False


def per_test_plan(executable: str, arguments: list[str],
                  environment: dict[str, str]) -> PerTestPlan | None:
    """Builds a per-test execution plan for a Cargo test target, or returns `None` to run libtest as
    one process when unsupported options prevent exact reproduction.
    """

    path = Path(executable)
    if (
        (path.parent.name != "deps" and not _is_cargo_build_out_dir(path.parent))
        or not CARGO_TEST_EXECUTABLE.fullmatch(path.name)
    ):
        return None
    selection: list[str] = []
    each: list[str] = []
    workers = None
    remaining = iter(arguments)
    for argument in remaining:
        option, equals, value = argument.partition("=")
        if argument in ("--exact", "--exclude-should-panic"):
            selection.append(argument)
        elif argument in ("--ignored", "--include-ignored"):
            selection.append(argument)
            each.append(argument)
        elif argument in ("--nocapture", "--show-output"):
            each.append(argument)
        elif option in ("--skip", "--test-threads", "--color"):
            if not equals:
                value = next(remaining, None)
                if value is None:
                    return None
            if option == "--skip":
                selection += ["--skip", value]
            elif option == "--color":
                each.append(f"--color={value}")
            elif value.isascii() and value.isdigit() and int(value) >= 1:
                workers = int(value)
            else:
                return None
        elif argument.startswith("-"):
            return None
        else:
            selection.append(argument)
    if workers is None:
        declared = environment.get("RUST_TEST_THREADS", "")
        workers = (int(declared) if declared.isascii() and declared.isdigit() and int(declared) >= 1
                   else len(os.sched_getaffinity(0)))
    if not links_libtest(path):
        return None
    return PerTestPlan(tuple(selection), tuple(each), workers)


class ListingFailed(Exception):
    def __init__(self, status: int, output: str):
        super().__init__(f"the test executable could not list its tests (status {status})")
        self.status = status
        self.output = output


def listed_tests(executable: str, arguments: tuple[str, ...], directories: PrivateDirectories,
                 environment: dict[str, str]) -> list[str]:

    lines: list[str] = []
    with private_test_home(directories, environment) as isolated:
        execution = supervise([executable, *arguments, "--list", "--format", "terse"],
                              environment=isolated, output=lines.append)
    if execution.preceding_error is not None:
        raise execution.preceding_error
    if execution.exit_code != 0:
        raise ListingFailed(execution.exit_code, "".join(lines))
    names = []
    for line in "".join(lines).splitlines():
        name, separator, kind = line.rpartition(": ")
        if separator and kind in ("test", "bench"):
            names.append(name)
    return names


#: How a test's process moves itself into its own cgroup before it becomes
#: the test, as a job's first process does (SDScheduler's delegated cgroup wrapper).
#: A move the kernel refuses leaves the test where it is, unmeasured.
ENTER_TEST_CGROUP = '{ echo 0 >"$1/cgroup.procs"; } 2>/dev/null; shift; exec "$@"'  # atomic-write: exempt a cgroup's kernel cgroup.procs file, written in place by design
TEST_CGROUP_PREFIX = "test-"
LARGEST_TESTS_NAMED = 5
#: Per-test `memory.max` ceiling (2 GiB; reclaims page cache, then `memory.oom.group` kills the
#: tree). Sized from 18,354 Rust Test Jobs (max 1,221 MiB, 99.9% <= 412 MiB, ~4% variance; a
#: 2B-frame runaway hit 35 GiB).
TEST_MEMORY_CEILING_BYTES = 2 * 1024 ** 3
#: A test that genuinely needs more, by its exact name, with its own ceiling,
#: named here once someone has looked at what it holds. None needs one today.
TEST_MEMORY_CEILINGS: dict[str, int] = {}
#: Where a test is told which cgroup is its own, so that a sealed test leaves
#: that ceiling to the kernel (`seeddesk_test_seal::admission::OWN_CGROUP_ENV`).
OWN_CGROUP_ENV = "SEEDDESK_TEST_OWN_CGROUP"


class TestCgroups:
    """Gives each test a cgroup under `TEST_CGROUP_ENV` so `memory.peak` counts its tree once
    (tmpfs/home files stay charged until home removal) and `memory.max` isolates runaways;
    unmeasured fallback if absent.
    """

    def __init__(self, parent: str | None):
        self.parent: Path | None = None
        self.made = 0
        #: Cgroups a process outliving its test still held when it ended.
        self.left: list[Path] = []
        if parent:
            path = Path(parent)
            try:
                if "memory" in (path / "cgroup.subtree_control").read_text(encoding="ascii").split():
                    self.parent = path
            except (OSError, UnicodeDecodeError):
                pass

    def make(self, *, required: bool = False) -> Path | None:

        if self.parent is None:
            return None
        path = self.parent / f"{TEST_CGROUP_PREFIX}{self.made}"
        self.made += 1
        try:
            os.mkdir(path, 0o755)
        except OSError:
            if required:
                raise
            return None
        return path

    @staticmethod
    def limit(path: Path | None, name: str) -> int | None:

        if path is None:
            return None
        ceiling = TEST_MEMORY_CEILINGS.get(name, TEST_MEMORY_CEILING_BYTES)
        for file, value in (("memory.max", ceiling), ("memory.oom.group", 1)):
            try:
                # The kernel makes these files with the cgroup; never create one.
                descriptor = os.open(path / file, os.O_WRONLY | os.O_CLOEXEC)  # atomic-write: exempt a cgroup's kernel memory files, written in place by design
                try:
                    os.write(descriptor, f"{value}\n".encode("ascii"))
                finally:
                    os.close(descriptor)
            except OSError:
                if file == "memory.max":
                    return None
        return ceiling

    @staticmethod
    def reached(path: Path | None) -> bool:
        """Whether the kernel ended the test at its own ceiling: the cgroup
        reached it (`oom`) and lost a process there (`oom_kill`)."""

        if path is None:
            return False
        events = {}
        with suppress(OSError, UnicodeDecodeError):
            for line in (path / "memory.events").read_text(encoding="ascii").splitlines():
                name, _, count = line.partition(" ")
                if count.strip().isdigit():
                    events[name] = int(count)
        return events.get("oom", 0) > 0 and events.get("oom_kill", 0) > 0

    @staticmethod
    def command(path: Path | None, command: list[str]) -> list[str]:
        if path is None:
            return command
        return ["/bin/sh", "-c", ENTER_TEST_CGROUP, "enter-test-cgroup", os.fspath(path), *command]

    @staticmethod
    def peak(path: Path | None) -> int | None:
        """The most memory the test's cgroup held. None where it was never
        entered, which a group that held nothing at all says."""

        if path is None:
            return None
        try:
            value = (path / "memory.peak").read_text(encoding="ascii").strip()
        except (OSError, UnicodeDecodeError):
            return None
        if not value.isdigit() or int(value) == 0:
            return None
        # `file` counts files in a memory-backed filesystem too (`shmem`),
        # which the kernel cannot take back: only the rest is page cache.
        counts = {}
        with suppress(OSError, UnicodeDecodeError):
            for line in (path / "memory.stat").read_text(encoding="ascii").splitlines():
                name, _, count = line.partition(" ")
                if name in ("file", "shmem") and count.strip().isdigit():
                    counts[name] = int(count)
        return max(0, int(value) - max(0, counts.get("file", 0) - counts.get("shmem", 0)))

    def remove(self, path: Path | None) -> None:
        if path is None:
            return
        try:
            os.rmdir(path)
        except FileNotFoundError:
            pass
        except OSError:
            self.left.append(path)

    def close(self) -> None:
        """Remove what escaped descendants held, once they are retired; the
        pool removes whatever still remains with the job's cgroup."""

        for path in self.left:
            with suppress(OSError):
                os.rmdir(path)
        self.left.clear()


def largest_tests(peaks: dict[str, int]) -> str:

    if not peaks:
        return ""
    ranked = sorted(peaks.items(), key=lambda item: (-item[1], item[0]))[:LARGEST_TESTS_NAMED]
    lines = "".join(f"    {peak / (1 << 20):9.1f} MiB  {name}\n" for name, peak in ranked)
    return ("\nmemory: the tests that held the most, each with every process it started:\n" + lines)


@dataclass(eq=False)
class TestProcess:
    name: str
    process: subprocess.Popen
    pidfd: int
    home: Path
    cgroup: Path | None = None
    memory_ceiling: int | None = None
    ceiling_reached: bool = False
    memory_peak: int | None = None
    reader: threading.Thread | None = None
    started: bool = False
    result: dict | None = None
    exit_status: int | None = None
    output_closed: bool = False
    started_at: float = 0.0
    usage: object = None
    elapsed_seconds: float = 0.0
    cpu_seconds: float = 0.0
    filesystem: persistent_fs.FixtureService | None = None


def outcome_record(test: TestProcess) -> dict:
    """What the test's own process reported, held to how that process ended."""

    status = test.exit_status
    ended = (f"was killed by signal {-status}" if status is not None and status < 0
             else f"exited with status {status}")
    record = test.result
    if test.filesystem is not None and test.filesystem.failure:
        return {"type": "test", "event": "failed", "name": test.name,
                "stdout": "Persistent filesystem fixture: " + test.filesystem.failure + "\n"}
    if test.ceiling_reached and test.memory_ceiling is not None:
        held = "" if test.memory_peak is None else f"; it held at most {test.memory_peak / (1 << 20):.0f} MiB"
        detail = (f"Test {test.name} reached its memory ceiling of {test.memory_ceiling / (1 << 20):.0f} MiB, "
                  f"every process it started counted, and the kernel ended it with all of them{held}. "
                  "Find what held that much; a test that genuinely needs more is named with its own "
                  "ceiling in TEST_MEMORY_CEILINGS (scripts/rust_test_runtime.py).\n")
        stdout = record.get("stdout") if record is not None else None
        return {"type": "test", "event": "failed", "name": test.name,
                "stdout": (stdout if isinstance(stdout, str) else "") + detail}
    if status is not None and status < 0:
        try:
            named = signal.Signals(-status).name
        except ValueError:
            named = f"signal {-status}"
        detail = (f"Test {test.name} ended by {named} ({-status}) after "
                  f"{test.elapsed_seconds:.2f}s elapsed and {test.cpu_seconds:.2f}s CPU "
                  "in its observed process tree; this is signal termination, not an assertion failure.\n")
        stdout = record.get("stdout") if record is not None else None
        return {"type": "test", "event": "failed", "name": test.name,
                "stdout": (stdout if isinstance(stdout, str) else "") + detail}
    if record is None:
        detail = f"The test's process {ended} before it reported a result.\n"
    elif status != 0 and record.get("event") != "failed":
        detail = f"The test reported {record.get('event')}, but its process then {ended}.\n"
    else:
        return record
    stdout = record.get("stdout") if record is not None else None
    return {"type": "test", "event": "failed", "name": test.name,
            "stdout": (stdout if isinstance(stdout, str) else "") + detail}


def run_per_test(executable: str, plan: PerTestPlan, directories: PrivateDirectories,
                 environment: dict[str, str], observer, capabilities=None,
                 cgroups: TestCgroups | None = None,
                 filesystems: persistent_fs.Filesystems | None = None) -> int:
    cancellation = current_cancellation()
    cgroups = TestCgroups(None) if cgroups is None else cgroups
    try:
        selected = listed_tests(executable, plan.selection, directories, environment)
        filtered_out = (len(listed_tests(executable, (), directories, environment)) - len(selected)
                        if plan.selection else 0)
    except ListingFailed as error:
        print(error.output, end="", flush=True)
        print(error, file=sys.stderr, flush=True)
        return error.status
    from test_capabilities import rust_selection
    selected = rust_selection(selected, environment, observer, capabilities=capabilities)
    if not selected:
        print("The Rust job executed no test; every selected test was skipped or the selection was empty.",
              file=sys.stderr, flush=True)
        return 1
    print(f"\nrunning {len(selected)} test{'' if len(selected) == 1 else 's'}", flush=True)
    child_environment = dict(environment, RUSTC_BOOTSTRAP=LIBTEST_JSON_BOOTSTRAP)
    events: queue.SimpleQueue = queue.SimpleQueue()
    wake_reader, wake_writer = os.pipe2(os.O_CLOEXEC | os.O_NONBLOCK)
    pending = deque(selected)
    running: dict[int, TestProcess] = {}
    ended: list[TestProcess] = []
    readers: list[TestProcess] = []
    # Each test's home until it is removed: when its test is reported, or,
    # while something it started may still write there, once the run's last
    # descendant is retired.
    homes_left: list[Path] = []
    outcomes: Counter = Counter()
    failures: list[str] = []
    peaks: dict[str, int] = {}
    began = time.monotonic()
    lifetime = ExitStack()

    def wake() -> None:
        try:
            os.write(wake_writer, b"x")
        except BlockingIOError:
            pass

    def forward(test: TestProcess) -> None:
        try:
            # Keep the existing line presentation, but observe every byte:
            # a healthy child can write partial lines for a long time.
            decoder = io.IncrementalNewlineDecoder(
                codecs.getincrementaldecoder("utf-8")("replace"), translate=True)
            pending = ""
            while chunk := test.process.stdout.buffer.read1(65536):
                events.put((test, ""))  # output activity, including an unfinished line
                pending += decoder.decode(chunk)
                while "\n" in pending:
                    line, _, pending = pending.partition("\n")
                    events.put((test, line + "\n"))
                wake()
            pending += decoder.decode(b"", final=True)
            if pending:
                events.put((test, pending))
                wake()
        finally:
            # A binary holds more tests than a process may hold descriptors:
            # each test's output is let go the moment it ends.
            test.process.stdout.close()
            events.put((test, None))
            wake()

    def start(name: str) -> None:
        with cancellation.defer():
            home = directories.make()
            homes_left.append(home)
            cgroup = cgroups.make()
            ceiling = cgroups.limit(cgroup, name)
            test_environment = home_environment(child_environment, home, directories.root)
            filesystem = None if filesystems is None else persistent_fs.FixtureService(filesystems)
            if filesystem is not None:
                test_environment[persistent_fs.REQUEST_ENV] = str(filesystem.child.fileno())
            if ceiling is not None:
                test_environment[OWN_CGROUP_ENV] = os.fspath(cgroup)
            # Inheritable descriptors stay inherited, exactly as the whole
            # executable's run inherited them.
            try:
                from compiler_cache import inherited_descriptors
                descriptors = inherited_descriptors()
                if filesystem is not None:
                    descriptors += (filesystem.child.fileno(),)
                process = subprocess.Popen(
                    cgroups.command(cgroup, [executable, *plan.each, "--exact", name, "--test-threads=1",
                                             *LIBTEST_JSON]),
                    env=test_environment, pass_fds=descriptors,
                    stdout=subprocess.PIPE, text=True, encoding="utf-8", errors="replace",
                )
            except BaseException:
                if filesystem is not None:
                    filesystem.close()
                cgroups.remove(cgroup)
                raise
            if filesystem is not None:
                filesystem.child.close()
            test = TestProcess(name, process, os.pidfd_open(process.pid), home, cgroup, ceiling)
            test.filesystem = filesystem
            running[process.pid] = test
            test.reader = threading.Thread(target=forward, args=(test,), daemon=True,
                                           name="seeddesk-test-output")
            readers.append(test)
            test.reader.start()

    def handle(test: TestProcess, line: str | None) -> None:
        if line is None:
            test.output_closed = True
            return
        text, record = libtest_record(line)
        if record is None:
            print(line, end="", flush=True)
            return
        if text:
            print(text, flush=True)
        if record.get("type") == "suite":
            return
        if record.get("type") == "test" and record.get("name") == test.name:
            event = record.get("event")
            if event == "started" and not test.started:
                test.started = True
                test.started_at = time.monotonic()
                if observer is not None:
                    observer.observe(record)
            elif event in ("ok", "failed", "ignored") and test.result is None:
                test.result = record
            return
        print(line, end="", flush=True)

    def finish(test: TestProcess) -> None:
        record = outcome_record(test)
        if test.memory_peak is not None:
            peaks[test.name] = test.memory_peak
        if observer is not None:
            if not test.started:
                observer.observe({"type": "test", "event": "started", "name": test.name})
            observer.observe(record if test.memory_peak is None
                             else dict(record, memory_peak_bytes=test.memory_peak))
        event = record["event"]
        outcomes[event] += 1
        print(f"test {test.name} ... {'FAILED' if event == 'failed' else event}", flush=True)
        if event == "failed":
            failures.append(test.name)
        stdout = record.get("stdout")
        if isinstance(stdout, str) and stdout and (event == "failed" or "--show-output" in plan.each):
            print(stdout, end="" if stdout.endswith("\n") else "\n", flush=True)
        # A binary holds more tests than a run should keep the files of. A
        # descendant that escaped the test may still be writing here; what it
        # writes is removed with the rest once it is retired.
        with cancellation.defer():
            try:
                remove_tree(test.home)
                homes_left.remove(test.home)
            except OSError:
                pass

    def drain() -> None:
        while True:
            try:
                test, line = events.get_nowait()
            except queue.Empty:
                return
            handle(test, line)

    try:
        with cancellation.defer():
            lifetime.enter_context(subreaper())
            lifetime.enter_context(descendant_scope())
        while pending or running or ended:
            cancellation.checkpoint()
            while pending and len(running) < plan.workers:
                start(pending.popleft())
            waiting = select.poll()
            waiting.register(wake_reader, select.POLLIN)
            for test in running.values():
                waiting.register(test.pidfd, select.POLLIN)
                if test.filesystem is not None and test.filesystem.server.fileno() >= 0:
                    waiting.register(test.filesystem.server, select.POLLIN)
            waiting.poll(IDLE_WAKE_SECONDS * 1000)
            try:
                while os.read(wake_reader, 4096):
                    pass
            except BlockingIOError:
                pass
            drain()
            for pid, test in list(running.items()):
                with cancellation.defer():
                    if test.filesystem is not None:
                        test.filesystem.serve()
                        test.filesystem.check()
                        if test.filesystem.failure:
                            _kill_tree(pid)
                    waited, status, usage = os.wait4(pid, os.WNOHANG)
                    if waited:
                        test.usage = usage
                        test.cpu_seconds = usage.ru_utime + usage.ru_stime
                        test.elapsed_seconds = time.monotonic() - test.started_at if test.started_at else 0.0
                        test.exit_status = os.waitstatus_to_exitcode(status)
                        test.process.returncode = test.exit_status
                        test.memory_peak = cgroups.peak(test.cgroup)
                        test.ceiling_reached = cgroups.reached(test.cgroup)
                        cgroups.remove(test.cgroup)
                        del running[pid]
                        os.close(test.pidfd)
                        ended.append(test)
                        if test.filesystem is not None:
                            test.filesystem.check()
                            test.filesystem.close()
            drain()
            for test in [test for test in ended if test.result is not None or test.output_closed]:
                ended.remove(test)
                finish(test)
            if ended and not pending and not running:
                # Only escaped descendants still hold these tests' output open
                # without a result; retiring them is what ends that output.
                with cancellation.defer():
                    reap_descendants(set())
            with cancellation.defer():
                reap_exited_children(set(running))
    finally:
        with cancellation.defer():
            for pid, test in running.items():
                _kill_tree(pid)
                _, status, usage = os.wait4(pid, 0)
                test.exit_status = os.waitstatus_to_exitcode(status)
                test.process.returncode = test.exit_status
                test.memory_peak = cgroups.peak(test.cgroup)
                test.ceiling_reached = cgroups.reached(test.cgroup)
                cgroups.remove(test.cgroup)
                test.cpu_seconds = usage.ru_utime + usage.ru_stime
                test.elapsed_seconds = time.monotonic() - test.started_at if test.started_at else 0.0
                if test.exit_status < 0:
                    print(outcome_record(test)["stdout"], end="", flush=True)
                os.close(test.pidfd)
            lifetime.close()
            for test in readers:
                test.reader.join()
                if test.filesystem is not None:
                    test.filesystem.close()
            drain()
            os.close(wake_reader)
            os.close(wake_writer)
            for home in homes_left:
                remove_tree(home)
            cgroups.close()
    print(largest_tests(peaks), end="", flush=True)
    if failures:
        print("\nfailures:", flush=True)
        for name in failures:
            print(f"    {name}", flush=True)
        print(flush=True)
        report_contention_seed(environment)
    verdict = "FAILED" if failures else "ok"
    print(f"\ntest result: {verdict}. {outcomes['ok']} passed; {outcomes['failed']} failed; "
          f"{outcomes['ignored']} ignored; 0 measured; {filtered_out} filtered out; "
          f"finished in {time.monotonic() - began:.2f}s\n", flush=True)
    return LIBTEST_FAILED if failures else 0


def run_whole(executable: str, arguments: list[str], directories: PrivateDirectories,
              environment: dict[str, str], observer, capabilities=None) -> int:

    if "--list" not in arguments:
        import test_capabilities
        from app_test_capabilities import runtime_policy
        policy = runtime_policy(ROOT, environment.get("CARGO_MANIFEST_DIR"))
        if test_capabilities.rust_declarations(policy, environment):
            # libtest's --exact applies to --skip as well as positive filters.
            # Resolve filters first so a capability skip never removes a test
            # whose name merely contains the skipped test's name.
            selected = listed_tests(executable, tuple(arguments), directories, environment)
            retained = test_capabilities.rust_selection(selected, environment, observer, policy=policy,
                                                         capabilities=capabilities)
            if not retained:
                print("The Rust job executed no test; every selected test was skipped.", file=sys.stderr)
                return 1
            if retained != selected:
                arguments = exact_selection_arguments(arguments, retained)

    active_tests: dict[str, float] = {}

    def output(line: str) -> None:
        text, record = libtest_record(line)
        if record is None:
            print(line, end="", flush=True)
            return
        if text:
            print(text, flush=True)
        if record.get("type") == "test" and isinstance(record.get("name"), str):
            if record.get("event") == "started":
                active_tests[record["name"]] = time.monotonic()
            elif record.get("event") in ("ok", "failed", "ignored"):
                active_tests.pop(record["name"], None)
        observer.observe(record)
        if record.get("type") == "test" and isinstance(record.get("name"), str):
            if record.get("event") in ("ok", "failed", "ignored"):
                event = record["event"]
                print(f"test {record['name']} ... {'FAILED' if event == 'failed' else event}",
                      flush=True)
                if record.get("stdout"):
                    print(record["stdout"], flush=True)
            return
        print(line, end="", flush=True)

    command = [executable, *arguments]
    if observer is not None:
        command += LIBTEST_JSON
        environment = dict(environment, RUSTC_BOOTSTRAP=LIBTEST_JSON_BOOTSTRAP)
    with private_test_home(directories, environment) as isolated:
        execution = supervise(
            command, environment=isolated,
            output=output if observer is not None else None,
        )
    if execution.returncode is not None and execution.returncode < 0:
        number = -execution.returncode
        try:
            named = signal.Signals(number).name
        except ValueError:
            named = f"signal {number}"
        ended = execution.completion_observed_monotonic or execution.cleanup_finished_monotonic
        elapsed = max(0, ended - execution.started_monotonic)
        cpu = execution.usage.ru_utime + execution.usage.ru_stime
        print(f"The shared test executable ended by {named} ({number}) after {elapsed:.2f}s "
              f"elapsed and {cpu:.2f}s accounted CPU. This is signal termination, not an assertion failure. "
              "CPU cannot be attributed to an individual test in this invocation.", flush=True)
        for name, began in active_tests.items():
            print(f"Test {name} was still running ({max(0, ended - began):.2f}s elapsed).", flush=True)
        if not active_tests:
            print("The shared invocation supplied no active test identity.", flush=True)
    if execution.preceding_error is not None:
        raise execution.preceding_error
    if execution.exit_code != 0 and "--list" not in arguments:
        report_contention_seed(environment)
    return execution.exit_code


def exact_selection_arguments(arguments: list[str], retained: list[str]) -> list[str]:
    """Replace only libtest selection, preserving execution options."""
    from test_capabilities import CapabilityError

    options = []
    remaining = iter(arguments)
    for argument in remaining:
        option, equals, _value = argument.partition("=")
        if option == "--skip":
            if not equals:
                next(remaining)
        elif option in ("--test-threads", "--color", "--format", "--logfile", "--shuffle-seed", "-Z"):
            options.append(argument)
            if not equals:
                options.append(next(remaining))
        elif argument in ("--exact",):
            continue
        elif argument in ("--ignored", "--include-ignored", "--exclude-should-panic", "--nocapture", "--show-output",
                          "--quiet", "-q", "--report-time", "--ensure-time", "--shuffle"):
            options.append(argument)
        elif argument.startswith("-"):
            raise CapabilityError(f"cannot apply capability skips with unsupported libtest option {argument}")
    return ["--exact", *retained, *options]


@cancellation_boundary
def run(arguments: list[str]) -> int:
    from test_capabilities import initialize_reports, consume_runner_context, CapabilityHostUnavailable
    # Before anything is made or started: every test process and what it makes
    # gets the job's mask, whoever started this runtime.
    os.umask(WORLD_UMASK)
    initialize_reports()
    capabilities, condition = consume_runner_context()
    if not arguments:
        print("the Rust test runtime received no test executable", file=sys.stderr)
        return 2
    executable, *test_arguments = arguments
    listing = "--list" in test_arguments
    progress_directory = os.environ.get(PROGRESS_ENV) if not listing else None
    observer = None
    status = 1
    try:
        if condition:
            raise CapabilityHostUnavailable(condition)
        if progress_directory:
            progress_through_descriptor()
            from gate_test_progress import RustObserver
            observer = RustObserver(executable)
        environment = world_environment(os.environ)
        for name in OBSERVER_ENVIRONMENT:
            environment.pop(name, None)
        for name in tuple(environment):
            if name.startswith("CARGO_TARGET_") and name.endswith("_RUNNER"):
                environment.pop(name)
        environment[CONTENTION_SEED_ENV] = contention_seed(environment)
        # Only test children inherit this marker; runner planning and probes
        # still select the real host. Identity fixtures work in child readers.
        environment["SEEDDESK_TEST_FIXTURE_IDENTITIES"] = "1"
        from test_capabilities import rust_target
        environment["SEEDDESK_RUST_TEST_TARGET"] = rust_target(executable, environment)
        if drivers := software_vulkan_drivers(environment):
            environment["VK_DRIVER_FILES"] = os.pathsep.join(drivers)
            for name in ("VK_ICD_FILENAMES", "VK_ADD_DRIVER_FILES"):
                environment.pop(name, None)
        plan = None if listing else per_test_plan(executable, test_arguments, environment)
        with private_root(environment) as directories:
            filesystems = persistent_fs.runtime_filesystems(ROOT, environment) if plan is not None else None
            try:
                writes = write_plan(executable, environment, directories.root)
                if filesystems is not None and filesystems.path is not None:
                    writes = WritePlan(writes.read_only, writes.writable,
                                       (*writes.withheld, filesystems.path), writes.temporary)
                enter_write_plan(writes, filesystems)
            except WritesUnrestricted as error:
                print(f"The Rust test runtime runs no test with the checkout writable, and cannot make "
                      f"it read-only for {executable}: {error}", file=sys.stderr, flush=True)
                if filesystems is not None:
                    filesystems.close()
                return 2
            try:
                if plan is None:
                    status = run_whole(executable, test_arguments, directories, environment, observer,
                                       capabilities=capabilities)
                else:
                    status = run_per_test(executable, plan, directories, environment, observer,
                                          capabilities=capabilities, filesystems=filesystems,
                                          cgroups=TestCgroups(os.environ.get(TEST_CGROUP_ENV)))
            finally:
                with current_cancellation().defer():
                    if filesystems is not None:
                        filesystems.close()
        return status
    except CapabilityHostUnavailable as error:
        print('SeedDesk host unusable: ' + str(error), file=sys.stderr)
        status = 78
        return 78
    finally:
        with current_cancellation().defer():
            if observer is not None:
                observer.close(status == 0 and not current_cancellation().signal_number)


if __name__ == "__main__":
    enter_namespace_profile()
    raise SystemExit(command_main(run, sys.argv[1:]))
