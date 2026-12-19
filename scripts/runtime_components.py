#!/usr/bin/env python3
"""The runtime a gate hands over and a VM job boots, composed from its components.

    runtime_components.py reuse JOB
    runtime_components.py fault JOB
    runtime_components.py compose
    runtime_components.py compose-fault

The runtime is made of components, each built by a Test Job of its own:

- `build-runtime-root`: the broker, controller, recorder and the two VM probe
  binaries;
- `build-runtime-merge-manager`: the merge-manager daemon, a package of its own;
- `build-runtime-desktop`: the desktop generation and its session bus holder;
- `build-runtime-mutator`: the Mutator;
- `build-xserver`: SeedDesk's own pinned X server;
- `build-app-<id>`: each repository app's release payload.

Those are the production executables, compiled exactly as the manifests say,
into `target/release`. Their fault executables — the same binary names with
the test-only fault features on, which VM fault cases, headless sessions and
the merge manager's harness run — come from checked builds instead
(`FAULT_EXECUTABLES`): the root package's and the desktop generation's
all-features test builds, which link those executables for their integration
tests anyway, and `build-rust-mutator-fault` and
`build-rust-merge-manager-fault`, checked builds of the Mutator and the
merge-manager daemon, whose tests link none. Each of those jobs runs `fault JOB` after compiling or
restoring: it copies the job's executables into
`.artifacts/fault-target/release`, stamps the fault build identity
(`<identity>-fault`) into them, which compresses their line tables, and checks
that each carries the markers of the test-only features it is built with. They
are compiled under the checked-test policy (`scripts/cargo.sh
--fault-executables`): debug assertions and overflow checks on, no link-time
optimization, line tables kept, the manifest's `panic = "abort"`.
The focused runtime `make test-vm` builds without a gate takes its fault
executables from the same jobs (`scripts/fault_runtime.py`).

`build-runtime` runs `compose`: the release runtime, which is what a passing
gate hands over and every launcher installs. It stages every app's payload
beside the release outputs, builds the application catalog executable from the
apps' manifests (the catalog is no component: it describes all of them), and
checks that every executable of it is there and carries this checkout's build
identity. No fault executable is part of it, because nothing a gate hands over
reads one — Try freezes `target/release` and a landing keeps it — so a gate
that runs no VM job compiles no fault executable for its hand-over.

`build-runtime-fault` runs `compose-fault --without-mutator`, for VM jobs
that use no fault Mutator. `build-runtime-fault-mutator` runs `compose-fault`
for its two VM consumers and the bundle `make vm-build` makes. Each lays its fault executables over that release
runtime, stamps the catalog's fault twin, checks that every fault executable
carries this checkout's fault identity, and publishes both variants as the
runtime VM runs stage (`scripts/runtime_snapshots.py`).

`reuse JOB` is how a component job takes its outputs from the host-wide
runtime component store (`scripts/component_store.py`) instead of building
them. `SEEDDESK_COMPONENT_STORE` names the store. When it keeps an entry for
the job's key at this checkout's HEAD, each output is copied into the place
the job's own build would leave it, after its digest was checked against the
entry, with this checkout's build identity stamped into it — and, into an
app's payload, this checkout's identity as its shared build identity too (the
SeedDesk revision whose shared crates it holds, `scripts/build_identity.py`),
because the entry may have been kept at another commit. `reuse` exits 0
when it did that and 1 when it did not, saying why, and the job's command then
builds the component itself. A checkout with uncommitted changes never reuses
anything: no commit's key describes it.

A run that took its outputs leaves `component-reuse.json` beside its log
(`SEEDDESK_JOB_OUTPUT_DIRECTORY`), which `reused` reads, so that whoever ran it
tells the Test Worker Pool it was a restoration, measured as `<job>:restore`
like a restored checked test build: a copy that takes a third of a second and
no sampled memory must never stand in for the compilation the next checkout
without an entry runs. Previously, it did, and an app build measured at
1.2 GiB over 900 runs was planned at the 16 GiB a build never measured gets,
because its last run had been a copy.

The apps of the asset repositories the trusted host names (`scripts/app_location.py`)
are components too: their `build-app-<id>` jobs take and keep payloads in the
store like any other, stamped with the revision of the repository each app is
checked out in and, as their shared build identity, with this checkout's, and
one whose repository has uncommitted changes neither takes nor keeps anything. The runtime `compose` assembles is SeedDesk's own and never
holds a repository's app; such an app is installed into the user layer beside
it instead.

`deposit` is the other half, and only the job gate calls it, in a gate or in
the build-only hand-over `make vm-build` runs (`test_job_gate.py build`): once
a component job passed at a clean commit, the gate keeps the outputs it left under
that job's key, so that every other checkout whose job has the same key takes
them instead of compiling them again. An output that carries another build
identity than the gated commit's is never kept, nor one whose shared build
identity is another than this checkout's: something other than this gate's
build left it.
"""

from __future__ import annotations

import argparse
from collections.abc import Iterable, Iterator, Mapping
from contextlib import ExitStack, contextmanager, suppress
from dataclasses import dataclass
import json
import hashlib
import secrets
import os
from pathlib import Path
import stat
import shutil
import subprocess
import sys

SCRIPTS = Path(__file__).resolve().parent
if os.fspath(SCRIPTS) not in sys.path:
    sys.path.insert(0, os.fspath(SCRIPTS))

import component_store
import diagnostic_app_failures  # noqa: E402
import build_identity  # noqa: E402
import build_inputs  # noqa: E402
import production_build_inputs  # noqa: E402
import runtime_assets  # noqa: E402
from process_scope import command_main  # noqa: E402


PRODUCTION_RELEASE = Path("target") / "release"
FAULT_RELEASE = Path(".artifacts") / "fault-target" / "release"
#: Lock file for each release dir: scripts/release-builds.py holds production, while fault
#: publication and composition hold both. Root workspace builds stamp every binary in
#: target/release, so writers must hold this lock or stamping could replace newer files with older
#: ones.
RELEASE_LOCK_LEAF = ".seeddesk-release-build.lock"
FAULT_SUFFIX = "-fault"
PROBE_TIMEOUT_SECONDS = 30.0
READ_BLOCK_BYTES = 1024 * 1024

#: The job that composes the release runtime a gate hands over (`compose`),
#: and the one that lays the fault executables over it for VM runs
#: (`compose-fault`).
RUNTIME_JOB = "build-runtime"
FAULT_RUNTIME_JOB = "build-runtime-fault"
MUTATOR_FAULT_RUNTIME_JOB = "build-runtime-fault-mutator"
MUTATOR_FAULT_BUILD = "build-rust-mutator-fault"
X_SERVER_JOB = "build-xserver"
X_SERVER_OUTPUT = "Xwayland"
SDSCHEDULER_JOB = "build-sdscheduler"
SDSCHEDULER_OUTPUT = "sdscheduler"
APP_JOB_PREFIX = "build-app-"
APP_OUTPUT_PREFIX = "seeddesk-app-"
CATALOG_OUTPUT = "seeddesk-app-catalog"
DESKTOP_OUTPUT = "seeddesk-desktop"
RENDERER_OUTPUT = "seeddesk-renderer"
#: Where a run's output directory is, as the job runner gives every job
#: (`test_job_runner.OUTPUT_ENVIRONMENT`), and what a reuse leaves there.
OUTPUT_ENVIRONMENT = "SEEDDESK_JOB_OUTPUT_DIRECTORY"
REUSE_REPORT = "component-reuse.json"
#: Precomputed component job keys handed to a focused VM run so it can reuse
#: matching entries from `SEEDDESK_COMPONENT_STORE_READ_ONLY` without querying
#: SDScheduler from inside a sandboxed job.
GIVEN_KEYS_ENVIRONMENT = "SEEDDESK_RUNTIME_COMPONENT_KEYS"

