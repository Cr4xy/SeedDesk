#!/usr/bin/env python3
"""Hand no interrupted incremental compilation on to the next authoritative build.

Explicit debug diagnostics and isolated compiler fixtures may compile
incrementally; routine acceptance uses non-incremental release targets. Cancelling
a diagnostic, judging a host unusable, a process-control signal and a SeedDesk
restart all kill a Cargo process tree wherever it stands, which can be rustc in
the middle of an incremental session. rustc never loads such a session again:
`tests/vm/test_incremental_interruption.py` kills it in analysis, in code
generation and while linking, and the next build is always right. This guard
is cheap insurance on top of that evidence, not the repair of an observed
fault.

Every guarded Cargo run first records an owner marker in its target, naming
this process by PID and start ticks and the profile directory it compiles
into. The marker is removed when Cargo returns on its own, whatever its exit
status, so a marker whose process is gone names a run that was killed. The next
guarded run in that target takes Cargo's own build-directory lock, so no Cargo
compiles in that profile directory while it works, and deletes the incremental
state of every crate holding a `-working` session directory, which is what an
interrupted rustc leaves behind. When that directory holds anything rustc does
not keep there, it deletes the whole incremental directory instead. Only then
does it start its own Cargo, with incremental compilation on.
"""

from __future__ import annotations

import argparse
from contextlib import contextmanager
from itertools import islice
import json
import os
from pathlib import Path
import re
import secrets
import shutil
import stat
import sys
from typing import Iterator

from lock_context import (
    LockMode,
    LockPurpose,
    describe_context,
    held_flock,
    publish_exclusive_context,
    read_context,
)
from process_scope import command_main, supervise


SCHEMA = 1
OWNERS_LEAF = "seeddesk-incremental-owners"
MARKER_SUFFIX = ".owner.json"
PENDING_PREFIX = ".pending-"
TRASH_LEAF = "trash"
REPAIR_RECORD_SUFFIX = ".repair-lock.json"
CARGO_LOCK_LEAF = ".cargo-lock"
MAXIMUM_MARKER_BYTES = 4096
MAXIMUM_OWNER_ENTRIES = 4096
MAXIMUM_INCREMENTAL_ENTRIES = 65536
PROFILE_NAME = re.compile(r"[A-Za-z0-9_-]{1,64}\Z")


class GuardError(RuntimeError):
    """Incremental state could not be judged or repaired safely."""


class UnreadableState(Exception):
    """The incremental directory does not have the shape rustc gives it."""


def _process_state(pid: int) -> tuple[str, int, int]:
    """One process's scheduler state, start ticks and owner, read together."""
    directory = Path("/proc") / str(pid)
    owner = directory.stat().st_uid
    text = (directory / "stat").read_text(encoding="utf-8")
    terminator = text.rfind(") ")
    fields = text[terminator + 2 :].split() if terminator >= 0 else []
    if len(fields) <= 19:
        raise ValueError("process stat is incomplete")
    return fields[0], int(fields[19]), owner


def process_identity(pid: int) -> dict[str, int]:
    _, start_ticks, owner = _process_state(pid)
    return {"pid": pid, "start_ticks": start_ticks, "uid": owner}


def owner_is_live(record: dict[str, object]) -> bool:
    """Whether the process a marker names still runs: PID reuse and zombies do not."""
    try:
        state, start_ticks, owner = _process_state(int(record["pid"]))
    except (OSError, ValueError, KeyError, TypeError):
        return False
    return (
        state not in ("Z", "X", "x")
        and start_ticks == record["start_ticks"]
        and owner == record["uid"]
    )


def _open_regular(path: Path, flags: int, mode: int = 0o600) -> int:
    descriptor = os.open(path, flags | os.O_CLOEXEC | os.O_NOFOLLOW, mode)
    metadata = os.fstat(descriptor)
    if not stat.S_ISREG(metadata.st_mode) or metadata.st_uid != os.geteuid():
        os.close(descriptor)
        raise GuardError(f"{path} is not a regular file owned by this user")
    return descriptor


def _owners_directory(target: Path) -> Path:
    owners = target / OWNERS_LEAF
    owners.mkdir(mode=0o700, parents=True, exist_ok=True)
    metadata = owners.lstat()
    if not stat.S_ISDIR(metadata.st_mode) or metadata.st_uid != os.geteuid():
        raise GuardError(f"{owners} is not a directory owned by this user")
    return owners


