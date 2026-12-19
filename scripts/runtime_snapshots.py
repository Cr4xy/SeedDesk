#!/usr/bin/env python3
"""Publishes hard-linked immutable VM runtime snapshots under `target/seeddesk-vm-runtimes/` so
concurrent checkout builds never mix build IDs; `pin` holds a shared flock inherited across execve
while retirement skips pinned runs and base compositions preserve `current-mutator`.
"""

from __future__ import annotations

import errno
import json
import os
from pathlib import Path
import shutil
import stat
import sys
import time
from typing import Iterable, Mapping, NoReturn

sys.path.insert(0, os.fspath(Path(__file__).resolve().parent))

import build_identity  # noqa: E402
import runtime_assets  # noqa: E402
from lock_context import (  # noqa: E402
    LockMode,
    LockPurpose,
    acquire_flock,
    publish_holder_set_member,
    release_flock,
)
import atomic_file

SNAPSHOTS = "seeddesk-vm-runtimes"
CURRENT = "current"
#: Only a complete composition moves this pointer. A base composition can
#: finish later without replacing the fault Mutator its consumers need.
MUTATOR_CURRENT = "current-mutator"
CURRENT_POINTERS = (CURRENT, MUTATOR_CURRENT)
#: The only cases that launch the fault Mutator. Other Mutator cases and the
#: full-mode conversation chain launch production. Keep this declaration in
#: sync with a new fault consumer's dependency, never substitute production.
FAULT_MUTATOR_CASES = frozenset(("lifecycle", "window-control-cancellation"))
#: The file a run holds shared, and a retirement takes exclusively.
PIN = "pin"
#: What a published runtime records about itself; written last.
RECORD = "runtime.json"
RECORD_SCHEMA = 1
ENVIRONMENT = "SEEDDESK_VM_RUNTIME"
PRODUCTION_OPTION = "--production-release-directory"
FAULT_OPTION = "--fault-release-directory"
VARIANTS = ("production", "fault")
FAULT_SUFFIX = "-fault"
#: How often `pin` looks again when the runtime it found was retired before
#: it could hold it. Each retry needs a whole publication in between.
PIN_ATTEMPTS = 16
MAX_RECORD_BYTES = 64 * 1024


class SnapshotError(RuntimeError):
    """A runtime that cannot be published or pinned, with the reason."""


def fault_mutator_required(modes: Iterable[str], cases: Iterable[str]) -> bool:
    cases = tuple(cases)
    return "mutator" in modes and (not cases or bool(FAULT_MUTATOR_CASES.intersection(cases)))


def snapshot_root(production: Path) -> Path:

    return production.resolve().parent / SNAPSHOTS


#: What `scripts/run-vm-layer.sh` names in both release directories besides
#: the declared runtime executables and application payloads it lists.
PRODUCTION_FIXED = ("seeddesk", "seeddeskctl", "seeddesk-desktop", "seeddesk-renderer", "Xwayland", "sdscheduler",
                    "seeddesk_vm_wayland_probe", "seeddesk_vm_shutdown_probe", "seeddesk_vm_mutator_seed")
FAULT_FIXED = ("seeddesk", "seeddeskctl", "seeddesk-desktop", "seeddesk-renderer")
APP_PREFIX = "seeddesk-app-"
CATALOG = "seeddesk-app-catalog"


def declared_runtime_names(names: Iterable[str]) -> tuple[str, ...]:
    """Select runtime components, app payloads, and data from named outputs; interactive plans pass
    frozen artifact names instead of a release directory, so both routes share this declaration to
    exclude build tools.
    """
    from runtime_components import ROOT_WORKSPACE_COMPONENTS

    declared = {name for component in ROOT_WORKSPACE_COMPONENTS.values() for name in component}
    declared.update((CATALOG, *(asset.name for asset in runtime_assets.ASSETS)))
    return tuple(name for name in dict.fromkeys(names)
                 if name in declared or name.startswith(APP_PREFIX))