#: Root workspace release executables per job (matches scripts/release-builds.py
#: COMPONENT_ARTIFACTS). Excludes the catalog binary, which compose builds from all app manifests.
ROOT_WORKSPACE_COMPONENTS: Mapping[str, tuple[str, ...]] = {
    "build-runtime-root": (
        "seeddesk",
        "seeddeskctl",
        "seeddesk-recorder",
        "seeddesk_vm_wayland_probe",
        "seeddesk_vm_shutdown_probe",
    ),
    "build-runtime-desktop": ("seeddesk-desktop", "seeddesk-session-bus-holder"),
    "build-runtime-renderer": ("seeddesk-renderer",),
    "build-runtime-mutator": ("seeddesk-mutator", "seeddesk_vm_mutator_seed"),
    "build-runtime-merge-manager": ("seeddesk-merge-manager",),
}


# These helpers instrument nothing. Fault runtimes use the production bytes
# with the consuming runtime's fault identity, without compiling them again.
PRODUCTION_FAULT_COPIES: tuple[str, ...] = ("seeddesk-renderer", "seeddesk_vm_mutator_seed")


@dataclass(frozen=True)
class FaultBuild:
    """A checked build whose executables are the runtime's fault executables:
    the record `scripts/test_job_rust.py build` writes for it, whose target
    holds them in `release/`, and their names."""

    record: str
    names: tuple[str, ...]


#: The fault executables, by the checked build job that compiles them. Every
#: root workspace executable of the runtime has its fault twin here.
FAULT_EXECUTABLES: Mapping[str, FaultBuild] = {
    "build-rust-root-all-features": FaultBuild("root-all-features", ROOT_WORKSPACE_COMPONENTS["build-runtime-root"]),
    "build-rust-desktop-all-features": FaultBuild(
        "desktop-all-features", ROOT_WORKSPACE_COMPONENTS["build-runtime-desktop"]),
    "build-rust-mutator-fault": FaultBuild("mutator-fault", ("seeddesk-mutator",)),
    "build-rust-merge-manager-fault": FaultBuild(
        "merge-manager-fault", ROOT_WORKSPACE_COMPONENTS["build-runtime-merge-manager"]),
}

# Marker prefix (<crate>/<feature>; via test_only_feature_marker! in
# crates/seeddesk-core/src/test_only_features.rs). Checked post-link because Cargo feature
# unification or forwarding can leak features silently: release-builds.py rejects any marker, while
# fault builds require every expected marker.
TEST_ONLY_MARKER = b"SEEDDESK-TEST-ONLY-FEATURE:"
TEST_ONLY_NAME_BYTES = 128
TEST_ONLY_NAME_CHARACTERS = frozenset(b"abcdefghijklmnopqrstuvwxyz0123456789-_/")
# Root and merge-manager forward test-only features to seeddesk-core, so all-features builds carry
# core markers (including seeded lock contention). Desktop all-features requests core's mocked
# clock, gets seed-gated lock contention via dev-deps, and defines its own fault injection.
ROOT_TEST_ONLY_FEATURES = (
    "seeddesk-core/fault-injection",
    "seeddesk-core/harness-clock",
    "seeddesk-core/lock-contention",
)
GENERATION_TEST_ONLY_FEATURES = (
    "seeddesk-core/harness-clock",
    "seeddesk-core/lock-contention",
    "seeddesk-desktop/fault-injection",
)
DESKTOP_TEST_ONLY_FEATURES = (
    *GENERATION_TEST_ONLY_FEATURES,
    "seeddesk-private-bus/fault-injection",
    "seeddesk-portal-service/fault-injection",
    "seeddesk-shell-status/fault-injection",
)
SESSION_BUS_HOLDER_TEST_ONLY_FEATURES = (
    *GENERATION_TEST_ONLY_FEATURES,
    "seeddesk-private-bus/fault-injection",
    "seeddesk-storage-services/fault-injection",
)
# What each fault executable is built with, and therefore must carry. A fault
# executable without its markers means the production check would not see the
# feature either, so it fails the build as surely as a production leak.
FAULT_TEST_ONLY_FEATURES: Mapping[str, tuple[str, ...]] = {
    "seeddesk-mutator": (
        "seeddesk-mutator/fault-injection",
        "seeddesk-mutator-backend/fault-injection",
    ),
    "seeddesk-desktop": DESKTOP_TEST_ONLY_FEATURES,
    "seeddesk-session-bus-holder": SESSION_BUS_HOLDER_TEST_ONLY_FEATURES,
    "seeddesk": ROOT_TEST_ONLY_FEATURES,
    "seeddeskctl": ROOT_TEST_ONLY_FEATURES,
    "seeddesk-recorder": ROOT_TEST_ONLY_FEATURES,
    "seeddesk-merge-manager": ROOT_TEST_ONLY_FEATURES,
    "seeddesk_vm_wayland_probe": ROOT_TEST_ONLY_FEATURES,
    "seeddesk_vm_shutdown_probe": ROOT_TEST_ONLY_FEATURES,
}
#: Where `scripts/test_job_rust.py build` keeps a build's record.
RUST_RECORDS = Path("target") / "test-jobs" / "rust"


class ComponentError(RuntimeError):
    """A runtime component or its record is not what it must be."""


class NotReused(RuntimeError):
    """Why a component job builds instead of taking the store's outputs."""




@dataclass(frozen=True)
class Component:
    """Component job and its production executables under target/release. App payloads stay in the
    app's own Cargo target (where reuse also places them) until staged; fault binaries live in
    FAULT_EXECUTABLES instead.
    """

    job: str
    production: tuple[str, ...]
    stamped: bool = True
    app: object | None = None

    def outputs(self) -> tuple[tuple[str, str], ...]:
        return tuple(("production", name) for name in self.production)


def load_apps(root: Path) -> tuple:
    import app_catalog

    try:
        return app_catalog.load_catalog(root)
    except app_catalog.CatalogError as error:
        raise ComponentError(f"the repository app catalog cannot be read: {error}") from error


def load_repository_apps(root: Path) -> tuple:
    """The apps of the asset repositories the host names: components of their
    own, never part of the runtime `compose` assembles."""

    import app_catalog

    try:
        return app_catalog.load_repository_apps(root)
    except app_catalog.CatalogError as error:
        raise ComponentError(f"the apps of the named asset repositories cannot be read: {error}") from error


def runtime_components(apps: Iterable) -> dict[str, Component]:

    components = {job: Component(job, names) for job, names in ROOT_WORKSPACE_COMPONENTS.items()}
    components[X_SERVER_JOB] = Component(X_SERVER_JOB, (X_SERVER_OUTPUT,), stamped=False)
    components[SDSCHEDULER_JOB] = Component(SDSCHEDULER_JOB, (SDSCHEDULER_OUTPUT,), stamped=False)
    for app in apps:
        job = f"{APP_JOB_PREFIX}{app.identifier}"
        components[job] = Component(job, (f"{APP_OUTPUT_PREFIX}{app.identifier}",), app=app)
    return components


def component(root: Path, job: str) -> Component:

    if job in ROOT_WORKSPACE_COMPONENTS or job in (X_SERVER_JOB, SDSCHEDULER_JOB):
        return runtime_components(())[job]
    if job.startswith(APP_JOB_PREFIX):
        found = runtime_components((*load_apps(root), *load_repository_apps(root))).get(job)
        if found is not None:
            return found
        raise ComponentError(f"{job} builds no app of this checkout's catalog")
    raise ComponentError(f"{job} is no runtime component job")


def checkout_location(root: Path, item: Component, variant: str, name: str) -> Path:

    if item.app is not None:
        import app_catalog

        return app_catalog.app_artifact(root / "target", item.app)
    return runtime_location(root, variant, name)


def runtime_location(root: Path, variant: str, name: str) -> Path:

    return root / (PRODUCTION_RELEASE if variant == "production" else FAULT_RELEASE) / name


