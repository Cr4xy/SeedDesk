#!/usr/bin/env python3
"""Rust test jobs: compile test executables once, then run each one alone.

A build job compiles one selection's test executables through
`scripts/cargo.sh`, which owns the checked-test compilation policy, and
records where each one is. A test job then runs one recorded executable
through `scripts/rust_test_runtime.py`, never `cargo test`: were every test
job to invoke Cargo itself, they would queue behind one another on the build
directory's lock.

    test_job_rust.py build --record NAME [--app ID | --target-name NAME] --invocation=ARGS [--invocation=ARGS ...]
    test_job_rust.py build --record NAME --target-name NAME --fault-executables
                           [--invocation=ARGS ...] [--build-invocation=ARGS ...]
    test_job_rust.py build --record NAME --shared PACKAGE
    test_job_rust.py build --record NAME --native PROGRAM --target-name NAME --invocation=ARGS
    test_job_rust.py run --record NAME --package PACKAGE --target KIND:NAME
                         [--module PATH ... | --except-module PATH ... | --test-list FILE]
                         [-- LIBTEST ARGUMENTS]

Each `--invocation` is one `cargo test` selection, exactly as the complete
route or an app's Makefile runs it, compiled with `--no-run`. It compiles in a
Cargo target of its own below `target/seeddesk-checked-tests/`, never in the
target a production build uses: a checked test build links the package's
executables too, with the test policy's settings, and would otherwise replace
the production executables a VM job boots and a gate hands over. An app's
build compiles in `test-app-<id>`, apart from the `app-<id>` its Clippy job
and doctests use, because it names the checkout to Cargo by another name (see
below); a root workspace build in the `root-<name>` its `--target-name` names,
or `root`. Cargo holds a target's build directory
exclusively for a whole build, so builds that name one target run one after
another however many the Test Worker Pool admitted at once. A test job runs
its executable with the environment Cargo would give it: the package's
directory as its working directory, the package's `CARGO_*` variables and the
checkout's build identity, over the same sanitized base `scripts/cargo.sh`
builds.

`--fault-executables` marks a root workspace build whose executables become
the fault executables of the runtime (`scripts/runtime_components.py fault`):
`scripts/cargo.sh --fault-executables` compiles it under the same checked-test
policy with line tables kept. Such a build may also name `--build-invocation`
selections, compiled with `cargo build` rather than `cargo test --no-run`, for
a package whose test build links none of its executables (the Mutator, which
has no integration tests). A build invocation records no test executable; the
executables it links are kept and restored like those a test build uplifts.

`--shared` compiles a crate the repository apps share once for every distinct
feature combination the apps build it with, rather than once per app. Before
invoking Cargo, `shared_request` resolves the effective feature set of
`PACKAGE` across every consumer app's default and declared test selections and
keeps one deterministic representative selection per distinct feature
combination (preferring built-in apps and plain `-p PACKAGE` invocations so
recipes stay stable across asset-repository configurations). Those kept
selections compile in one shared target, in app order, and Cargo's reported
unit graphs (`graphs_of`) remain the authority for which executables are
identical versus distinct. A test job of such a record runs the target once in
each recorded graph.

A shared crate with dev dependencies instead builds once in its own locked
workspace: Cargo refuses to test a dependency package with dev dependencies
that is not a workspace member. The request, checked-test recipe and record
name that standalone context explicitly, and claim no application's graph.
App builds and tests continue checking its production graph in each app.

`--module tests::landing` selects the tests below that module path, and
`--except-module` everything else; both select by exact name, so a module
never catches a test whose name merely contains its text. `--test-list`
selects the target's tests registered in an explicit list such as the
Desktop's `crates/seeddesk-desktop/test-lists/normal.toml`. A diagnosis
(`make job ONLY=...`) narrows whatever the job selects further, to the tests
named in `SEEDDESK_TEST_JOB_ONLY` or below them; a gate never passes it on.
`run` passes its selection to the executable as `--exact` names, so it refuses
a test-name filter or `--exact` among the libtest arguments rather than let
the filter become one more exact name that matches nothing.

A build takes its outputs from a build another checkout made of exactly the
same inputs when the checked-test store keeps one, and otherwise compiles and
keeps its own for the others (`scripts/checked_test_reuse.py`). Either way it
compiles, or was compiled, through the checkout's fixed-length relocatable
name, and the executables it records name this checkout: the record a test
job reads is the same whichever happened.
"""

from __future__ import annotations

import argparse
from collections.abc import Mapping
from dataclasses import dataclass
import hashlib
import json
import os
from pathlib import Path
import pwd
import re
import resource
import shlex
import stat
import subprocess
import sys
import tempfile
import time
import tomllib

SCRIPTS = Path(__file__).resolve().parent
if os.fspath(SCRIPTS) not in sys.path:
    sys.path.insert(0, os.fspath(SCRIPTS))
from app_location import AppRoots, application_directory, application_path, build_identity_root  # noqa: E402
from app_location import host_repositories, repository_of  # noqa: E402
import checked_test_reuse as reuse  # noqa: E402
import app_api  # noqa: E402
from process_scope import command_main, supervise  # noqa: E402
from only_suggestions import hints as only_hints  # noqa: E402
import rust_toolchain  # noqa: E402


RECORD_DIRECTORY = Path("target") / "test-jobs" / "rust"
# Where checked test builds compile: the root workspace's in `root` or the
# `root-<name>` a build names, each repository app's in `test-app-<id>`, each
# shared crate's in `shared-<crate>`, apart from every production output and
# from the `app-<id>` targets an app's Clippy job and doctests compile in under
# the checkout's own name. `scripts/build_cache.py` declares the same layouts.
CHECKED_TARGET_DIRECTORY = Path("target") / "seeddesk-checked-tests"
ROOT_TARGET_NAME = re.compile(r"root(?:-[a-z0-9-]+)?\Z")
# The app catalog `scripts/cargo.sh` generates into every root target.
APP_CATALOG_JSON = Path("seeddesk-app-catalog") / "catalog.json"
RECORD_SCHEMA = 1
LIBRARY_KINDS = frozenset({"lib", "rlib", "dylib", "cdylib", "staticlib", "proc-macro"})
TARGET_KINDS = frozenset({"lib", "bin", "test", "example", "bench"})
SANITIZED_PATH = "/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin"
# Variables a test run hands on from its job: the harness thread budget the
# runner chose, a backtrace request, the observer the runner counts with, the
# Test Worker Pool's admission of the job (`SEEDDESK_TEST_WORKER_CPUS`
# and `SEEDDESK_TEST_WORKER_LEASE`), which a sealed test checks before it starts a copy of its
# executable and which tells everything a test starts not to ask the pool
# again, and the job's scratch directory, below which the Rust test runtime
# makes every test process's home and temporary directory; and the seed of
# the lock contention its tests meet (`rust_test_runtime.CONTENTION_SEED_ENV`),
# which the Flake Gate gives each pass and a person reproducing a failure
# names, and which the runtime chooses when nothing did, with the rate a
# diagnosis may set beside it.
PASSED_THROUGH = (
    "RUST_TEST_THREADS",
    "RUST_BACKTRACE",
    "SEEDDESK_TEST_WORKER_CPUS",
    "SEEDDESK_TEST_WORKER_LEASE",
    "SEEDDESK_GATE_PROGRESS_DIRECTORY",
    "SEEDDESK_GATE_PROGRESS_PARENT",
    "SEEDDESK_GATE_PROGRESS_ATTEMPT",
    "SEEDDESK_JOB_SCRATCH_DIRECTORY",
    "SEEDDESK_TEST_FILESYSTEM_ROOT_FD",
    "SEEDDESK_LOCK_CONTENTION_SEED",
    "SEEDDESK_LOCK_CONTENTION_RATE",
    "SEEDDESK_TEST_CAPABILITY_CONTEXT",
    "SEEDDESK_CAPABILITY_REPORT_KEY",
    # The job's divided cgroup, where the runtime gives each test a cgroup of
    # its own (`SEEDDESK_TEST_JOB_CGROUP`, set in sdscheduler/src/host.cpp); the runtime keeps it
    # from every test it starts.
    "SEEDDESK_TEST_JOB_CGROUP",
)
# The directory a test keeping pictures or footage writes to
# (`rust_test_runtime.FRAME_DIRECTORY_ENV`, the one output the sealed runtime
# leaves writable). It is never passed through: a gate's test job writes no
# picture whatever its launcher's environment holds. Only `run
# --frame-directory`, which `make footage` gives its recording and no job
# definition gives, names it.
FRAME_DIRECTORY_ENV = "SEEDDESK_APP_FRAME_DIR"