def write_marker(owners: Path, profile: str) -> Path:
    """Publish this process as an owner; the marker appears only when complete."""
    identity = process_identity(os.getpid())
    record = {"schema": SCHEMA, **identity, "profile": profile}
    nonce = secrets.token_hex(16)
    pending = owners / f"{PENDING_PREFIX}{identity['pid']}-{identity['start_ticks']}-{nonce}"
    marker = owners / f"{nonce}{MARKER_SUFFIX}"
    descriptor = _open_regular(pending, os.O_WRONLY | os.O_CREAT | os.O_EXCL)
    try:
        try:
            contents = json.dumps(record, sort_keys=True).encode("utf-8")
            while contents:
                contents = contents[os.write(descriptor, contents) :]
        finally:
            os.close(descriptor)
        os.rename(pending, marker)
    except BaseException:
        pending.unlink(missing_ok=True)
        raise
    return marker


def read_marker(path: Path) -> dict[str, object] | None:
    """A complete marker, or None when it cannot be one this guard wrote."""
    try:
        descriptor = os.open(path, os.O_RDONLY | os.O_CLOEXEC | os.O_NOFOLLOW)
    except OSError:
        return None
    try:
        if not stat.S_ISREG(os.fstat(descriptor).st_mode):
            return None
        contents = os.read(descriptor, MAXIMUM_MARKER_BYTES + 1)
    finally:
        os.close(descriptor)
    try:
        record = json.loads(contents)
    except (ValueError, UnicodeDecodeError):
        return None
    if (
        not isinstance(record, dict)
        or set(record) != {"schema", "pid", "start_ticks", "uid", "profile"}
        or record["schema"] != SCHEMA
        or not all(
            type(record[field]) is int and record[field] >= 0
            for field in ("pid", "start_ticks", "uid")
        )
        or not isinstance(record["profile"], str)
        or PROFILE_NAME.fullmatch(record["profile"]) is None
    ):
        return None
    return record


def _pending_is_live(name: str) -> bool:
    pid, _, rest = name[len(PENDING_PREFIX) :].partition("-")
    start_ticks, _, _ = rest.partition("-")
    try:
        state, observed_ticks, owner = _process_state(int(pid))
    except (OSError, ValueError):
        return False
    return (
        state not in ("Z", "X", "x")
        and str(observed_ticks) == start_ticks
        and owner == os.geteuid()
    )


def stale_markers(owners: Path, profile: str) -> dict[str, list[Path]]:
    """
    Group markers from killed runs by profile; unreadable markers belong to no live run and are
    repaired under the invoking profile.
    Pending markers whose writer died never started Cargo and are simply removed.
    """
    entries = list(islice(owners.iterdir(), MAXIMUM_OWNER_ENTRIES + 1))
    if len(entries) > MAXIMUM_OWNER_ENTRIES:
        raise GuardError(f"{owners} holds more entries than any set of live runs")
    stale: dict[str, list[Path]] = {}
    for entry in entries:
        if entry.name.startswith(PENDING_PREFIX):
            if not _pending_is_live(entry.name):
                entry.unlink(missing_ok=True)
        elif entry.name.endswith(MARKER_SUFFIX):
            record = read_marker(entry)
            if record is None:
                stale.setdefault(profile, []).append(entry)
            elif not owner_is_live(record):
                stale.setdefault(str(record["profile"]), []).append(entry)
    return stale


def interrupted_crates(incremental: Path) -> list[Path]:
    """The crate directories in which some rustc never finished its session."""
    crates = []
    try:
        if not stat.S_ISDIR(incremental.lstat().st_mode):
            raise UnreadableState
        entries = list(islice(incremental.iterdir(), MAXIMUM_INCREMENTAL_ENTRIES + 1))
        if len(entries) > MAXIMUM_INCREMENTAL_ENTRIES:
            raise UnreadableState
        for crate in entries:
            if not stat.S_ISDIR(crate.lstat().st_mode):
                raise UnreadableState
            if any(
                session.name.startswith("s-") and session.name.endswith("-working")
                for session in crate.iterdir()
            ):
                crates.append(crate)
    except OSError as error:
        raise UnreadableState from error
    return crates


def _remove(path: Path) -> None:
    if stat.S_ISDIR(path.lstat().st_mode):
        shutil.rmtree(path)
    else:
        path.unlink()


def purge(incremental: Path, trash: Path) -> list[str]:
    """Move interrupted crates (or all of incremental) out via one atomic rename each into `trash`
    before deleting, so an interruption leaves only trash and never half a crate.
    """
    trash.mkdir(mode=0o700, exist_ok=True)
    for leftover in list(trash.iterdir()):
        _remove(leftover)
    try:
        crates = interrupted_crates(incremental)
    except UnreadableState:
        crates = None
    removed = []
    if crates is None:
        os.rename(incremental, trash / f"{secrets.token_hex(8)}-{incremental.name}")
        removed.append(f"all of {incremental.name}")
    else:
        for crate in crates:
            os.rename(crate, trash / f"{secrets.token_hex(8)}-{crate.name}")
            removed.append(crate.name)
    for entry in list(trash.iterdir()):
        _remove(entry)
    return removed