def is_component(job: str) -> bool:
    """Whether `job` names a runtime component job, by its name alone."""

    return job in ROOT_WORKSPACE_COMPONENTS or job in (X_SERVER_JOB, SDSCHEDULER_JOB) or job.startswith(APP_JOB_PREFIX)




def git_text(root: Path, *arguments: str) -> str:
    completed = subprocess.run(
        ["git", "-C", os.fspath(root), *arguments],
        capture_output=True, text=True, check=False,
        env={**os.environ, "GIT_OPTIONAL_LOCKS": "0"},
    )
    if completed.returncode != 0:
        raise ComponentError(f"git {' '.join(arguments[:2])} failed: {completed.stderr.strip()[-500:]}")
    return completed.stdout


def checkout_state(root: Path) -> tuple[str, bool]:
    """HEAD and whether the checkout is clean, as every build identity reads it."""

    head = git_text(root, "rev-parse", "--verify", "HEAD^{commit}").strip()
    clean = not git_text(root, "status", "--porcelain", "--untracked-files=normal").strip()
    return head, clean


def build_id_of(head: str, clean: bool) -> str:
    return head if clean else f"{head}-dirty"


def identity_head(root: Path, item: Component, head: str) -> str:
    """The commit `item`'s outputs carry at the clean SeedDesk commit `head`:
    the revision of an asset repository's checkout for one of its apps, which
    must be clean as well."""

    import app_location

    if item.app is None or not app_location.host_repositories():
        return head
    checkout = app_location.build_identity_root(root, item.app.directory)
    if checkout == root:
        return head
    repository_head, clean = checkout_state(checkout)
    if not clean:
        raise ComponentError(f"the asset repository of {item.job} has uncommitted changes, which no commit's job "
                             "key describes")
    return repository_head


def head_keys(root: Path, head: str, jobs: Iterable[str],
              environment: Mapping[str, str] | None = None) -> dict[str, str]:
    """Output keys for jobs at head, supplied exclusively by SDScheduler. Inside a clean job run
    only its own key is read from SEEDDESK_JOB_KEY/SEEDDESK_JOB_ID (it cannot query the service);
    outside a job, SDScheduler is queried.
    """

    import gate_plan
    import sdscheduler_client as sds

    values = os.environ if environment is None else environment
    wanted = frozenset(jobs)
    own, key = values.get("SEEDDESK_JOB_ID", ""), values.get("SEEDDESK_JOB_KEY", "")
    if own and key and wanted <= {own}:
        return {own: key} if own in wanted else {}
    if sds.inside_scheduler_job(values):
        raise ComponentError(f"SDScheduler gave this run no key for {', '.join(sorted(wanted))}: only a clean run "
                             "of a job has its own key")
    try:
        return gate_plan.named_keys(root, wanted, head_tree=head)
    except gate_plan.PendingError as error:
        raise ComponentError(f"the job keys at {head[:12]} cannot be computed: {error}") from error




def write_atomically(path: Path, data: bytes, mode: int) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    temporary = path.with_name(f".{path.name}.tmp-{os.getpid()}")
    try:
        with open(temporary, "wb") as stream:  # atomic-write: exempt staged sibling; os.replace publishes it whole
            stream.write(data)
        os.chmod(temporary, mode)
        os.replace(temporary, path)
    except BaseException:
        temporary.unlink(missing_ok=True)
        raise




@contextmanager
def executable_descriptor(path: Path):
    """Pin a regular executable without reading its payload into memory."""
    try:
        descriptor = os.open(path, os.O_RDONLY | os.O_CLOEXEC | os.O_NOFOLLOW | os.O_NONBLOCK)
    except OSError as error:
        raise ComponentError(f"{path} cannot be opened: {error}") from error
    try:
        metadata = os.fstat(descriptor)
        if not stat.S_ISREG(metadata.st_mode) or metadata.st_mode & 0o111 == 0:
            raise ComponentError(f"{path} is not an executable regular file")
        yield descriptor, metadata
    finally:
        os.close(descriptor)


def executable_chunks(descriptor: int, before, path: Path, expected: str | None = None):
    """Read one pinned image; finish its source checks before publication."""
    offset = 0
    digest = hashlib.sha256()
    while block := os.pread(descriptor, READ_BLOCK_BYTES, offset):
        digest.update(block)
        offset += len(block)
        yield block
    # A VM run of this checkout may link or unlink the file meanwhile, which moves no byte.
    if not component_store.same_bytes(before, os.fstat(descriptor)) or offset != before.st_size:
        raise ComponentError(f"{path} changed while its output was read")
    if expected is not None and digest.hexdigest() != expected:
        raise ComponentError(f"{path} changed before its output was kept")


def read_executable(path: Path) -> bytes:
    """Compatibility bytes API, admitted against current memory headroom."""
    result = bytearray()
    try:
        with executable_descriptor(path) as (descriptor, metadata):
            component_store.admit_memory(metadata.st_size)
            for block in executable_chunks(descriptor, metadata, path):
                component_store.admit_memory(len(result) + len(block))
                result.extend(block)
    except component_store.StoreError as error:
        raise ComponentError(f"{path} cannot be hydrated: {error}") from error
    return bytes(result)


def executable_identities(descriptor: int, path: Path):
    try:
        return build_identity.descriptor_identities(descriptor, path)
    except build_identity.BuildIdentityError as error:
        raise ComponentError(str(error)) from error


def stage_output(destination: Path, source, *, identity: str | None = None, shared: str | None = None) -> Path:
    destination.parent.mkdir(parents=True, exist_ok=True)
    temporary = destination.with_name(f".{destination.name}.reuse-{secrets.token_hex(8)}")
    directory = component_store._open_directory(destination.parent)
    try:
        component_store.write_chunks(directory, temporary.name, source, 0o755)
        if identity is not None:
            descriptor = os.open(temporary.name, os.O_RDWR | os.O_CLOEXEC | os.O_NOFOLLOW, dir_fd=directory)
            try:
                build_identity.stamp_descriptor(descriptor, temporary, identity, shared)
            finally:
                os.close(descriptor)
    except BaseException:
        temporary.unlink(missing_ok=True)
        raise
    finally:
        os.close(directory)
    return temporary


def stamped(image: bytes, build_id: str, label: str, shared_build_id: str | None = None) -> bytes:
    """`image` with `build_id` in every build identity slot it reserves, and
    `shared_build_id`, when given, in every shared build identity slot it
    reserves, as `scripts/build_identity.py stamp` writes them."""

    for identity in (build_id, shared_build_id):
        if identity is not None and not build_identity.plausible_build_id(identity):
            raise ComponentError(f"{identity!r} is not spelled like a build identity")
    try:
        offsets = build_identity.slot_offsets(image, Path(label))
        shared = build_identity.shared_slot_offsets(image, Path(label))
    except build_identity.BuildIdentityError as error:
        raise ComponentError(str(error)) from error
    result = bytearray(image)
    build_identity.write_fields(result, offsets, build_id)
    if shared_build_id is not None:
        build_identity.write_fields(result, shared, shared_build_id)
    return bytes(result)


def carried_identity(image: bytes, label: str) -> str:

    try:
        offsets = build_identity.slot_offsets(image, Path(label))
    except build_identity.BuildIdentityError as error:
        raise ComponentError(str(error)) from error
    start = offsets[0] + build_identity.MARKER_BYTES
    return build_identity.field_identity(image[start:start + build_identity.FIELD_BYTES])


def carried_shared_identity(image: bytes, label: str) -> str | None:
    """The shared build identity `image` carries, or None when it reserves no
    slot for one."""

    try:
        offsets = build_identity.shared_slot_offsets(image, Path(label))
    except build_identity.BuildIdentityError as error:
        raise ComponentError(str(error)) from error
    if not offsets:
        return None
    start = offsets[0] + build_identity.MARKER_BYTES
    return build_identity.field_identity(image[start:start + build_identity.FIELD_BYTES])