# `test_job_runner.OUTPUT_ENVIRONMENT`: the directory the runner keeps this
# run's log and verdict in, below `.artifacts/test-jobs/runs/<job>/`.
JOB_OUTPUT_ENV = "SEEDDESK_JOB_OUTPUT_DIRECTORY"
# Where a failing sealed test keeps its bounded failure evidence (the native
# media fixtures' synthetic PCM, fixture logs and manifest, made by
# `seeddesk_test_seal::evidence`): either the directory the scheduler bound
# below the checkout's `.artifacts/` and named in `FAILURE_EVIDENCE_ENV`, or
# `FAILURE_EVIDENCE_NAME` below `JOB_OUTPUT_ENV` for a local `test_job_runner`
# run. `rust_test_runtime.write_plan` keeps it writable in the read-only
# checkout; a test that passes writes nothing there, and the runner removes or
# discards it when nothing was kept. Outside a job no directory is named and
# nothing is kept.
FAILURE_EVIDENCE_ENV = "SEEDDESK_TEST_FAILURE_EVIDENCE"
FAILURE_EVIDENCE_NAME = "failure-evidence"


def failure_evidence_directory(outer: Mapping[str, str]) -> Path | None:
    """The failure-evidence directory of the job run `outer` names, if any."""
    named = outer.get(FAILURE_EVIDENCE_ENV, "")
    if os.path.isabs(named):
        return Path(named)
    output = outer.get(JOB_OUTPUT_ENV, "")
    return Path(output) / FAILURE_EVIDENCE_NAME if os.path.isabs(output) else None


class RustJobError(RuntimeError):
    """A Rust test job could not do what its command declared."""


def checkout_build_id(root: Path) -> str:
    """The identity a check of this checkout carries: HEAD, `-dirty` if edited."""

    try:
        revision = subprocess.run(
            ["git", "rev-parse", "--verify", "HEAD"], cwd=root,
            capture_output=True, text=True, check=True,
        ).stdout.strip()
        status = subprocess.run(
            ["git", "status", "--porcelain", "--untracked-files=normal"], cwd=root,
            capture_output=True, text=True, check=True,
        ).stdout
    except (OSError, subprocess.CalledProcessError) as error:
        raise RustJobError(f"cannot determine the checkout's build identity: {error}") from error
    return revision + ("-dirty" if status else "")


def record_path(root: Path, name: str) -> Path:
    if not name or "/" in name or name.startswith("."):
        raise RustJobError(f"{name!r} is not a record name")
    return root / RECORD_DIRECTORY / f"{name}.json"


def target_directory(root: Path, app: str | None, name: str | None = None) -> Path:
    if app is not None:
        if name is not None:
            raise RustJobError("an app's build compiles in its own app target and names no other")
        return root / CHECKED_TARGET_DIRECTORY / f"test-app-{app}"
    name = "root" if name is None else name
    if not ROOT_TARGET_NAME.match(name):
        raise RustJobError(f"{name!r} is not a root workspace checked-test target (root or root-<name>)")
    return root / CHECKED_TARGET_DIRECTORY / name


def shared_target_directory(root: Path, package: str) -> Path:
    """Where a shared crate's tests compile in every app's graph: one target,
    so that an app whose graph an earlier app built compiles nothing."""

    return root / CHECKED_TARGET_DIRECTORY / f"shared-{package}"


def package_name(manifest: Path, names: dict[Path, str]) -> str:
    if manifest not in names:
        try:
            document = tomllib.loads(manifest.read_text(encoding="utf-8"))
            names[manifest] = document["package"]["name"]
        except (OSError, KeyError, TypeError, tomllib.TOMLDecodeError) as error:
            raise RustJobError(f"cannot read the package name of {manifest}: {error}") from error
    return names[manifest]


# ---------------------------------------------------------------------------
# Building
# ---------------------------------------------------------------------------


@dataclass(frozen=True)
class Unit:
    """One unit Cargo reported for a test build, compiled now or found fresh."""

    package_id: str
    kinds: tuple[str, ...]
    name: str
    features: tuple[str, ...]
    # Cargo's own profile object, as canonical JSON.
    profile: str
    executable: str | None
    fresh: bool

    @property
    def described(self) -> list[object]:
        """Everything about the unit but whether it was fresh."""

        return [self.package_id, list(self.kinds), self.name, list(self.features), self.profile, self.executable]


@dataclass
class Compilation:
    """What one `cargo test --no-run` invocation reported."""

    status: int
    units: list[Unit]
    # The recorded entries of the test executables it linked.
    executables: list[dict[str, object]]
    library_paths: set[str]
    # Every unit and build script it reported, as Cargo named them, for the
    # checked-test store (`scripts/checked_test_reuse.py`).
    compiled: reuse.Compiled


UNIT_SUFFIX = re.compile(r"-[0-9a-f]{16}\Z")


def uplifted_unit(executable: Path, name: str, relocation: reuse.Relocation | None) -> Path | None:
    """The unit Cargo linked an executable it uplifted from — `release/<bin>`
    from `deps/<bin>-<hash>`, an example from `<example>-<hash>` beside it —
    whose dep-info lies beside it rather than beside the uplifted copy. Cargo
    hard-links the two; once this runner has rewritten the uplifted copy to
    name the checkout and Cargo found the unit fresh, the copy is the unit
    with that one prefix replaced."""

    try:
        identity = executable.stat()
    except OSError:
        return None
    image: bytes | None = None
    stem = name.replace("-", "_")
    searches: list[tuple[list[Path], bool]] = []
    for directory in (executable.parent / "deps", executable.parent):
        try:
            searches.append((
                sorted({path for pattern in (f"{stem}-*", f"{name}-*") for path in directory.glob(pattern)}),
                True,
            ))
        except OSError:
            continue
    build_dir = executable.parent / "build"
    if build_dir.is_dir():
        try:
            searches.append((
                sorted({
                    path
                    for pattern in (stem, name, f"{stem}-*", f"{name}-*")
                    for path in build_dir.glob(f"*/*/out/{pattern}")
                }),
                False,
            ))
        except OSError:
            pass
    for candidates, require_suffix in searches:
        for candidate in candidates:
            if candidate == executable or (require_suffix and UNIT_SUFFIX.search(candidate.name) is None):
                continue
            try:
                metadata = candidate.stat()
            except OSError:
                continue
            if (metadata.st_dev, metadata.st_ino) == (identity.st_dev, identity.st_ino):
                return candidate
            if metadata.st_size != identity.st_size:
                continue
            if image is None:
                image = executable.read_bytes()
            data = candidate.read_bytes()
            if (relocation.from_compiler(data) if relocation is not None else data) == image:
                return candidate
    return None