def run_inputs(production: Path, fault: Path) -> dict[str, tuple[str, ...]]:
    """Select guest inputs from release directories (excluding build tools); app payloads share
    normal bytes across variants while other executables need fault twins, omitting missing files
    for the run to report.
    """

    def present(directory: Path, names: Iterable[str]) -> tuple[str, ...]:
        found = []
        for name in dict.fromkeys(names):
            try:
                metadata = (directory / name).lstat()
            except FileNotFoundError:
                continue
            if stat.S_ISREG(metadata.st_mode) and metadata.st_mode & 0o111:
                found.append(name)
        return tuple(found)

    listed = present(production, sorted(declared_runtime_names(
        entry.name for entry in production.iterdir())))
    return {
        "production": present(production, (*PRODUCTION_FIXED, *listed)),
        "fault": present(fault, (*FAULT_FIXED, *(
            name for name in listed
            if name not in ("seeddesk-desktop", "seeddesk-renderer") and not runtime_assets.names((name,))
            and (not name.startswith(APP_PREFIX) or name == CATALOG)
        ))),
    }


def application_names(directory: Path) -> tuple[str, ...]:
    """Declared application executables beside a desktop for launch and staging, using VM
    packaging's inventory so build tools and data assets are excluded even when transport modes mark
    them executable.
    """

    return tuple(name for name in run_inputs(directory, directory)["production"]
                 if name.startswith("seeddesk-") and name not in ("seeddesk-desktop", "seeddesk-renderer")
                 and not runtime_assets.names((name,)))


def carried_identity(path: Path) -> str | None:
    """Return `path`'s build identity, None if it has no slot (e.g. X server, scripts), or
    `unidentified-build` if its slot is empty.
    """

    with open(path, "rb") as stream:
        if stream.read(len(build_identity.ELF_MAGIC)) != build_identity.ELF_MAGIC:
            return None
    try:
        return build_identity.read_build_id(path)
    except build_identity.NoBuildIdentitySlot:
        return None


def link_or_copy(source: Path, destination: Path) -> None:
    metadata = source.lstat()
    if not stat.S_ISREG(metadata.st_mode) or not metadata.st_mode & 0o111:
        raise SnapshotError(f"{source} is not an executable regular file")
    try:
        os.link(source, destination, follow_symlinks=False)
    except OSError as error:
        if error.errno != errno.EXDEV:
            raise
        # A fault target on another filesystem than `target` cannot be
        # linked; its few executables are copied instead.
        shutil.copy2(source, destination, follow_symlinks=False)


def publish(
    production: Path,
    fault: Path,
    build_id: str | None,
    names: Mapping[str, Iterable[str]],
    report=print,
    *,
    fault_overrides: Mapping[str, Path] | None = None,
) -> Path:
    """Publish a consistent runtime snapshot where production binaries carry `build_id` and fault
    binaries carry `build_id` + fault suffix (or the first carried identity when None for reused
    focused builds); caller must hold both release-build locks.
    """

    if build_id is not None and not build_identity.plausible_build_id(build_id):
        raise SnapshotError(f"{build_id!r} is not spelled like a build identity")
    fault_overrides = dict(fault_overrides or {})
    names = {variant: tuple(names[variant]) for variant in VARIANTS}
    if not set(fault_overrides) <= set(names["fault"]):
        raise SnapshotError("fault runtime overrides name an artifact outside the composition")
    complete_mutator = "seeddesk-mutator" in names["fault"] and "seeddesk-mutator" not in fault_overrides
    currents = CURRENT_POINTERS if complete_mutator else (CURRENT,)
    root = snapshot_root(production)
    root.mkdir(parents=True, exist_ok=True)
    # A publication is serialized by the release-build lock, so a hidden
    # entry here is what an interrupted one left behind.
    for leftover in root.iterdir():
        if not leftover.name.startswith("."):
            continue
        if leftover.is_symlink():
            leftover.unlink(missing_ok=True)
        else:
            shutil.rmtree(leftover, ignore_errors=True)
    for leaf in currents:
        current = root / leaf
        if current.exists() and not current.is_symlink():
            # A copied checkout carries the link as the directory it named.
            shutil.rmtree(current)
    kept = holding(root, production, fault, build_id, names, fault_overrides=fault_overrides,
                   current=MUTATOR_CURRENT if complete_mutator else CURRENT)
    if kept is not None:
        # Nothing was rebuilt since: new runs keep staging the same files.
        retire(root, keep=kept.name)
        return kept
    partial = root / f".partial-{os.getpid()}-{time.time_ns()}"
    try:
        for variant, directory in zip(VARIANTS, (production, fault)):
            (partial / variant).mkdir(parents=True)
            for executable in names[variant]:
                linked = partial / variant / executable
                source = (fault_overrides.get(executable, directory / executable)
                          if variant == "fault" else directory / executable)
                link_or_copy(source, linked)
                # What is checked is the linked file itself: the bytes
                # every run of this runtime stages.
                carried = carried_identity(linked)
                if carried is None:
                    continue
                if carried == build_identity.UNIDENTIFIED_BUILD_ID:
                    raise SnapshotError(
                        f"{directory / executable} was never stamped with a build identity: "
                        f"the runtime in {directory} is not one finished build, so it was not "
                        "published for VM runs"
                    )
                if build_id is None:
                    build_id = carried if variant == "production" else carried.removesuffix(FAULT_SUFFIX)
                expected = build_id if variant == "production" else f"{build_id}{FAULT_SUFFIX}"
                if carried != expected:
                    raise SnapshotError(
                        f"{directory / executable} carries build identity {carried!r}, not "
                        f"{expected!r}: the runtime in {directory} is not one finished build, "
                        "so it was not published for VM runs"
                    )
        name = f"{build_id or 'unidentified'}-{time.time_ns()}"
        (partial / PIN).touch(mode=0o600)
        record = {
            "schema": RECORD_SCHEMA,
            "build_id": build_id,
            "production": os.fspath(production.resolve()),
            "fault": os.fspath(fault.resolve()),
            "fault_mutator": complete_mutator,
        }
        atomic_file.write_text(partial / RECORD, json.dumps(record, sort_keys=True) + "\n")
        os.rename(partial, root / name)
    except BaseException:
        shutil.rmtree(partial, ignore_errors=True)
        raise
    for leaf in currents:
        pointer = root / f".{leaf}.{os.getpid()}"
        pointer.unlink(missing_ok=True)
        os.symlink(name, pointer)
        os.replace(pointer, root / leaf)
    report(f"Published the runtime of {build_id or 'an unidentified build'} for VM runs.")
    retire(root, keep=name)
    return root / name