def require_shared_identity(image: bytes, label: str, expected: str) -> None:

    carried = carried_shared_identity(image, label)
    if carried is not None and carried != expected:
        raise ComponentError(f"{label} carries shared build identity {carried!r}, not this checkout's "
                             f"{expected!r}")


def probe(path: Path, argument: str) -> bytes:

    from bounded_scheduler import SchedulerError, confined, run_bounded_probe

    environment = {
        "PATH": "/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin",
        "LANG": "C.UTF-8",
        "LC_ALL": "C.UTF-8",
    }
    try:
        completed = run_bounded_probe(
            confined((os.fspath(path), argument)), cwd=Path("/"), env=environment,
            timeout_seconds=PROBE_TIMEOUT_SECONDS,
            max_output_bytes=component_store.memory_available() // (8 * 32),
        )
    except (OSError, subprocess.TimeoutExpired, SchedulerError, component_store.StoreError) as error:
        raise ComponentError(f"{path} did not answer {argument}: {error}") from error
    if completed.returncode != 0:
        raise ComponentError(f"{path} refused {argument} with status {completed.returncode}")
    return completed.stdout


def require_identity(path: Path, expected: str) -> None:
    answer = probe(path, "--seeddesk-build-id").decode("utf-8", "replace").strip()
    if answer != expected:
        raise ComponentError(f"{path} answers with build identity {answer!r}, not {expected!r}")


def require_manifest(path: Path, argument: str, expected: str) -> dict:
    try:
        manifest = json.loads(probe(path, argument))
    except (ValueError, UnicodeDecodeError) as error:
        raise ComponentError(f"{path} printed no readable document for {argument}") from error
    if not isinstance(manifest, dict) or manifest.get("build_id") != expected:
        raise ComponentError(f"{path} describes another build than {expected!r}")
    return manifest


@contextmanager
def release_outputs_locked(root: Path, report=print) -> Iterator[None]:
    """Hold the release-build lock of both targets, as a release build does."""

    from lock_context import (
        LockMode,
        LockPurpose,
        acquire_flock,
        describe_lock,
        publish_exclusive_context,
        release_flock,
    )

    paths = sorted({root / "target" / RELEASE_LOCK_LEAF, root / FAULT_RELEASE.parent / RELEASE_LOCK_LEAF},
                   key=os.fspath)
    descriptors: list[int] = []
    try:
        for path in paths:
            path.parent.mkdir(parents=True, exist_ok=True)
            descriptor = os.open(path, os.O_RDWR | os.O_CREAT | os.O_CLOEXEC | os.O_NOFOLLOW, 0o600)
            descriptors.append(descriptor)
            metadata = os.fstat(descriptor)
            if not stat.S_ISREG(metadata.st_mode) or metadata.st_uid != os.geteuid():
                raise ComponentError(f"the release-build lock is not a regular file owned by this user: {path}")
            purpose = LockPurpose.ACCEPTANCE_BUILD_LANE
            if not acquire_flock(descriptor, LockMode.EXCLUSIVE, blocking=False, purpose=purpose):
                report("Waiting for a release build to finish with the shared release outputs; this continues "
                       f"automatically. Requested purpose={purpose.value}. Published acquisition: "
                       f"{describe_lock(path)}")
                acquire_flock(descriptor, LockMode.EXCLUSIVE, blocking=True, purpose=purpose)
            publish_exclusive_context(descriptor, purpose)
        yield
    finally:
        for descriptor in reversed(descriptors):
            try:
                release_flock(descriptor)
            finally:
                os.close(descriptor)




def test_only_features(path: Path, *, descriptor: int | None = None) -> frozenset[str]:
    """Return every test-only feature marker in path. Unreadable marker names are reported as
    'unreadable', never skipped, since only test-only builds emit the prefix.
    """
    overlap = len(TEST_ONLY_MARKER) + TEST_ONLY_NAME_BYTES
    found: set[str] = set()
    flags = os.O_RDONLY | getattr(os, "O_CLOEXEC", 0) | getattr(os, "O_NOFOLLOW", 0)
    owns_descriptor = descriptor is None
    if descriptor is None:
        descriptor = os.open(path, flags)
    position = 0
    try:
        # Marker starts below `limit` are complete in `window`; one after it
        # may be cut off by the block boundary and is read again with the
        # next block.
        window = b""
        while True:
            block = os.pread(descriptor, READ_BLOCK_BYTES, position)
            position += len(block)
            window += block
            limit = len(window) if not block else max(0, len(window) - overlap)
            start = window.find(TEST_ONLY_MARKER)
            while start >= 0 and start < limit:
                name_start = start + len(TEST_ONLY_MARKER)
                end = window.find(b";", name_start, name_start + TEST_ONLY_NAME_BYTES)
                name = window[name_start:end] if end > name_start else b""
                if name and all(byte in TEST_ONLY_NAME_CHARACTERS for byte in name):
                    found.add(name.decode("ascii"))
                else:
                    found.add("unreadable")
                start = window.find(TEST_ONLY_MARKER, start + 1)
            if not block:
                return frozenset(found)
            window = window[limit:]
    finally:
        if owns_descriptor:
            os.close(descriptor)


def require_fault_features(path: Path, name: str, *, descriptor: int | None = None) -> None:
    """Refuse a fault executable lacking a marker of a test-only feature it is
    built with: the production check would not see that feature either."""

    missing = sorted(set(FAULT_TEST_ONLY_FEATURES.get(name, ())) - test_only_features(path, descriptor=descriptor))
    if missing:
        raise ComponentError(
            f"fault executable {name} lacks the marker of the test-only feature {', '.join(missing)} it is "
            "built with, so the production check could not see that feature either")




def _identity(head: str, variant: str) -> str:
    return head if variant == "production" else f"{head}{FAULT_SUFFIX}"


def _reuse_stores(root: Path, environment: Mapping[str, str], public_build: bool, *,
                  allow_read_only: bool = False) -> tuple[Path, ...]:
    try:
        store = component_store.from_environment(environment)
        if store is None and allow_read_only:
            store = component_store.from_environment(
                environment, variable=component_store.READ_ONLY_STORE_ENVIRONMENT)
    except component_store.StoreError as error:
        raise NotReused(str(error)) from error
    if store is not None:
        return (store,)
    if not public_build:
        raise NotReused("no runtime component store was given to this checkout")

    state = Path(git_text(root, "rev-parse", "--path-format=absolute", "--git-common-dir").strip()) / "seeddesk"
    return (state / component_store.STORE_DIRECTORY_NAME,)


def _given_key(environment: Mapping[str, str], job: str) -> str | None:
    raw = environment.get(GIVEN_KEYS_ENVIRONMENT, "")
    if not raw:
        return None
    try:
        document = json.loads(raw)
    except ValueError:
        return None
    if not isinstance(document, dict):
        return None
    value = document.get(job)
    if isinstance(value, str) and component_store.KEY.fullmatch(value):
        return value
    return None


def _dirty_paths(root: Path) -> tuple[set[str], set[str]]:
    completed = subprocess.run(
        ["git", "-C", os.fspath(root), "status", "--porcelain=v1", "-z", "--untracked-files=all"],
        capture_output=True, check=False,
        env={**os.environ, "GIT_OPTIONAL_LOCKS": "0"},
    )
    if completed.returncode != 0:
        raise ComponentError("git status failed while inspecting dirty paths")
    tracked: set[str] = set()
    untracked: set[str] = set()
    tokens = completed.stdout.split(b"\0")
    index = 0
    while index < len(tokens):
        entry = tokens[index]
        index += 1
        if not entry:
            continue
        if len(entry) < 4 or entry[2:3] != b" ":
            raise ComponentError("malformed git status porcelain record")
        status = entry[:2].decode("ascii", "replace")
        path = entry[3:].decode("utf-8", "surrogateescape")
        if status == "??":
            untracked.add(path)
        else:
            tracked.add(path)
            if "R" in status or "C" in status:
                if index >= len(tokens):
                    raise ComponentError("truncated git status rename record")
                tracked.add(tokens[index].decode("utf-8", "surrogateescape"))
                index += 1
    return tracked, untracked