def compile_tests(
    root: Path, wrapper: list[str], target: Path, arguments: list[str], names: dict[Path, str],
    relocation: reuse.Relocation | None = None, workspace: Path | None = None, *, build: bool = False,
) -> Compilation:
    """Compile one selection's test executables and collect what Cargo reports.

    With `relocation`, Cargo was handed the checkout by its relocatable name
    and reports every path by it; what is recorded names the checkout by its
    real name. With `build`, the selection is a `cargo build` of executables,
    which links no test executable.
    """

    real = relocation.real if relocation is not None else (lambda path: path)
    compiled_workspace = workspace if workspace is not None else root
    if relocation is not None:
        compiled_workspace = relocation.cargo_path(compiled_workspace)
    compilation = Compilation(0, [], [], set(), reuse.Compiled(os.fspath(compiled_workspace)))
    command = [
        *wrapper, *(("build",) if build else ("test",)), "--release", "--locked",
        *(() if build else ("--no-run",)), "--message-format=json-render-diagnostics", *arguments,
    ]

    def output(line: str) -> None:
        record = None
        if line.startswith("{"):
            try:
                record = json.loads(line)
            except ValueError:
                record = None
        if not isinstance(record, dict) or "reason" not in record:
            print(line, end="", flush=True)
            return
        reason = record.get("reason")
        if reason == "compiler-message":
            rendered = record.get("message", {}).get("rendered")
            if rendered:
                print(rendered, end="", file=sys.stderr, flush=True)
        elif reason == "build-script-executed":
            for linked in record.get("linked_paths", ()):
                path = real(str(linked).split("=", 1)[-1])
                if path.startswith(os.fspath(target)):
                    compilation.library_paths.add(path)
            compilation.compiled.scripts.append(
                reuse.ScriptRun(str(record.get("package_id")), str(record.get("out_dir"))))
        elif reason == "compiler-artifact":
            test = bool(record.get("profile", {}).get("test"))
            reported = record.get("executable")
            executable = real(reported) if test and reported else None
            compilation.units.append(Unit(
                real(str(record.get("package_id"))),
                tuple(record.get("target", {}).get("kind", ())),
                str(record.get("target", {}).get("name")),
                tuple(sorted(record.get("features", ()))),
                json.dumps(record.get("profile"), sort_keys=True),
                executable,
                bool(record.get("fresh")),
            ))
            filenames = tuple(str(name) for name in record.get("filenames", ()))
            if any(kind in ("dylib", "cdylib") for kind in record.get("target", {}).get("kind", ())):
                for filename in filenames:
                    if filename.endswith(".so"):
                        parent = os.path.dirname(real(filename))
                        if parent.startswith(os.fspath(target)):
                            compilation.library_paths.add(parent)
            if reported and not test:
                # An uplifted executable: its dep-info is its unit's.
                unit = uplifted_unit(Path(real(reported)), str(record.get("target", {}).get("name")), relocation)
                if unit is not None:
                    filenames += (os.fspath(unit),)
            compilation.compiled.artifacts.append(reuse.Artifact(
                str(record.get("package_id")), str(record.get("manifest_path")),
                tuple(record.get("target", {}).get("kind", ())), filenames,
                str(reported) if reported else None, test,
            ))
            if executable:
                manifest = Path(real(record["manifest_path"]))
                kind = record["target"]["kind"][0]
                compilation.executables.append({
                    "package": package_name(manifest, names),
                    "manifest_path": os.fspath(manifest),
                    "kind": "lib" if kind in LIBRARY_KINDS else kind,
                    "name": record["target"]["name"],
                    "executable": executable,
                })

    compilation.status = supervise(command, cwd=root, output=output).exit_code
    return compilation


def localize(relocation: reuse.Relocation | None, compiled: list[reuse.Compiled]) -> None:
    """Make the executables Cargo linked through the relocatable name name
    this checkout by its own: the checkout's name padded with slashes to the
    same length takes the place of every compiled path's prefix."""

    if relocation is None:
        return
    seen: set[str] = set()
    for invocation in compiled:
        for artifact in invocation.artifacts:
            paths = [artifact.executable] if artifact.executable else []
            if any(kind in ("dylib", "cdylib") for kind in artifact.kinds):
                paths += [name for name in artifact.filenames if name.endswith(".so")]
            for reported in paths:
                path = Path(relocation.real(reported))
                if os.fspath(path) in seen or not path.is_file():
                    continue
                seen.add(os.fspath(path))
                data = path.read_bytes()
                localized = relocation.from_compiler(data)
                if localized == data:
                    continue
                temporary = path.with_name(f".{path.name}.localize-{os.getpid()}")
                try:
                    with open(temporary, "wb") as stream:  # atomic-write: exempt staged sibling; os.replace publishes it whole
                        stream.write(localized)
                    os.chmod(temporary, stat.S_IMODE(path.stat().st_mode))
                    os.replace(temporary, path)
                except BaseException:
                    temporary.unlink(missing_ok=True)
                    raise


def relative_name(root: Path, path: Path) -> str:
    return path.relative_to(root).as_posix()


def manifest_of(root: Path, app: str | None) -> Path:
    """The manifest a build names: the root's, or an app's below this
    checkout, an asset repository's app through the link the job runner keeps
    for its repository, so that Cargo can be handed it by the checkout's
    relocatable name like everything else."""

    if app is None:
        return root / "Cargo.toml"
    repositories = host_repositories()
    if repositories:
        location = AppRoots(root, repositories).locate(app)
        if location.repository is not None:
            return root / location.path / "Cargo.toml"
    return application_directory(root, app) / "Cargo.toml"


def invocation_request(root: Path, record: str, app: str | None, invocations: list[str],
                       target_name: str | None = None, *, fault_executables: bool = False,
                       builds: list[str] | tuple[str, ...] = (), native: str | None = None) -> reuse.Request:
    target = target_directory(root, app, target_name)
    if native is None:
        manifest = manifest_of(root, app)
    else:
        import native_programs
        if app is not None or fault_executables:
            raise RustJobError("a standalone native test build takes neither --app nor --fault-executables")
        program = next((program for program in native_programs.load(root) if program.id == native), None)
        if program is None or program.manifest == "Cargo.toml":
            raise RustJobError("a native test build needs a declared standalone program")
        manifest = root / program.manifest
    document = {
        "kind": "invocations", "record": record, "app": app, "target": relative_name(root, target),
        "manifest": relative_name(root, manifest), "invocations": list(invocations),
    }
    if fault_executables:
        # Another compilation policy, and executables of another kind: never
        # the same entry as the test build of the same selection.
        document["fault_executables"] = True
        document["builds"] = list(builds)
    return reuse.Request(record, target, (manifest,), document)


def export_app_notices(root: Path, request: reuse.Request) -> None:
    """Bring the notice inventory of every app the build compiles up to date
    before the build is timed. Each Cargo invocation exports it again
    (`scripts/cargo.sh`), and so may another job of the same app in this
    checkout; an unchanged inventory is left as it is, but one first written
    during the build would make the checked-test store refuse to keep a build
    whose input changed while it ran."""

    for manifest in request.manifests:
        try:
            app_api.export_notices(root, manifest)
        except app_api.InterfaceError as error:
            raise RustJobError(str(error)) from error


def _workspace_default_manifests(
    app_directory: str,
    app_manifest: str,
    documents: Mapping[str, dict],
) -> set[str]:
    """Every workspace member manifest Cargo resolves by default for `app_manifest`."""

    document = documents.get(app_manifest, {})
    workspace = document.get("workspace")
    if not isinstance(workspace, dict):
        return {app_manifest}
    listed = workspace.get("default-members")
    explicit_defaults = isinstance(listed, list)
    if not explicit_defaults:
        listed = workspace.get("members")
    if not isinstance(listed, list):
        return {app_manifest}
    members = set() if explicit_defaults else {app_manifest}
    for member in listed:
        if not isinstance(member, str):
            continue
        candidate = os.path.normpath(os.path.join(app_directory, member, "Cargo.toml"))
        if candidate in documents:
            members.add(candidate)
    return members or {app_manifest}