def holding(
    root: Path, production: Path, fault: Path, build_id: str | None,
    names: Mapping[str, tuple[str, ...]],
    *, fault_overrides: Mapping[str, Path] | None = None, current: str = CURRENT,
) -> Path | None:
    """The current runtime, when it holds exactly these files of these
    release directories, as `build_id` when one is named: the same inodes,
    so the same bytes."""

    try:
        snapshot = root / os.readlink(root / current)
        record = read_record(snapshot)
    except (OSError, SnapshotError):
        return None
    if record is None or (record.get("production"), record.get("fault")) != (
            os.fspath(production.resolve()), os.fspath(fault.resolve())):
        return None
    if build_id is not None and record.get("build_id") != build_id:
        return None
    for variant, directory in zip(VARIANTS, (production, fault)):
        try:
            if sorted(path.name for path in (snapshot / variant).iterdir()) != sorted(names[variant]):
                return None
            for name in names[variant]:
                original = ((fault_overrides or {}).get(name, directory / name)
                            if variant == "fault" else directory / name)
                published, source = (snapshot / variant / name).lstat(), original.lstat()
                if (published.st_dev, published.st_ino) != (source.st_dev, source.st_ino):
                    return None
        except OSError:
            return None
    return snapshot


def retire(root: Path, keep: str) -> None:
    """Retire unheld runtimes except `keep` and both current pointers' targets."""

    kept = {keep}
    for leaf in CURRENT_POINTERS:
        try:
            kept.add(os.readlink(root / leaf))
        except FileNotFoundError:
            pass
    for entry in root.iterdir():
        if entry.name in kept or entry.name.startswith(".") or entry.is_symlink():
            continue
        try:
            descriptor = os.open(entry / PIN, os.O_RDONLY | os.O_CLOEXEC | os.O_NOFOLLOW)
        except FileNotFoundError:
            descriptor = None
        held = False
        try:
            if descriptor is not None:
                held = acquire_flock(
                    descriptor, LockMode.EXCLUSIVE, blocking=False, purpose=LockPurpose.VM_RUNTIME_RETIRE
                )
                if not held:
                    continue
            # Renamed first, so a run that looks it up from here on finds it
            # gone and pins the current runtime instead.
            retired = root / f".{entry.name}.retired"
            os.rename(entry, retired)
            shutil.rmtree(retired, ignore_errors=True)
        finally:
            if descriptor is not None:
                try:
                    if held:
                        # No child keeps a retirement: unlock rather than
                        # leave it held by one another thread is starting.
                        release_flock(descriptor)
                finally:
                    os.close(descriptor)