_DIRTY_GLOBAL_SENSITIVE = frozenset((
    "TestJobDefinitions.json",
    "rust-toolchain.toml",
    "Cargo.toml",
    "Cargo.lock",
))
_DIRTY_CONTAINER_PREFIXES = frozenset(("apps", "crates", "crates/apps"))


def _dirty_paths_untouched_for_job(root: Path, head: str, job: str) -> bool:
    """Fail-closed check that uncommitted edits touch no mapped input of job (used for focused reuse
    of components without compiler-input witnesses: build-xserver, build-sdscheduler, build-app-*).
    Returns False on any error or ambiguity so it rebuilds fresh.
    """
    try:
        import test_job_model

        tracked, untracked = _dirty_paths(root)
        if not tracked and not untracked:
            return True
        snapshot = test_job_model.read_snapshot(test_job_model.CommitTree(root, head))
        if snapshot.problems:
            return False
        job_files = set(test_job_model.files_by_job(snapshot).get(job, ()))
        if not job_files:
            return False
        for path in tracked | untracked:
            if (path in job_files or path in _DIRTY_GLOBAL_SENSITIVE
                    or path == "tjm.json" or path.endswith("/tjm.json")):
                return False
        if not untracked:
            return True
        watched_directories: set[str] = set()
        for path in job_files:
            parts = path.split("/")
            for depth in range(1, len(parts)):
                prefix = "/".join(parts[:depth])
                if prefix not in _DIRTY_CONTAINER_PREFIXES:
                    watched_directories.add(prefix)
        for path in untracked:
            parts = path.split("/")
            for depth in range(1, len(parts)):
                if "/".join(parts[:depth]) in watched_directories:
                    return False
        return True
    except Exception:
        return False


def reuse(root: Path, job: str, environment: Mapping[str, str], *, public_build: bool = False) -> str:
    stores = _reuse_stores(root, environment, public_build)
    try:
        item = component(root, job)
    except ComponentError as error:
        raise NotReused(str(error)) from error
    head, clean = checkout_state(root)
    if not clean:
        raise NotReused("the checkout has uncommitted changes, which no commit's job key describes")
    try:
        stamp_head = identity_head(root, item, head)
    except ComponentError as error:
        raise NotReused(str(error)) from error
    key = head_keys(root, head, (job,), environment).get(job)
    if key is None:
        raise NotReused(f"HEAD defines no job {job}")
    misses = []
    for store in stores:
        try:
            _restore_component(root, item, key, head, stamp_head, store)
            return key
        except NotReused as error:
            if len(stores) == 1:
                raise
            misses.append(f"{store}: {error}")
    raise NotReused("; ".join(misses))


def reuse_for_focused(
    root: Path,
    job: str,
    environment: Mapping[str, str],
    *,
    build_id: str | None = None,
) -> str:
    """Reuse verified outputs for a focused VM diagnostic from SEEDDESK_COMPONENT_STORE[_READ_ONLY]
    without depositing or writing gate records. Root components verify compiler-input witnesses
    against live files so they reuse on dirty checkouts; build-xserver, build-sdscheduler, and
    build-app-* require clean or untouched inputs.
    """
    import sdscheduler_client as sds

    stores = _reuse_stores(root, environment, public_build=False, allow_read_only=True)
    try:
        item = component(root, job)
    except ComponentError as error:
        raise NotReused(str(error)) from error
    head, clean = checkout_state(root)
    effective_build_id = build_id or build_id_of(head, clean)
    if not build_identity.plausible_build_id(effective_build_id):
        raise NotReused(f"{effective_build_id!r} is not a valid build identity")
    if job not in ROOT_WORKSPACE_COMPONENTS and not clean:
        if not _dirty_paths_untouched_for_job(root, head, job):
            raise NotReused("uncommitted changes touch inputs of this component")
    if item.app is not None and clean:
        try:
            stamp_id = identity_head(root, item, head)
        except ComponentError as error:
            raise NotReused(str(error)) from error
    elif item.app is not None:
        import app_location
        if app_location.host_repositories() and app_location.build_identity_root(root, item.app.directory) != root:
            raise NotReused("dirty focused reuse skips external asset repository apps")
        stamp_id = effective_build_id
    else:
        stamp_id = effective_build_id
    key = _given_key(environment, job)
    if key is None and clean and not sds.inside_scheduler_job(environment):
        try:
            key = head_keys(root, head, (job,), environment).get(job)
        except ComponentError as error:
            raise NotReused(str(error)) from error
    if key is None:
        raise NotReused(f"no component key was given for {job}")
    _restore_component(root, item, key, effective_build_id, stamp_id, stores[0], write_receipt=clean)
    return key


def _restore_component(
    root: Path,
    item: Component,
    key: str,
    head: str,
    stamp_head: str,
    store: Path,
    *,
    write_receipt: bool = True,
) -> None:
    job = item.job
    verified = job in ROOT_WORKSPACE_COMPONENTS
    stored_key = production_build_inputs.cache_key(key) if verified else key
    inputs = None

    staged = []
    try:
        try:
            with component_store.leased(store, stored_key) as entry:
                if entry.job != job:
                    raise NotReused(f"the store keeps its key {key[:12]} for {entry.job}, not {job}")
                if set(entry.outputs["production"]) != set(item.production) or entry.outputs["fault"]:
                    raise NotReused(f"the store keeps other outputs of {job} than this checkout's build leaves")
                if verified:
                    inputs = entry.input_snapshot()
                    mismatch = production_build_inputs.compare(root, inputs)
                    if mismatch is not None:
                        raise NotReused(mismatch)
                # Every digest and identity is verified in a private staged file
                # before any destination changes, independent of payload size.
                for variant, name in item.outputs():
                    destination = checkout_location(root, item, variant, name)
                    temporary = stage_output(destination, entry.iter_output(variant, name),
                        identity=_identity(stamp_head, variant) if item.stamped else None,
                        shared=_identity(head, variant) if item.stamped else None)
                    staged.append((temporary, destination))
        except (component_store.Miss, component_store.StoreError, build_identity.BuildIdentityError) as error:
            raise NotReused(f"its key at HEAD, {key[:12]}, has no usable entry in the store: {error}") from error
        if item.app is not None or not item.stamped:
            for temporary, destination in staged:
                os.replace(temporary, destination)
            return
        with release_outputs_locked(root):
            for temporary, destination in staged:
                os.replace(temporary, destination)
            for variant, name in item.outputs():
                path = checkout_location(root, item, variant, name)
                identity = _identity(head, variant)
                require_identity(path, identity)
                if name in (DESKTOP_OUTPUT, RENDERER_OUTPUT):
                    require_manifest(path, "--seeddesk-manifest", identity)
            if write_receipt and inputs is not None:
                try:
                    production_build_inputs.write_receipt(root / "target", job.removeprefix("build-runtime-"),
                        head, inputs, {name: build_inputs.file_digest(checkout_location(root, item, "production", name))
                                       for name in item.production})
                except (OSError, ValueError, build_inputs.Ineligible):
                    pass  # Reuse succeeded; missing receipts only prevent a later deposit.
    finally:
        for temporary, _destination in staged:
            temporary.unlink(missing_ok=True)


def record_reuse(job: str, key: str, environment: Mapping[str, str]) -> None:
    """Leave the report that this run of `job` took its outputs from the
    store, where the job runner said its output goes. Best effort: a report
    that cannot be written costs a measurement, never the job."""

    output = environment.get(OUTPUT_ENVIRONMENT)
    if not output:
        return
    document = {"schema": 1, "job": job, "outcome": "reused", "key": key}
    with suppress(OSError):
        write_atomically(Path(output) / REUSE_REPORT, (json.dumps(document, sort_keys=True) + "\n").encode(), 0o644)