def _resolve_package_features(
    documents: Mapping[str, dict],
    requested: Mapping[str, set[str]],
    manifests: Mapping[str, str],
    workspace_manifests: set[str],
    *,
    workspace_only_dev: bool,
) -> tuple[dict[str, set[str]], dict[str, set[str]]]:
    """Propagate requested features to a fixed point and return
    `(active_by_manifest, enabled_by_manifest)`."""

    from test_job_coverage import DEPENDENCY_TABLES, RELEASE_DEPENDENCY_TABLES, _dependencies, _optional
    from test_job_model import directory_of

    pending_by_manifest = {manifest: set(features) for manifest, features in requested.items()}
    active_by_manifest: dict[str, set[str]] = {}
    enabled_by_manifest: dict[str, set[str]] = {}
    grown = True
    while grown:
        grown = False
        for current in list(pending_by_manifest):
            document = documents.get(current, {})
            declared = document.get("features", {})
            declared = declared if isinstance(declared, dict) else {}
            tables = (
                DEPENDENCY_TABLES
                if not workspace_only_dev or current in workspace_manifests
                else RELEASE_DEPENDENCY_TABLES
            )
            dependencies = _dependencies(document, tables)
            enabled = {name for name, value in dependencies if not _optional(value)}
            active: set[str] = set()
            forwarded: dict[str, set[str]] = {}
            pending = list(pending_by_manifest[current])
            while pending:
                feature = pending.pop()
                if feature in active:
                    continue
                active.add(feature)
                if "/" in feature:
                    name, asked = feature.split("/", 1)
                    if not name.endswith("?"):
                        enabled.add(name)
                    forwarded.setdefault(name.removesuffix("?"), set()).add(asked)
                elif feature.startswith("dep:"):
                    enabled.add(feature.removeprefix("dep:"))
                elif feature not in declared:
                    enabled.add(feature)
                else:
                    listed = declared[feature]
                    if isinstance(listed, list):
                        pending.extend(item for item in listed if isinstance(item, str))
            active_by_manifest[current] = active
            enabled_by_manifest[current] = enabled
            for name, value in dependencies:
                if not isinstance(value, dict) or (_optional(value) and name not in enabled):
                    continue
                path = value.get("path")
                if isinstance(path, str):
                    dependency = os.path.normpath(os.path.join(directory_of(current), path, "Cargo.toml"))
                else:
                    dependency = manifests.get(app_api.interface_crate(name, value), "")
                if dependency not in documents:
                    continue
                listed = value.get("features", [])
                wanted = {*(listed if isinstance(listed, list) else ()), *forwarded.get(name, ())}
                if value.get("default-features", value.get("default_features", True)):
                    wanted.add("default")
                if dependency not in pending_by_manifest or not wanted <= pending_by_manifest[dependency]:
                    pending_by_manifest.setdefault(dependency, set()).update(wanted)
                    grown = True
    return active_by_manifest, enabled_by_manifest


def _shared_feature_signature(
    packages: list,
    by_name: Mapping[str, object],
    documents: Mapping[str, dict],
    manifests: Mapping[str, str],
    by_manifest_name: Mapping[str, str],
    app_directory: str,
    app_manifest: str,
    package: str,
    selection: str,
) -> tuple[tuple[str, ...], tuple[str, ...], bool]:
    """Effective resolved feature signature of `package` for one consumer
    `(app, selection)`.

    Workspace members below `app_directory` resolve their dev-dependencies;
    packages outside the app's workspace resolve only normal and build
    dependencies, matching Cargo's non-member dependency resolution.
    """

    from test_job_coverage import RELEASE_DEPENDENCY_TABLES, _cargo_run, _dependencies, _optional, _selection_features
    from test_job_model import lies_under

    package_manifest = manifests[package]
    features, defaults, all_features = _selection_features(selection)
    app_package_name = by_manifest_name[app_manifest]
    command = _cargo_run("", ["test", *shlex.split(selection)])
    selected = command.packages if command and command.packages else (app_package_name,)
    workspace_manifests = {item.manifest for item in packages if lies_under(item.manifest, app_directory)}
    default_members = _workspace_default_manifests(app_directory, app_manifest, documents)

    requested: dict[str, set[str]] = {}
    for member_manifest in default_members:
        member_name = by_manifest_name.get(member_manifest)
        requested[member_manifest] = {"default"} if member_name not in selected or defaults else set()
    requested.setdefault(app_manifest, {"default"} if app_package_name not in selected or defaults else set())
    for name in selected:
        item = by_name.get(name)
        if item is None:
            continue
        wanted = requested.setdefault(item.manifest, set())
        if defaults:
            wanted.add("default")
        wanted.update(feature for feature in features if "/" not in feature)
        if all_features:
            declared = item.document.get("features", {})
            if isinstance(declared, dict):
                wanted.update(declared)
            wanted.update(alias for alias, value in _dependencies(item.document) if _optional(value))
    if all_features:
        pkg_doc = documents.get(package_manifest, {})
        pkg_wanted = requested.setdefault(package_manifest, set())
        declared = pkg_doc.get("features", {})
        if isinstance(declared, dict):
            pkg_wanted.update(declared)
        pkg_wanted.update(
            alias for alias, value in _dependencies(pkg_doc, RELEASE_DEPENDENCY_TABLES) if _optional(value)
        )
    for feature in features:
        if "/" not in feature:
            continue
        name, asked = feature.split("/", 1)
        if name == package:
            requested.setdefault(package_manifest, set()).add(asked)
        elif name in selected and name in by_name:
            requested.setdefault(by_name[name].manifest, set()).add(asked)
        else:
            requested[app_manifest].add(feature)

    active_by_manifest, enabled_by_manifest = _resolve_package_features(
        documents, requested, manifests, workspace_manifests, workspace_only_dev=True
    )
    if package_manifest not in active_by_manifest:
        # Preserve coverage if a consumer reached `package` only through a
        # non-workspace dev-dependency edge in `selected_app_packages`.
        active_by_manifest, enabled_by_manifest = _resolve_package_features(
            documents, requested, manifests, workspace_manifests, workspace_only_dev=False
        )

    pkg_doc = documents.get(package_manifest, {})
    pkg_declared = pkg_doc.get("features", {})
    pkg_declared = pkg_declared if isinstance(pkg_declared, dict) else {}
    pkg_optional = {
        name for name, value in _dependencies(pkg_doc, RELEASE_DEPENDENCY_TABLES) if _optional(value)
    }
    pkg_active = active_by_manifest.get(package_manifest, set())
    pkg_enabled = enabled_by_manifest.get(package_manifest, set())
    effective_features = tuple(sorted(
        feature for feature in pkg_active
        if feature in pkg_declared
        or feature in pkg_optional
        or (feature != "default" and not feature.startswith("dep:") and "/" not in feature)
    ))
    enabled_optional = tuple(sorted(name for name in pkg_optional if name in pkg_enabled))
    cli_no_default = not defaults and "default" in pkg_declared
    return (effective_features, enabled_optional, cli_no_default)


def shared_request(root: Path, record: str, package: str, shared_all_features: bool = False) -> reuse.Request:
    from test_job_coverage import repository_apps, rust_packages, selected_app_packages, _selection_features
    from test_job_model import ModelError, WorkingTree, with_repositories

    target = shared_target_directory(root, package)
    try:
        own = app_api.standalone_test_manifest(root, package)
    except app_api.InterfaceError as error:
        raise RustJobError(str(error)) from error
    if own is not None:
        return reuse.Request(record, target, (own,), {
            "kind": "shared", "record": record, "package": package, "target": relative_name(root, target),
            "test_context": "package-workspace", "manifest": relative_name(root, own),
            "shared_all_features": shared_all_features,
        })
    if shared_all_features:
        raise RustJobError("--shared-all-features requires a package with its own dev-dependency test workspace")
    try:
        tree = with_repositories(root, WorkingTree(root), side="working")
        packages, problems = rust_packages(tree)
        if problems:
            raise ModelError("; ".join(map(str, problems)))
        app_directories = repository_apps(tree.files())
        consumers = selected_app_packages(packages, app_directories)
        by_name = {item.name: item for item in packages}
        documents = {item.manifest: item.document for item in packages}
        manifests = {item.name: item.manifest for item in packages}
        by_manifest_name = {item.manifest: item.name for item in packages}
        best_by_signature: dict[tuple[object, ...], tuple[tuple[object, ...], str, list[str]]] = {}
        for app, graphs in consumers.items():
            app_directory = app_directories[app]
            app_manifest = f"{app_directory}/Cargo.toml"
            app_package = by_manifest_name[app_manifest]
            external = repository_of(app_directory) is not None
            for selection, found in graphs:
                if package not in found:
                    continue
                features, defaults, all_features = _selection_features(selection)
                if not selection or features or not defaults or all_features:
                    arguments = ["-p", package]
                    if features:
                        arguments.extend(["--features", ",".join(sorted(
                            feature if "/" in feature else f"{app_package}/{feature}" for feature in features))])
                    if not defaults:
                        arguments.append("--no-default-features")
                    if all_features:
                        arguments.append("--all-features")
                    signature = _shared_feature_signature(
                        packages, by_name, documents, manifests, by_manifest_name,
                        app_directory, app_manifest, package, selection,
                    )
                    priority = (external, len(arguments) > 2, app, tuple(arguments))
                    current = best_by_signature.get(signature)
                    if current is None or priority < current[0]:
                        best_by_signature[signature] = (priority, app, arguments)
        selections = sorted(
            ([app, arguments] for _, app, arguments in best_by_signature.values()),
            key=lambda item: (item[0], item[1]),
        )
        apps = list(dict.fromkeys(app for app, _ in selections))
    except ModelError as error:
        raise RustJobError(f"cannot tell which apps reach {package}: {error}") from error
    if not apps:
        raise RustJobError(f"no repository app's Cargo.toml reaches {package}, so no app graph builds it")
    manifests = tuple(manifest_of(root, app) for app in apps)
    return reuse.Request(record, target, manifests, {
        "kind": "shared", "record": record, "package": package, "target": relative_name(root, target),
        "apps": [[app, relative_name(root, manifest)] for app, manifest in zip(apps, manifests, strict=True)],
        "selections": selections,
    })