def read_record(snapshot: Path) -> dict[str, object] | None:
    try:
        with open(snapshot / RECORD, "rb") as stream:
            record = json.loads(stream.read(MAX_RECORD_BYTES + 1))
    except FileNotFoundError:
        return None
    if not isinstance(record, dict) or record.get("schema") != RECORD_SCHEMA:
        raise SnapshotError(f"{snapshot / RECORD} is not a published runtime's record")
    return record


def release_directories(command: list[str]) -> tuple[str | None, str | None]:

    found: dict[str, str] = {}
    for option, value in zip(command, command[1:]):
        if option in (PRODUCTION_OPTION, FAULT_OPTION):
            found.setdefault(option, value)
    return found.get(PRODUCTION_OPTION), found.get(FAULT_OPTION)


def pin(command: list[str]) -> NoReturn:
    """Hold the current runtime for `command`'s lifetime and run it."""

    production, fault = release_directories(command[1:])
    if not production or not fault:
        # The run itself says which argument it lacks.
        os.execve(command[0], command, {**os.environ, ENVIRONMENT: ""})
    root = snapshot_root(Path(production))
    required = fault_mutator_required(
        (value for option, value in zip(command, command[1:]) if option == "--mode"),
        (value for option, value in zip(command, command[1:]) if option == "--case"))
    current = MUTATOR_CURRENT if required else CURRENT
    wanted = (os.fspath(Path(production).resolve()), os.fspath(Path(fault).resolve()))
    for _attempt in range(PIN_ATTEMPTS):
        try:
            name = os.readlink(root / current)
        except FileNotFoundError:
            job = "build-runtime-fault-mutator" if required else "build-runtime-fault"
            raise SnapshotError(
                f"no finished {'fault-Mutator ' if required else ''}runtime has been published from {production}: "
                f"a VM run stages only a runtime a build finished; build one with `make job ID={job}`, "
                "or run the case through `make test-vm`"
            ) from None
        snapshot = root / name
        try:
            descriptor = os.open(snapshot / PIN, os.O_RDONLY | os.O_CLOEXEC | os.O_NOFOLLOW)
        except FileNotFoundError:
            continue
        acquire_flock(descriptor, LockMode.SHARED, blocking=True, purpose=LockPurpose.VM_RUNTIME_PIN)
        record = read_record(snapshot)
        if record is None:
            # Retired between the lookup and the lock.
            try:
                release_flock(descriptor)
            finally:
                os.close(descriptor)
            continue
        if (record.get("production"), record.get("fault")) != wanted:
            raise SnapshotError(
                f"the runtime published in {root} was built into {record.get('production')} and "
                f"{record.get('fault')}, not the release directories this run names"
            )
        if required and record.get("fault_mutator") is not True:
            raise SnapshotError("this case needs the fault Mutator; build build-runtime-fault-mutator")
        # The run keeps the published record for as long as it holds the
        # lock: this process becomes the run, so the record names it. The
        # pin is the run's own from here on and ends only when its last
        # inherited descriptor closes, so nothing here ever unlocks it.
        publish_holder_set_member(snapshot / PIN, LockPurpose.VM_RUNTIME_PIN, LockMode.SHARED)
        os.set_inheritable(descriptor, True)
        print(f"This run stages the finished runtime of {record.get('build_id') or 'an unidentified build'}.",
              flush=True)
        os.execve(command[0], command, {**os.environ, ENVIRONMENT: os.fspath(snapshot)})
    raise SnapshotError(f"the runtime published in {root} kept being replaced before this run could hold it")


def main(argv: list[str]) -> int:
    if len(argv) == 2 and argv[0] == "applications":
        try:
            print(" ".join(application_names(Path(argv[1]))))
            return 0
        except OSError as error:
            print(f"The runtime applications cannot be listed: {error}", file=sys.stderr)
            return 1
    if len(argv) < 3 or argv[0] != "pin" or argv[1] != "--":
        print("usage: runtime_snapshots.py applications DIRECTORY\n"
              "       runtime_snapshots.py pin -- COMMAND [ARGUMENT...]", file=sys.stderr)
        return 2
    try:
        pin(argv[2:])
    except (SnapshotError, OSError) as error:
        print(f"The VM run cannot start: {error}", file=sys.stderr)
        return 1


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