def reused(output: Path | None) -> bool:
    """Whether the run whose output directory is `output` took its outputs
    from the store rather than building them (`record_reuse`)."""

    if output is None:
        return False
    try:
        document = json.loads((output / REUSE_REPORT).read_text(encoding="utf-8"))
    except (OSError, ValueError):
        return False
    return isinstance(document, dict) and document.get("outcome") == "reused"


def deposit(root: Path, job: str, key: str, head: str, store: Path, *, built: bool = True) -> str:
    """Deposit passing job outputs under key at clean head, returning the gate pass-line suffix.
    Refuses to deposit if any stamped output carries a different build ID (left by another build);
    stores the exact verified bytes.
    """

    import component_store

    item = component(root, job)
    seeddesk_head, head = head, identity_head(root, item, head)
    with ExitStack() as held:
        outputs = []
        digests = {}
        for variant, name in item.outputs():
            path = checkout_location(root, item, variant, name)
            descriptor, metadata = held.enter_context(executable_descriptor(path))
            if item.stamped:
                carried, shared = executable_identities(descriptor, path)
                if carried != _identity(head, variant):
                    raise ComponentError(f"{path} carries build identity {carried!r}, not this gate's "
                                         f"{_identity(head, variant)!r}")
                if shared is not None and shared != _identity(seeddesk_head, variant):
                    raise ComponentError(f"{path} carries shared build identity {shared!r}, not this checkout's "
                                         f"{_identity(seeddesk_head, variant)!r}")
            digest = hashlib.sha256()
            for block in executable_chunks(descriptor, metadata, path):
                digest.update(block)
            expected = digest.hexdigest()
            outputs.append((variant, name, path, descriptor, metadata, expected))
            if variant == "production":
                digests[name] = expected
        def require_sources():
            current, clean = checkout_state(root)
            if not clean or current != seeddesk_head:
                raise ComponentError("sources changed before outputs could be kept; restore the clean committed revision, "
                                     "then run make check again")
        require_sources()
        inputs = None
        if job in ROOT_WORKSPACE_COMPONENTS:
            try:
                inputs = production_build_inputs.read_receipt(root / "target", job.removeprefix("build-runtime-"),
                                                             seeddesk_head, digests)
                mismatch = production_build_inputs.compare(root, inputs)
                if mismatch is not None:
                    raise build_inputs.Ineligible(mismatch)
            except (OSError, ValueError, KeyError, build_inputs.Ineligible) as error:
                return f"; its outputs could not be kept: compiler input evidence unavailable ({error})"
            key = production_build_inputs.cache_key(key)
        def contents():
            for variant, name, path, descriptor, metadata, expected in outputs:
                yield variant, name, executable_chunks(descriptor, metadata, path, expected)
            for _variant, _name, path, descriptor, metadata, _expected in outputs:
                if not build_identity._same_image(metadata, os.fstat(descriptor)):
                    raise ComponentError(f"{path} changed before its outputs could be kept")
            require_sources()
        words = component_store.publish(store, job=job, key=key, outputs=contents(), built=built, inputs=inputs)
    component_store.collect(store)
    return words




def fault_build(job: str) -> FaultBuild:
    try:
        return FAULT_EXECUTABLES[job]
    except KeyError:
        raise ComponentError(f"{job} builds no fault executables") from None


def fault_sources(root: Path, job: str, *, record: str | None = None) -> dict[str, Path]:
    """Return expected fault binary paths in the release/ dir of job's build record, where Cargo
    links them (or restores them when compiled by another checkout).
    """

    item = fault_build(job)
    record_name = item.record if record is None else record
    if not record_name or "/" in record_name or record_name.startswith("."):
        raise ComponentError(f"{record_name!r} is not a build record name")
    path = root / RUST_RECORDS / f"{record_name}.json"
    try:
        document = json.loads(path.read_text(encoding="utf-8"))
    except (OSError, ValueError) as error:
        raise ComponentError(f"{job} left no readable build record {path}: {error}") from error
    target = document.get("target_directory") if isinstance(document, dict) else None
    if not isinstance(target, str) or not Path(target).is_absolute():
        raise ComponentError(f"the build record {path} names no target directory")
    return {name: Path(target) / "release" / name for name in item.names}


def fault_outputs_witness(root: Path, job: str) -> dict[str, dict]:
    """Verify fault binaries published by publish_fault (present, stamped with checkout fault ID,
    carrying expected test-only features) and return digests by path. Store entries omit fault
    binaries, so readers rely on this witness.
    """

    item = fault_build(job)
    head, clean = checkout_state(root)
    identity = _identity(build_id_of(head, clean), "fault")
    files = {}
    for name in item.names:
        path = runtime_location(root, "fault", name)
        with executable_descriptor(path) as (descriptor, metadata):
            carried, _shared = executable_identities(descriptor, path)
            if carried != identity:
                raise ComponentError(f"{path} carries build identity {carried!r}, not this checkout's {identity!r}")
            require_fault_features(path, name, descriptor=descriptor)
            digest, size = hashlib.sha256(), 0
            for block in executable_chunks(descriptor, metadata, path):
                digest.update(block)
                size += len(block)
            files[path.relative_to(root).as_posix()] = {"sha256": digest.hexdigest(), "size_bytes": size,
                                                         "mode": stat.S_IMODE(metadata.st_mode)}
    return files


def publish_fault(root: Path, job: str, report=print, *, record: str | None = None) -> str:
    """Publish job fault binaries into the fault release dir and return their identity. Verifies
    test-only markers first (publishing nothing if missing), copies under the release-build lock,
    stamps the fault build ID (compressing debug info), and re-verifies carried identity.
    """

    sources = fault_sources(root, job, record=record)
    head, clean = checkout_state(root)
    identity = _identity(build_id_of(head, clean), "fault")
    staged = []
    try:
        with ExitStack() as held:
            pinned = []
            for name, source in sources.items():
                descriptor, metadata = held.enter_context(executable_descriptor(source))
                require_fault_features(source, name, descriptor=descriptor)
                pinned.append((name, source, descriptor, metadata))
            with release_outputs_locked(root, report):
                for name, source, descriptor, metadata in pinned:
                    destination = runtime_location(root, "fault", name)
                    temporary = stage_output(destination, executable_chunks(descriptor, metadata, source))
                    staged.append((temporary, destination, name))
                    try:
                        build_identity.stamp_build_id(temporary, identity, remember=False)
                    except (build_identity.BuildIdentityError, OSError) as error:
                        raise ComponentError(f"{destination} could not be stamped: {error}") from error
                for _name, source, descriptor, metadata in pinned:
                    if not build_identity._same_image(metadata, os.fstat(descriptor)):
                        raise ComponentError(f"{source} changed before its fault output was published")
                for temporary, destination, name in staged:
                    os.replace(temporary, destination)
                    require_identity(destination, identity)
                    if name in (DESKTOP_OUTPUT, RENDERER_OUTPUT):
                        require_manifest(destination, "--seeddesk-manifest", identity)
    finally:
        for temporary, _destination, _name in staged:
            temporary.unlink(missing_ok=True)
    report(f"Published the fault executables {', '.join(sources)} of {job} with build identity {identity}.")
    return identity


def write_fault_copy(root: Path, build_id: str, name: str) -> Path:
    """Restamp one uninstrumented production executable for a fault runtime.
    The caller holds the release-build lock. Refuse stale or test-feature
    production bytes before replacing any existing fault output."""

    production = runtime_location(root, "production", name)
    with executable_descriptor(production) as (descriptor, metadata):
        carried, _shared = executable_identities(descriptor, production)
        if carried != build_id:
            raise ComponentError(f"{production} carries build identity {carried!r}, not {build_id!r}")
        features = test_only_features(production)
        if features:
            raise ComponentError(f"production executable {name} carries test-only features: {', '.join(sorted(features))}")
        fault = runtime_location(root, "fault", name)
        temporary = stage_output(fault, executable_chunks(descriptor, metadata, production),
                                 identity=f"{build_id}{FAULT_SUFFIX}")
        try:
            os.replace(temporary, fault)
        finally:
            temporary.unlink(missing_ok=True)
    return fault