def request_for_command(root: Path, command: str) -> reuse.Request | None:
    """The build a job command runs, or None when it runs no checked test build."""

    arguments = reuse.parse_command(command)
    if arguments is None:
        return None
    try:
        parsed = argument_parser().parse_args(["--root", os.fspath(root), *arguments])
    except SystemExit as error:
        raise RustJobError(f"the job command's build arguments do not parse: {arguments}") from error
    if parsed.shared is not None:
        return shared_request(root, parsed.record, parsed.shared, parsed.shared_all_features)
    return invocation_request(root, parsed.record, parsed.app, parsed.invocation, parsed.target_name,
                              fault_executables=parsed.fault_executables, builds=parsed.build_invocation,
                              native=parsed.native)


def wrapper_for(root: Path, target: Path, manifest: Path | None, relocation: reuse.Relocation | None,
                *, fault_executables: bool = False) -> list[str]:
    wrapper = [os.fspath(root / "scripts" / "cargo.sh")]
    if manifest is not None:
        wrapper += ["--manifest-path", os.fspath(manifest)]
    wrapper += ["--target-dir", os.fspath(target)]
    if relocation is not None:
        wrapper += ["--relocatable-root", os.fspath(relocation.alias)]
    if fault_executables:
        wrapper.append("--fault-executables")
    return wrapper


class Usage:
    """The time and the CPU time of the compilations this process waits for."""

    def __init__(self) -> None:
        self.started = time.monotonic()
        self.before = resource.getrusage(resource.RUSAGE_CHILDREN)

    def build(self, status: int, compiled: list[reuse.Compiled], record: dict | None) -> reuse.Build:
        after = resource.getrusage(resource.RUSAGE_CHILDREN)
        cpu = (after.ru_utime + after.ru_stime) - (self.before.ru_utime + self.before.ru_stime)
        return reuse.Build(status, compiled, record, time.monotonic() - self.started, max(0.0, cpu))


def write_record(root: Path, record: str, document: dict) -> None:
    path = record_path(root, record)
    path.parent.mkdir(parents=True, exist_ok=True)
    descriptor, temporary = tempfile.mkstemp(prefix=f".{path.name}.", dir=path.parent)
    try:
        with os.fdopen(descriptor, "w", encoding="utf-8") as stream:
            json.dump(document, stream, indent=1, sort_keys=True)
            stream.write("\n")
        os.replace(temporary, path)
    finally:
        Path(temporary).unlink(missing_ok=True)


def build(root: Path, record: str, app: str | None, invocations: list[str],
          target_name: str | None = None, *, fault_executables: bool = False,
          builds: list[str] | tuple[str, ...] = (), native: str | None = None) -> int:
    if not invocations and not builds:
        raise RustJobError("a build names at least one --invocation")
    if builds and not fault_executables:
        raise RustJobError("a --build-invocation compiles fault executables, so it needs --fault-executables")
    if fault_executables and (app is not None or target_name is None):
        raise RustJobError("fault executables are a root workspace build in a target of their own: "
                           "--fault-executables takes --target-name and no --app")
    if app is not None and not (application_directory(root, app) / "Cargo.toml").is_file():
        raise RustJobError(f"app {app} ({application_directory(root, app)}) is not a repository app with a Cargo "
                           "manifest")
    request = invocation_request(root, record, app, invocations, target_name,
                                 fault_executables=fault_executables, builds=builds, native=native)
    selections = [(invocation, False) for invocation in invocations] + [(selection, True) for selection in builds]

    def compile(relocation: reuse.Relocation | None) -> reuse.Build:
        usage = Usage()
        target = request.target
        manifest = request.manifests[0]
        wrapper = wrapper_for(root, target, manifest if app is not None or native is not None else None, relocation,
                              fault_executables=fault_executables)
        names: dict[Path, str] = {}
        executables: list[dict[str, object]] = []
        library_paths: set[str] = set()
        compiled: list[reuse.Compiled] = []
        if relocation is None:
            reuse.forget_target(target)
        for index, (invocation, is_build) in enumerate(selections):
            if is_build:
                print(f"Compiling the fault executables of: cargo build {invocation}", flush=True)
            else:
                print(f"Compiling the test executables of: cargo test {invocation}", flush=True)
            compilation = compile_tests(root, wrapper, target, shlex.split(invocation), names, relocation,
                                        manifest.parent, build=is_build)
            compiled.append(compilation.compiled)
            if compilation.status:
                return usage.build(compilation.status, compiled, None)
            executables.extend({"invocation": index, **entry} for entry in compilation.executables)
            library_paths |= compilation.library_paths
        localize(relocation, compiled)
        document = {
            "schema": RECORD_SCHEMA,
            "app": app,
            "target_directory": os.fspath(target),
            "invocations": invocations,
            "library_paths": sorted(library_paths),
            "executables": executables,
        }
        if builds:
            document["builds"] = list(builds)
        write_record(root, record, document)
        print(f"Recorded {len(executables)} test executables as {record}.", flush=True)
        return usage.build(0, compiled, document)

    from build_cache import forwarded_target_use
    # Retain the target through reuse/localization and record publication too.
    with forwarded_target_use(root, request.target):
        export_app_notices(root, request)
        return reuse.Session(root, request, write_record=write_record).run(compile)


@dataclass(frozen=True)
class Graph:
    """One distinct build of a shared crate's tests, and the apps that build it."""

    identity: str
    apps: tuple[str, ...]
    executables: tuple[dict[str, object], ...]


def graph_identity(units: list[Unit]) -> str:
    """The digest of what Cargo built: equal exactly when every unit is."""

    described = sorted(json.dumps(unit.described) for unit in units)
    return hashlib.sha256(json.dumps(described).encode("utf-8")).hexdigest()


def graphs_of(package: str, compilations: list[tuple[str, Compilation]]) -> list[Graph]:
    """The distinct graphs among the apps' builds of `package`, in app order.

    The builds share one target and ran in this order, so an app that joins an
    earlier graph found its test executables fresh: an executable Cargo linked
    again, or one two different graphs share, would leave the record running
    the wrong build for one of them, and is refused rather than recorded.
    """

    graphs: list[Graph] = []
    for app, compilation in compilations:
        identity = graph_identity(compilation.units)
        earlier = next((index for index, graph in enumerate(graphs) if graph.identity == identity), None)
        if earlier is not None:
            relinked = sorted(unit.name for unit in compilation.units if unit.executable and not unit.fresh)
            if relinked:
                raise RustJobError(
                    f"Cargo linked the test executables of {package} ({', '.join(relinked)}) again for app "
                    f"{app}, whose graph is the one {graphs[earlier].apps[0]} built: the two builds differ in "
                    "something Cargo does not report, so one executable cannot stand for both")
            graph = graphs[earlier]
            graphs[earlier] = Graph(graph.identity, (*graph.apps, app), graph.executables)
            continue
        paths = {str(entry["executable"]) for entry in compilation.executables}
        for graph in graphs:
            shared = paths & {str(entry["executable"]) for entry in graph.executables}
            if shared:
                raise RustJobError(
                    f"apps {graph.apps[0]} and {app} build different graphs of {package} into the same test "
                    f"executable {sorted(shared)[0]}; the record cannot keep both")
        graphs.append(Graph(identity, (app,), tuple(compilation.executables)))
    return graphs