@contextmanager
def cargo_build_directory_lock(profile_directory: Path, record: Path) -> Iterator[None]:
    """
    Hold `.cargo-lock` exclusively to block/drain all Cargo builds/tests in this profile (older
    Cargo takes it exclusive, newer shared).
    Cargo writes no record of its own, so repair writes its record beside markers—never inside
    `.cargo-lock`—and clears it before release.
    """
    descriptor = _open_regular(
        profile_directory / CARGO_LOCK_LEAF, os.O_RDWR | os.O_CREAT, 0o644
    )
    try:
        purpose = LockPurpose.ACCEPTANCE_BUILD_LANE_CLEANUP

        def announce_wait() -> None:
            try:
                context = read_context(record)
            except (OSError, ValueError):
                context = None
            published = (
                "Published acquisition: " + describe_context(context)
                if context is not None
                else "No repair has published an acquisition record, and Cargo "
                "publishes none for its own builds."
            )
            print(
                f"Waiting for Cargo's lock on {profile_directory} to remove incremental "
                f"state an interrupted build left. Requested purpose={purpose.value}. "
                + published,
                file=sys.stderr,
                flush=True,
            )

        # Leaving unlocks explicitly, so a child another thread is starting
        # cannot hold every Cargo off until its exec.
        with held_flock(descriptor, LockMode.EXCLUSIVE, purpose=purpose, on_wait=announce_wait):
            record_descriptor = _open_regular(record, os.O_RDWR | os.O_CREAT)
            try:
                publish_exclusive_context(record_descriptor, purpose)
                try:
                    yield
                finally:
                    os.ftruncate(record_descriptor, 0)
            finally:
                os.close(record_descriptor)
    finally:
        os.close(descriptor)


def repair(target: Path, owners: Path, stale: dict[str, list[Path]]) -> None:
    for profile, markers in sorted(stale.items()):
        incremental = target / profile / "incremental"
        if os.path.lexists(incremental):
            with cargo_build_directory_lock(
                target / profile, owners / f"{profile}{REPAIR_RECORD_SUFFIX}"
            ):
                # Under the lock every -working session belongs to a rustc
                # whose Cargo is gone, so a sibling that repaired first while
                # this one waited leaves nothing here that is not debris.
                removed = purge(incremental, owners / TRASH_LEAF)
            if removed:
                print(
                    f"Removed the incremental state an interrupted build left in "
                    f"{target / profile}: {', '.join(sorted(removed))}.",
                    file=sys.stderr,
                    flush=True,
                )
        for marker in markers:
            marker.unlink(missing_ok=True)


def run(target: Path, profile: str, command: list[str]) -> int:
    owners = _owners_directory(target)
    stale = stale_markers(owners, profile)
    if stale:
        repair(target, owners, stale)
    marker = write_marker(owners, profile)
    # Inherited descriptors pass to Cargo untouched. A cancellation kills the
    # Cargo tree and leaves the marker for the next run, like any kill would.
    execution = supervise(command)
    if execution.termination == "spawn_failed" or (
        execution.termination == "exited"
        and execution.returncode is not None
        and execution.returncode >= 0
    ):
        marker.unlink(missing_ok=True)
    return execution.exit_code


def main(arguments: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--target-directory", required=True, type=Path)
    parser.add_argument("--profile-directory", required=True)
    parser.add_argument("command", nargs=argparse.REMAINDER)
    options = parser.parse_args(arguments)
    command = options.command[1:] if options.command[:1] == ["--"] else options.command
    if not command:
        parser.error("the guard needs a Cargo command after --")
    if not options.target_directory.is_absolute():
        parser.error("the Cargo target directory must be absolute")
    if PROFILE_NAME.fullmatch(options.profile_directory) is None:
        parser.error("the Cargo profile directory must be one plain name")
    try:
        return run(options.target_directory, options.profile_directory, command)
    except (GuardError, OSError) as error:
        detail = error.strerror if isinstance(error, OSError) and error.strerror else error
        print(
            "Cargo was not started, because the record of interrupted builds in "
            f"its target could not be kept or acted on: {detail}",
            file=sys.stderr,
            flush=True,
        )
        return 1


if __name__ == "__main__":
    raise SystemExit(command_main(main))