def write_fault_catalog(root: Path, build_id: str) -> Path:
    """Stamp the production catalog with build_id's fault identity (no separate fault build needed
    since it instruments nothing). Caller must hold the release-build lock.
    """

    return write_fault_copy(root, build_id, CATALOG_OUTPUT)


def require_catalog(path: Path, identity: str, apps: tuple) -> None:

    require_identity(path, identity)
    manifest = require_manifest(path, "--seeddesk-app-catalog", identity)
    listed = manifest.get("applications")
    if not isinstance(listed, list) or sorted(
        application.get("id") for application in listed if isinstance(application, dict)
    ) != sorted(app.identifier for app in apps):
        raise ComponentError(f"{path} lists other applications than the catalog")


def build_catalog(root: Path, build_id: str, apps: tuple) -> None:
    """Compile the standalone catalog binary embedding the generated app catalog (scripts/cargo.sh
    build-app-catalog) once beside the release runtime; build_fault_catalog stamps its fault twin
    for VM runs.
    """

    target = root / "target"
    completed = subprocess.run(
        [os.fspath(root / "scripts" / "cargo.sh"), "--target-dir", os.fspath(target),
         "--build-id", build_id, "build-app-catalog"],
        cwd=root, check=False,
    )
    if completed.returncode != 0:
        raise ComponentError(f"the application catalog executable failed to build (status {completed.returncode})")
    require_catalog(runtime_location(root, "production", CATALOG_OUTPUT), build_id, apps)


def build_fault_catalog(root: Path, build_id: str, apps: tuple) -> None:
    """The catalog executable's fault twin beside the fault executables: the
    release catalog `build_catalog` compiled, with the fault identity stamped
    in (`write_fault_catalog`). The caller holds the release-build lock."""

    require_catalog(write_fault_catalog(root, build_id), f"{build_id}{FAULT_SUFFIX}", apps)


def _require_outputs(root: Path, build_id: str, outputs: Iterable[tuple[str, bool, str, str]]) -> None:

    for job, is_stamped, variant, name in outputs:
        path = runtime_location(root, variant, name)
        try:
            runtime_assets.require(name, path)
        except runtime_assets.AssetError as error:
            raise ComponentError(str(error)) from error
        with executable_descriptor(path) as (descriptor, _metadata):
            if is_stamped:
                expected = _identity(build_id, variant)
                carried, shared = executable_identities(descriptor, path)
                if carried != expected:
                    raise ComponentError(
                        f"{path} carries build identity {carried!r}, not {expected!r}: {job} left "
                        "another checkout state's output")
                if shared is not None and shared != expected:
                    raise ComponentError(f"{path} carries shared build identity {shared!r}, not this checkout's "
                                         f"{expected!r}")


def _release_outputs(components: Mapping[str, Component]) -> list[tuple[str, bool, str, str]]:
    return [(job, item.stamped, variant, name)
            for job, item in components.items() for variant, name in item.outputs()] + [
                (RUNTIME_JOB, False, "production", asset.name) for asset in runtime_assets.ASSETS]


def _production_component_job(name: str) -> str:
    for job, names in ROOT_WORKSPACE_COMPONENTS.items():
        if name in names:
            return job
    return f"build-runtime-{name}"


def _fault_outputs(*, include_mutator: bool = True) -> list[tuple[str, bool, str, str]]:
    return [(job, True, "fault", name) for job, item in FAULT_EXECUTABLES.items()
            if include_mutator or job != MUTATOR_FAULT_BUILD for name in item.names] + [
                (_production_component_job(name), True, "fault", name) for name in PRODUCTION_FAULT_COPIES]


def _checked_failed_apps(apps, failed_apps: Mapping[str, str] | None) -> dict[str, str]:
    failed_apps = dict(failed_apps or {})
    unknown = set(failed_apps) - {app.identifier for app in apps}
    if unknown:
        raise ComponentError(f"failed application builds name unknown apps: {', '.join(sorted(unknown))}")
    return failed_apps


def _without_failed_apps(outputs: Iterable[tuple[str, bool, str, str]],
                         failed_apps: Mapping[str, str]) -> list[tuple[str, bool, str, str]]:
    """Leave a failed app's outputs out of the identity check: the composer
    staged the known stand-in there, whose slot carries the runtime's build
    rather than the identity the app's own payload would carry."""

    return [output for output in outputs
            if not (output[0].startswith(APP_JOB_PREFIX) and output[0].removeprefix(APP_JOB_PREFIX) in failed_apps)]


def compose(root: Path, report=print, *, failed_apps: Mapping[str, str] | None = None) -> str:
    """Assemble the release runtime (no fault binaries) for a passing gate, returning the build ID.
    For keep-going diagnostics, failed_apps stages refusing stand-ins in place of missing app
    payloads.
    """

    import app_catalog

    head, clean = checkout_state(root)
    build_id = build_id_of(head, clean)
    apps = load_apps(root)
    target = root / "target"
    components = runtime_components(apps)
    failed_apps = _checked_failed_apps(apps, failed_apps)
    with release_outputs_locked(root, report):
        try:
            runtime_assets.stage(root, root / PRODUCTION_RELEASE)
        except runtime_assets.AssetError as error:
            raise ComponentError(str(error)) from error
        try:
            app_catalog.validate_artifacts(target, tuple(app for app in apps if app.identifier not in failed_apps))
            sources = None
            if failed_apps:
                import app_standin
                standin = app_standin.ensure_standin(root, target, build_id)
                sources = {app.identifier: standin if app.identifier in failed_apps else app_catalog.app_artifact(target, app)
                           for app in apps}
                report("Failed app payloads carry refusing stand-ins: " + ", ".join(
                    f"{app} ({job} failed)" for app, job in sorted(failed_apps.items())) + ".")
            app_catalog.stage_artifacts(target, apps, replace_all=True, sources=sources)
            app_catalog.validate_staged_artifacts(target, apps)
        except app_catalog.CatalogError as error:
            raise ComponentError(f"the application payloads cannot be staged: {error}") from error
        report(f"Staged the release payloads of {len(apps)} repository apps.")
        build_catalog(root, build_id, apps)
        report("Built the application catalog executable.")
        _require_outputs(root, build_id, _without_failed_apps(_release_outputs(components), failed_apps))
    report(f"The release runtime is complete: {len(components)} components and the catalog, with this "
           f"checkout's build identity {build_id}.")
    return build_id


def compose_fault(root: Path, report=print, *, failed_apps: Mapping[str, str] | None = None,
                  include_mutator: bool = True) -> str:
    """Overlay fault binaries onto compose's release runtime and publish the snapshot pointer needed
    by VM runs and fault profiles. Without include_mutator, stages a refusing stand-in with the
    fault build ID; never reuses stale twins from other builds.
    """

    import runtime_snapshots

    head, clean = checkout_state(root)
    build_id = build_id_of(head, clean)
    apps = load_apps(root)
    components = runtime_components(apps)
    failed_apps = _checked_failed_apps(apps, failed_apps)
    with release_outputs_locked(root, report):
        build_fault_catalog(root, build_id, apps)
        for name in PRODUCTION_FAULT_COPIES:
            write_fault_copy(root, build_id, name)
        report("Stamped the uninstrumented production helpers and application catalog for the fault runtime.")
        # The release runtime again too: what is published is one build, and
        # another build may have replaced a release file since `compose`.
        outputs = [*_release_outputs(components), *_fault_outputs(include_mutator=include_mutator)]
        _require_outputs(root, build_id, _without_failed_apps(outputs, failed_apps))
        names = {variant: [CATALOG_OUTPUT] for variant in runtime_snapshots.VARIANTS}
        for _job, _stamped, variant, name in outputs:
            names[variant].append(name)
        overrides = {}
        if not include_mutator:
            import app_standin
            try:
                overrides["seeddesk-mutator"] = app_standin.ensure_standin(
                    root, root / "target" / "fault-mutator-standin", f"{build_id}{FAULT_SUFFIX}")
            except app_standin.StandinError as error:
                raise ComponentError(str(error)) from error
            names["fault"].append("seeddesk-mutator")
            report("The unused fault Mutator carries a stand-in that refuses to run.")
        try:
            runtime_snapshots.publish(
                root / PRODUCTION_RELEASE, root / FAULT_RELEASE, build_id, names, report,
                fault_overrides=overrides)
        except runtime_snapshots.SnapshotError as error:
            raise ComponentError(str(error)) from error
    report(f"The runtime VM runs stage is complete: the release runtime with the fault executables of "
           f"{len(FAULT_EXECUTABLES) - (not include_mutator)} checked builds and the catalog's fault twin, with this checkout's build "
           f"identity {build_id}.")
    return build_id