def build_shared(root: Path, record: str, package: str, shared_all_features: bool = False) -> int:
    request = shared_request(root, record, package, shared_all_features)
    standalone = request.document.get("test_context") == "package-workspace"
    if standalone:
        apps = [request.document["manifest"]]
        selections = [[apps[0], ["-p", package, *(["--all-features"] if shared_all_features else [])]]]
    else:
        apps = [app for app, _manifest in request.document["apps"]]
        selections = request.document["selections"]

    def compile(relocation: reuse.Relocation | None) -> reuse.Build:
        usage = Usage()
        target = request.target
        names: dict[Path, str] = {}
        library_paths: set[str] = set()
        compilations: list[tuple[str, Compilation]] = []
        compiled: list[reuse.Compiled] = []
        if relocation is None:
            reuse.forget_target(target)
        manifests = dict(zip(apps, request.manifests, strict=True))
        for app, arguments in selections:
            manifest = manifests[app]
            context = "its own locked workspace" if standalone else f"app {app}'s graph"
            print(f"Compiling the test executables of {package} in {context}: cargo test {shlex.join(arguments)}",
                  flush=True)
            compilation = compile_tests(root, wrapper_for(root, target, manifest, relocation), target,
                                        arguments, names, relocation, manifest.parent)
            compiled.append(compilation.compiled)
            if compilation.status:
                return usage.build(compilation.status, compiled, None)
            compilations.append((app, compilation))
            library_paths |= compilation.library_paths
        if standalone:
            compilation = compilations[0][1]
            graphs = [Graph(graph_identity(compilation.units), (), tuple(compilation.executables))]
            print(f"{package} is built in its own workspace, including its dev dependencies:", flush=True)
        else:
            graphs = graphs_of(package, compilations)
            print(f"{package} is built in {len(graphs)} distinct "
                  f"{'graph' if len(graphs) == 1 else 'graphs'} across {len(apps)} "
                  f"{'app' if len(apps) == 1 else 'apps'}:", flush=True)
        for number, graph in enumerate(graphs, 1):
            print(f"  graph {number} ({graph.identity[:12]}): "
                  f"{request.document['manifest'] if standalone else ', '.join(graph.apps)}", flush=True)
        executables = [
            {"invocation": 0, "graph": index, **entry}
            for index, graph in enumerate(graphs) for entry in graph.executables
        ]
        localize(relocation, compiled)
        document = {
            "schema": RECORD_SCHEMA,
            "app": None,
            "shared": package,
            "target_directory": os.fspath(target),
            "invocations": [shlex.join(arguments) for _, arguments in selections],
            "library_paths": sorted(library_paths),
            "graphs": [{"identity": graph.identity, "apps": list(graph.apps)} for graph in graphs],
            "executables": executables,
        }
        if standalone:
            document["test_context"] = "package-workspace"
            document["test_manifest"] = request.document["manifest"]
        write_record(root, record, document)
        print(f"Recorded {len(executables)} test executables as {record}.", flush=True)
        return usage.build(0, compiled, document)

    from build_cache import forwarded_target_use
    # Retain the target through reuse/localization and record publication too.
    with forwarded_target_use(root, request.target):
        export_app_notices(root, request)
        return reuse.Session(root, request, write_record=write_record).run(compile)


# ---------------------------------------------------------------------------
# Running
# ---------------------------------------------------------------------------


@dataclass(frozen=True)
class Executable:
    package: str
    manifest_path: Path
    kind: str
    name: str
    path: Path


def read_record(root: Path, record: str) -> dict:
    path = record_path(root, record)
    try:
        document = json.loads(path.read_text(encoding="utf-8"))
    except FileNotFoundError as error:
        raise RustJobError(
            f"no test executables are recorded as {record}; its build job has not run in this checkout"
        ) from error
    except (OSError, ValueError) as error:
        raise RustJobError(f"the record {path} is unreadable: {error}") from error
    if not isinstance(document, dict) or document.get("schema") != RECORD_SCHEMA:
        raise RustJobError(f"the record {path} is not a test executable record")
    return document


def find_executable(document: dict, package: str, kind: str, name: str) -> Executable:
    matches = [
        entry for entry in document.get("executables", ())
        if entry.get("package") == package and entry.get("kind") == kind and entry.get("name") == name
    ]
    if not matches:
        raise RustJobError(f"the record holds no {kind} target {name!r} of package {package!r}")
    if len({entry["executable"] for entry in matches}) != 1:
        raise RustJobError(f"the record holds more than one {kind} target {name!r} of package {package!r}")
    entry = matches[0]
    return Executable(package, Path(entry["manifest_path"]), kind, name, Path(entry["executable"]))


def find_executables(document: dict, package: str, kind: str, name: str) -> list[tuple[tuple[str, ...], Executable]]:
    """Every executable a run of this target starts, with the apps whose graph
    it was built in: one per graph for a shared crate's record, and the one
    executable, built for no graph of its own, for any other record."""

    graphs = document.get("graphs")
    if document.get("shared") is None or not isinstance(graphs, list):
        return [((), find_executable(document, package, kind, name))]
    if not graphs:
        raise RustJobError("the record holds no graph")
    found = []
    for index, graph in enumerate(graphs):
        apps = tuple(graph.get("apps", ())) if isinstance(graph, dict) else ()
        within = {**document, "executables": [
            entry for entry in document.get("executables", ()) if entry.get("graph") == index]}
        try:
            found.append((apps, find_executable(within, package, kind, name)))
        except RustJobError as error:
            raise RustJobError(f"in the graph of {', '.join(apps) or f'graph {index + 1}'}: {error}") from error
    return found


def test_environment(
    root: Path, document: dict, executable: Executable, build_id: str,
    outer: dict[str, str] | None = None, shared_build_id: str | None = None,
) -> dict[str, str]:
    """What Cargo would give this executable, over `scripts/cargo.sh`'s base.

    An app's or a shared crate's tests are also told `shared_build_id`, the
    SeedDesk revision whose shared crates they were compiled with, as
    `scripts/cargo.sh` tells them when it runs them.
    """

    outer = os.environ if outer is None else outer
    account = pwd.getpwuid(os.getuid())
    environment = {
        "HOME": account.pw_dir,
        "USER": account.pw_name,
        "LOGNAME": account.pw_name,
        "PATH": SANITIZED_PATH,
        "LANG": "C.UTF-8",
        "LC_ALL": "C.UTF-8",
        # As `scripts/cargo.sh` runs every test. The runtime gives each test
        # process a short temporary directory inside its home; this one is
        # where a runtime outside a job makes its own root.
        "TMPDIR": "/tmp",
        "TMP": "/tmp",
        "TEMP": "/tmp",
        "RUSTUP_HOME": os.fspath(rust_toolchain.selected_rustup_home(outer)),
        "RUSTUP_TOOLCHAIN": rust_toolchain.checkout_toolchain(root),
        "CARGO_PKG_NAME": executable.package,
        "CARGO_MANIFEST_DIR": os.fspath(executable.manifest_path.parent),
        "CARGO_MANIFEST_PATH": os.fspath(executable.manifest_path),
        "CARGO_CRATE_NAME": executable.name.replace("-", "_"),
        "SEEDDESK_RUST_TEST_TARGET": f"{executable.kind}:{executable.name}",
        "SEEDDESK_BUILD_ID": build_id,
    }
    if outer.get("SEEDDESK_MERGE_TOOLCHAIN_ROOT"):
        environment["SEEDDESK_MERGE_TOOLCHAIN_ROOT"] = outer["SEEDDESK_MERGE_TOOLCHAIN_ROOT"]
    if executable.kind == "bin":
        environment["CARGO_BIN_NAME"] = executable.name
    target = Path(document["target_directory"])
    if document.get("app") is None and document.get("shared") is None:
        environment["SEEDDESK_APP_CATALOG_JSON"] = os.fspath(target / APP_CATALOG_JSON)
    else:
        environment["SEEDDESK_APP_BUILD_ID"] = build_id
        if shared_build_id is not None:
            environment["SEEDDESK_SHARED_BUILD_ID"] = shared_build_id
    library_paths = [*document.get("library_paths", ()), os.fspath(target / "release" / "deps"),
                     os.fspath(target / "release")]
    environment["LD_LIBRARY_PATH"] = os.pathsep.join(library_paths)
    for name in PASSED_THROUGH:
        if outer.get(name):
            environment[name] = outer[name]
    evidence = failure_evidence_directory(outer)
    if evidence is not None:
        environment[FAILURE_EVIDENCE_ENV] = os.fspath(evidence)
    return environment


def listed_tests(executable: Executable, environment: dict[str, str]) -> list[str]:
    completed = subprocess.run(
        [os.fspath(executable.path), "--list"], cwd=executable.manifest_path.parent,
        env=environment, capture_output=True, text=True, check=False,
    )
    if completed.returncode != 0:
        raise RustJobError(
            f"{executable.path.name} could not list its tests: {completed.stderr.strip()[-2000:]}"
        )
    return [line[: -len(": test")] for line in completed.stdout.splitlines() if line.endswith(": test")]


def under(name: str, modules: list[str]) -> bool:
    return any(name.startswith(f"{module}::") for module in modules)


# `test_job_runner.ONLY_ENVIRONMENT`: the tests a diagnosis narrows a job to.
ONLY_ENV = "SEEDDESK_TEST_JOB_ONLY"
# `test_job_runner.FOCUS_ENVIRONMENT`: the tests a Flake Gate run repeats,
# those of the changed test files it proves. Unlike ONLY, a focus that
# matches none of the job's tests runs the whole job: a changed shared
# helper may affect every test.
FOCUS_ENV = "SEEDDESK_TEST_JOB_FOCUS"


def focus_entries() -> list[str]:
    return [entry for entry in os.environ.get(FOCUS_ENV, "").splitlines() if entry.strip()]


def narrowed(names: list[str], only: list[str]) -> list[str]:
    """The tests of `names` that are one of `only` or lie below one, and
    those an entry `::<name>` names wherever they lie
    (`flake_gate.file_focus`)."""

    leaves = tuple(entry for entry in only if entry.startswith("::"))
    return [name for name in names if name in only or under(name, only) or name.endswith(leaves)]


def select(
    names: list[str], modules: list[str], excepted: list[str], registered: list[str] | None,
) -> list[str] | None:
    """The exact test names to run, or `None` for every test of the executable."""

    if registered is not None:
        missing = sorted(set(registered) - set(names))
        if missing:
            raise RustJobError("the test list registers tests this executable does not have: "
                               + ", ".join(missing[:10]))
        return list(registered)
    if modules:
        return [name for name in names if under(name, modules)]
    if excepted:
        return [name for name in names if not under(name, excepted)]
    return None


def registered_tests(path: Path, kind: str, name: str) -> list[str]:
    from desktop_tests import read_list

    try:
        targets = read_list(path)
    except (OSError, ValueError) as error:
        raise RustJobError(f"the test list {path} is unusable: {error}") from error
    for target in targets:
        if target["kind"] == kind and target["name"] == name:
            return list(target["tests"])
    return []


# libtest's options that take the next word as their value.
LIBTEST_VALUE_OPTIONS = frozenset((
    "--skip", "--test-threads", "--logfile", "--color", "--format", "-Z", "--shuffle-seed",
))


def libtest_filters(libtest: list[str]) -> list[str]:
    """The test-name filters and `--exact` among libtest arguments."""

    found: list[str] = []
    index = 0
    while index < len(libtest):
        argument = libtest[index]
        if argument in LIBTEST_VALUE_OPTIONS:
            index += 2
            continue
        if argument == "--exact" or not argument.startswith("-"):
            found.append(argument)
        index += 1
    return found


def refuse_libtest_filters(libtest: list[str]) -> None:
    filters = libtest_filters(libtest)
    if not filters:
        return
    job = os.environ.get("SEEDDESK_JOB_ID") or "<job>"
    raise RustJobError(
        f"run selects its tests itself and passes them as --exact names, so it takes no test-name filter "
        f"or --exact ({' '.join(filters)}). Narrow the job instead: make job ID={job} ONLY='<full test path "
        "or module prefix>'. For HeadlessSession tests (compositor::headless), "
        "python3 -B scripts/headless_test.py NAME... builds what they need and runs only those.")


def run(root: Path, record: str, package: str, target: str, modules: list[str], excepted: list[str],
        test_list: Path | None, libtest: list[str], frame_directory: Path | None = None) -> int:
    from build_cache import target_use
    refuse_libtest_filters(libtest)
    document = read_record(root, record)
    for _ in range(3):
        directory = Path(document['target_directory'])
        with target_use(root, directory) as lease:
            # A build may republish before releasing the exclusive lease
            # this reader waits for. Use the completed record protected by
            # our shared lease, including its executable and library paths.
            document = read_record(root, record)
            if Path(document['target_directory']) != directory:
                # A different target needs its own lease. Release this one
                # first, and bound churn without ever executing unprotected.
                continue
            return _run_locked(root, document, package, target, modules, excepted, test_list, libtest, lease,
                               frame_directory)
    raise RustJobError('test build record kept changing target directories while acquiring a lease; retry the job')


def _run_locked(
    root: Path, document: dict, package: str, target: str, modules: list[str], excepted: list[str],
    test_list: Path | None, libtest: list[str], lease: int, frame_directory: Path | None = None,
) -> int:
    kind, _, name = target.partition(":")
    if kind not in TARGET_KINDS or not name:
        raise RustJobError(f"{target!r} is not a KIND:NAME test target")
    if sum(bool(value) for value in (modules, excepted, test_list)) > 1:
        raise RustJobError("choose one of --module, --except-module and --test-list")
    executables = find_executables(document, package, kind, name)
    for _apps, executable in executables:
        if not executable.path.is_file():
            raise RustJobError(f"{executable.path} is missing; run the build job that records {record}")
    registered = None
    if test_list is not None:
        registered = registered_tests(test_list if test_list.is_absolute() else root / test_list, kind, name)
        if not registered:
            raise RustJobError(f"{test_list} registers no test of the {kind} target {name}")
    # An app's tests carry the identity of the repository its sources are
    # checked out in: an asset repository's revision for one of its apps.
    app = document.get("app")
    sources = build_identity_root(root, application_directory(root, app)) if isinstance(app, str) else root
    build_id = checkout_build_id(sources)
    # Their shared crates are this checkout's whichever repository the app's
    # own sources come from.
    shared_build_id = build_id if sources == root else checkout_build_id(root)
    # Made before any test runs, so the runtime can keep it writable and a
    # sealed test can keep it bound; the job runner removes it unused.
    evidence = failure_evidence_directory(os.environ)
    if evidence is not None:
        evidence.mkdir(parents=True, exist_ok=True)
    focus = focus_entries()
    if focus:
        # A focus holds for the whole job: where it matches no test of any of
        # the job's executables, every test of the job runs.
        focused = any(narrowed(available_tests(executable, test_environment(
                          root, document, executable, build_id, shared_build_id=shared_build_id),
                          modules, excepted, registered), focus)
                      for _apps, executable in executables)
        if not focused:
            print(f"The focus {' '.join(focus)} names no test of this job, so every test of the job runs.",
                  flush=True)
            focus = []
    status = 0
    for number, (apps, executable) in enumerate(executables, 1):
        if apps:
            print(f"Graph {number} of {len(executables)}, as {', '.join(apps)} "
                  f"{'builds' if len(apps) == 1 else 'build'} {package}:", flush=True)
        environment = test_environment(root, document, executable, build_id, shared_build_id=shared_build_id)
        if frame_directory is not None:
            environment[FRAME_DIRECTORY_ENV] = os.fspath(frame_directory)
        outcome = run_executable(
            executable, environment,
            modules, excepted, registered,
            libtest, lease=lease, focus=focus)
        status = status or outcome
    return status


def available_tests(executable: Executable, environment: dict[str, str], modules: list[str], excepted: list[str],
                    registered: list[str] | None) -> list[str]:
    """Every test the job's selection runs of `executable`."""

    listed = listed_tests(executable, environment)
    selection = select(listed, modules, excepted, registered)
    return listed if selection is None else selection