def stage_assets(root: Path, report=print) -> None:
    """Copy declared runtime data beside release executables for uncomposed builds
    (scripts/canonical-runtime.sh: make build, make run-fast, Restart SeedDesk), which still require
    assets in fresh checkouts.
    """

    with release_outputs_locked(root, report):
        (root / PRODUCTION_RELEASE).mkdir(parents=True, exist_ok=True)
        try:
            runtime_assets.stage(root, root / PRODUCTION_RELEASE)
        except runtime_assets.AssetError as error:
            raise ComponentError(str(error)) from error


def export_production(root: Path, expected: str, destination: Path) -> None:
    """Publish the exact production runtime, without a VM fault snapshot."""
    with release_outputs_locked(root):
        head, clean = checkout_state(root)
        if not clean or head != expected:
            raise ComponentError("the production export requires the exact clean frozen commit")
        apps = load_apps(root)
        outputs = _release_outputs(runtime_components(apps))
        _require_outputs(root, expected, outputs)
        catalog = runtime_location(root, "production", CATALOG_OUTPUT)
        with executable_descriptor(catalog):
            pass
        require_catalog(catalog, expected, apps)
        names = {CATALOG_OUTPUT, *(name for _, _, variant, name in outputs if variant == "production")}
        partial = destination.with_name(".explorer-runtime-partial")
        shutil.rmtree(partial, ignore_errors=True)
        partial.mkdir()
        try:
            for name in sorted(names):
                shutil.copy2(runtime_location(root, "production", name), partial / name)
            os.rename(partial, destination)
        finally:
            shutil.rmtree(partial, ignore_errors=True)


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--root", type=Path, default=SCRIPTS.parent,
                        help="the checkout; by default the one this script belongs to")
    commands = parser.add_subparsers(dest="command", required=True)
    reuse_parser = commands.add_parser("reuse", help="take one component job's outputs from the runtime component store")
    reuse_parser.add_argument("job")
    reuse_parser.add_argument("--public-build", action="store_true",
                             help="use the checkout's shared and local Worker stores when no store was specified")
    reuse_parser.add_argument("--focused", action="store_true",
                             help="read-only focused diagnostic reuse using precomputed keys and on-disk checks")
    reuse_parser.add_argument("--build-id", default=None,
                             help="with --focused: build identity stamped into restored outputs")
    deposit_parser = commands.add_parser(
        "deposit", help="keep one component job's freshly built outputs in the runtime component store")
    deposit_parser.add_argument("job")
    deposit_parser.add_argument(
        "--if-built", action="store_true",
        help="skip depositing when this run reused its outputs, no store is set, or the checkout is dirty")
    fault_parser = commands.add_parser(
        "fault", help="publish the executables a checked build linked as this checkout's fault executables")
    fault_parser.add_argument("job", choices=tuple(FAULT_EXECUTABLES))
    fault_parser.add_argument("--record", default=None,
                              help="read this checked build record name instead of the job's default record")
    commands.add_parser("compose", help="assemble the release runtime from its components")
    composition = commands.add_parser("compose-fault",
                                     help="lay the fault executables over the release runtime and publish what VM runs stage")
    composition.add_argument("--without-mutator", action="store_true",
                             help="stage a refusing stand-in for the unused fault Mutator")
    export = commands.add_parser("export-production", help="export the frozen production runtime")
    export.add_argument("--commit", required=True)
    export.add_argument("--destination", type=Path, required=True)
    commands.add_parser("stage-assets", help="place the declared runtime data beside the release executables")
    arguments = parser.parse_args(argv)
    root = arguments.root.resolve()
    if arguments.command == "stage-assets":
        try:
            stage_assets(root, report=lambda line: print(line, flush=True))
        except (ComponentError, OSError) as error:
            print(f"The runtime data cannot be placed beside the executables: {error}", file=sys.stderr,
                  flush=True)
            return 1
        return 0
    if arguments.command == "export-production":
        try:
            export_production(root, arguments.commit, arguments.destination)
        except (ComponentError, OSError) as error:
            print(f"The production runtime cannot be exported: {error}", file=sys.stderr, flush=True)
            return 1
        return 0
    if arguments.command == "deposit":
        output_env = os.environ.get(OUTPUT_ENVIRONMENT)
        if arguments.if_built and reused(Path(output_env) if output_env else None):
            return 0
        try:
            store = component_store.from_environment(os.environ)
        except component_store.StoreError as error:
            if arguments.if_built:
                print(f"{arguments.job}: component store unusable ({error}); skipping deposit.", file=sys.stderr,
                      flush=True)
                return 0
            print(f"The runtime component store cannot be used: {error}", file=sys.stderr, flush=True)
            return 1
        if store is None:
            return 0
        try:
            head, clean = checkout_state(root)
            if not clean:
                return 0
            key = head_keys(root, head, (arguments.job,)).get(arguments.job)
            if key is None:
                return 0
            words = deposit(root, arguments.job, key, head, store, built=True)
        except (ComponentError, component_store.StoreError, OSError) as error:
            print(f"The outputs of {arguments.job} could not be kept: {error}", file=sys.stderr, flush=True)
            return 0 if arguments.if_built else 1
        if words:
            print(f"{arguments.job}{words}.", flush=True)
        return 0
    if arguments.command == "reuse":
        try:
            if arguments.focused:
                key = reuse_for_focused(root, arguments.job, os.environ, build_id=arguments.build_id)
            else:
                key = reuse(root, arguments.job, os.environ, public_build=arguments.public_build)
        except (NotReused, ComponentError, OSError) as error:
            print(f"{arguments.job} builds here: {error}.", flush=True)
            return 1
        if not arguments.focused:
            record_reuse(arguments.job, key, os.environ)
        print(f"{arguments.job} took its outputs from the runtime component store: another gate built "
              f"its key at HEAD, {key[:12]}, and kept them there.", flush=True)
        return 0
    if arguments.command == "fault":
        try:
            publish_fault(root, arguments.job, report=lambda line: print(line, flush=True),
                          record=arguments.record)
        except (ComponentError, OSError) as error:
            print(f"The fault executables of {arguments.job} cannot be published: {error}", file=sys.stderr,
                  flush=True)
            return 1
        return 0
    try:
        failed_apps = diagnostic_app_failures.decode(os.environ.get(diagnostic_app_failures.ENVIRONMENT))
        if arguments.command == "compose-fault":
            compose_fault(root, failed_apps=failed_apps, include_mutator=not arguments.without_mutator)
        else:
            compose(root, failed_apps=failed_apps)
    except (ComponentError, OSError) as error:
        print(f"The runtime cannot be composed: {error}", file=sys.stderr, flush=True)
        return 1
    return 0


if __name__ == "__main__":
    raise SystemExit(command_main(main))