def run_executable(
    executable: Executable, environment: dict[str, str], modules: list[str], excepted: list[str],
    registered: list[str] | None, libtest: list[str], *, lease: int | None = None,
    focus: list[str] | None = None,
) -> int:
    kind, name = executable.kind, executable.name
    only = [entry for entry in os.environ.get(ONLY_ENV, "").splitlines() if entry.strip()]
    selection = None
    if registered is not None or modules or excepted or only or focus:
        listed = listed_tests(executable, environment)
        selection = select(listed, modules, excepted, registered)
        if only:
            available = listed if selection is None else selection
            selection = narrowed(available, only)
        if focus:
            focused = narrowed(listed if selection is None else selection, focus)
            if not focused:
                print(f"No focused test is in {executable.package} {kind} target {name} "
                      f"({executable.path.name}); it is left out.", flush=True)
                return 0
            selection = focused
        if not selection:
            what = f"ONLY={' '.join(only)} within the job's selection" if only else "the selection"
            detail = "\n" + only_hints(available, only, "::") if only else ""
            raise RustJobError(f"{what} matched no test of the {kind} target {name}{detail}")
    arguments = [*libtest] if selection is None else ["--exact", *selection, *libtest]
    described = "every test" if selection is None else f"{len(selection)} selected tests"
    print(f"Running {described} of {executable.package} {kind} target {name} ({executable.path.name}).",
          flush=True)
    command = [sys.executable, "-B", os.fspath(SCRIPTS / "rust_test_runtime.py"),
               os.fspath(executable.path), *arguments]
    from compiler_cache import inherited_descriptors
    descriptors = inherited_descriptors() + (() if lease is None else (lease,))
    return supervise(
        command, environment=environment, cwd=executable.manifest_path.parent,
        output=lambda line: print(line, end="", flush=True), merge_stderr=True,
        pass_fds=tuple(dict.fromkeys(descriptors)),
    ).exit_code


def argument_parser() -> argparse.ArgumentParser:
    """The command line both job commands and the coverage check read."""

    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--root", type=Path, default=Path.cwd(),
                        help="the checkout whose records and sources to use (default: working directory)")
    commands = parser.add_subparsers(dest="command", required=True)
    build_parser = commands.add_parser("build")
    build_parser.add_argument("--record", required=True)
    build_parser.add_argument("--app")
    build_parser.add_argument("--native", help="a standalone program declared in config/programs.json")
    build_parser.add_argument("--target-name")
    build_parser.add_argument("--invocation", action="append", default=[])
    build_parser.add_argument("--build-invocation", action="append", default=[],
                              help="a `cargo build` selection of fault executables (needs --fault-executables)")
    build_parser.add_argument("--fault-executables", action="store_true",
                              help="this build's executables become the runtime's fault executables")
    build_parser.add_argument("--shared", metavar="PACKAGE",
                              help="compile this shared crate's tests once in every distinct app graph")
    build_parser.add_argument("--shared-all-features", action="store_true",
                              help="with --shared, enable all features of its own package test workspace")
    build_parser.add_argument("--cargo-jobs-at-most", type=positive, metavar="N",
                              help="compile with at most N Cargo jobs, never more than the pool admitted")
    run_parser = commands.add_parser("run")
    run_parser.add_argument("--record", required=True)
    run_parser.add_argument("--package", required=True)
    run_parser.add_argument("--target", required=True)
    run_parser.add_argument("--module", action="append", default=[])
    run_parser.add_argument("--except-module", action="append", default=[])
    run_parser.add_argument("--test-list", type=Path)
    run_parser.add_argument("--test-threads-at-most", type=positive, metavar="N",
                            help="run at most N tests at once, never more than the pool admitted")
    run_parser.add_argument("--frame-directory", type=Path, metavar="DIRECTORY",
                            help="name DIRECTORY to the tests as SEEDDESK_APP_FRAME_DIR, where a test keeping "
                                 "pictures or footage writes them; a diagnostic's option, never a job's")
    run_parser.add_argument("libtest", nargs="*")
    return parser


def positive(value: str) -> int:
    if not (value.isascii() and value.isdigit() and int(value) >= 1):
        raise argparse.ArgumentTypeError(f"{value!r} is not a positive whole number")
    return int(value)


#: Where a job's admitted parallelism reaches what it runs: the Cargo job count
#: `scripts/cargo.sh` takes as the gate budget, and the test runtime's worker
#: count (`SEEDDESK_TEST_WORKER_CPUS`).
CARGO_JOBS_ENV = "SEEDDESK_GATE_CARGO_JOBS"
TEST_THREADS_ENV = "RUST_TEST_THREADS"
#: On hosts with at most this much physical RAM, compiling multiple workspace
#: test targets side by side (`CARGO_BUILD_JOBS > 1`) can spill past physical
#: RAM into swap; cap Cargo build jobs to 1 so peak memory stays within RAM.
LOW_MEMORY_CARGO_BUILD_BYTES = 10 * 1024 * 1024 * 1024


def host_physical_ram_bytes() -> int | None:
    """Return host physical RAM in bytes, or None when unavailable."""

    try:
        pages = os.sysconf("SC_PHYS_PAGES")
        page_size = os.sysconf("SC_PAGE_SIZE")
    except (AttributeError, OSError, ValueError):
        return None
    if pages <= 0 or page_size <= 0:
        return None
    return int(pages) * int(page_size)


def effective_build_cargo_jobs_ceiling(declared: int | None,
                                       *,
                                       fault_executables: bool = False,
                                       total_ram_bytes: int | None = None) -> int | None:
    """Lower Cargo build job parallelism on memory-constrained hosts.

    On <= 10 GiB hosts, unstripped `--fault-executables` builds (which keep
    line tables across large workspace test binaries) cap at 1 Cargo job to
    stay within physical RAM; ordinary checked test builds cap at 2.
    """

    ram = host_physical_ram_bytes() if total_ram_bytes is None else total_ram_bytes
    if ram is not None and ram <= LOW_MEMORY_CARGO_BUILD_BYTES:
        limit = 1 if fault_executables else 2
        return limit if declared is None else min(declared, limit)
    return declared


def at_most(environment: dict[str, str], name: str, ceiling: int | None) -> None:
    """Lower the parallelism `name` admits to `ceiling`, never raise it.

    A job whose memory grows with how much of it runs at once declares a
    ceiling in its command: the Mutator's frontend tests held
    5.1 GiB at 24 tests at once and 2.8 GiB at 12 in the same 37 s, and the
    root package's all-features test build 10.2 GiB with 24 Cargo jobs and
    8.9 GiB with 12, no slower. Where the pool admitted fewer, or named
    nothing and the process may use fewer CPUs, the job keeps that."""

    if ceiling is None:
        return
    declared = environment.get(name, "")
    worker_cpus = environment.get("SEEDDESK_TEST_WORKER_CPUS", "")
    if declared.isascii() and declared.isdigit() and int(declared) >= 1:
        admitted = int(declared)
    elif worker_cpus.isascii() and worker_cpus.isdigit() and int(worker_cpus) >= 1:
        admitted = int(worker_cpus)
    else:
        admitted = len(os.sched_getaffinity(0))
    environment[name] = str(min(ceiling, admitted))


def main(argv: list[str] | None = None) -> int:
    arguments = argument_parser().parse_args(argv)
    root = arguments.root.resolve()
    if arguments.command == "build":
        at_most(os.environ, CARGO_JOBS_ENV,
                effective_build_cargo_jobs_ceiling(
                    arguments.cargo_jobs_at_most,
                    fault_executables=arguments.fault_executables,
                ))
    else:
        at_most(os.environ, TEST_THREADS_ENV, arguments.test_threads_at_most)
    try:
        if arguments.command == "build":
            if arguments.shared is None:
                if arguments.shared_all_features:
                    raise RustJobError("--shared-all-features needs --shared")
                return build(root, arguments.record, arguments.app, arguments.invocation, arguments.target_name,
                             fault_executables=arguments.fault_executables, builds=arguments.build_invocation,
                             native=arguments.native)
            if arguments.app is not None or arguments.invocation or arguments.target_name is not None \
                    or arguments.fault_executables or arguments.build_invocation or arguments.native is not None:
                raise RustJobError("a --shared build compiles `-p PACKAGE` in every app graph, in a target "
                                   "of its own, so it takes neither --app, --target-name nor --invocation")
            return build_shared(root, arguments.record, arguments.shared, arguments.shared_all_features)
        return run(
            root, arguments.record, arguments.package, arguments.target, arguments.module,
            arguments.except_module, arguments.test_list, arguments.libtest,
            None if arguments.frame_directory is None else arguments.frame_directory.resolve(),
        )
    except RustJobError as error:
        print(f"Rust test job: {error}", file=sys.stderr)
        return 2


if __name__ == "__main__":
    raise SystemExit(command_main(main))
