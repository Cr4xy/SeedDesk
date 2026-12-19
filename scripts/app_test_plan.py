#!/usr/bin/env python3
"""One repository application's exact Cargo graph, asked of trusted Cargo.

`scripts/app_catalog.py` reads it to run a shared `crates/apps/` package's
tests once for every application whose resolved graph of that package is
identical, and `scripts/app_dependency_cache.py` keys its seeded library units
on the same graph identity.
"""

from __future__ import annotations

from dataclasses import dataclass
import hashlib
import json
import os
from pathlib import Path
import stat
import subprocess
import sys
import tomllib
from typing import Protocol


SCRIPTS = Path(__file__).resolve().parent
if os.fspath(SCRIPTS) not in sys.path:
    sys.path.insert(0, os.fspath(SCRIPTS))
from dependency_security_attempt import (  # noqa: E402
    ATTEMPT_REQUIRED_ENVIRONMENT,
    AttemptError,
    inherited_attempt_descriptors,
)


SHARED_APP_CRATE_PREFIX = "crates/apps/"
MAX_METADATA_BYTES = 32 * 1024 * 1024
MAX_LOCKFILE_BYTES = 16 * 1024 * 1024


class PlanError(RuntimeError):
    """An application's Cargo graph could not be trusted."""


class ApplicationLike(Protocol):
    identifier: str
    directory: Path
    cargo_manifest: Path


@dataclass(frozen=True)
class SharedTestResolution:
    """One shared local package under one exact resolved test graph."""

    package: str
    manifest: Path
    fingerprint: str


@dataclass(frozen=True)
class ApplicationGraph:
    """The local source closure and shared-test identities of one app."""

    identifier: str
    local_input_directories: tuple[str, ...]
    shared_tests: tuple[SharedTestResolution, ...]


def _repository_path(root: Path, path: Path, label: str) -> str:
    try:
        relative = path.resolve().relative_to(root)
    except (OSError, ValueError) as error:
        raise PlanError(f"{label} is outside the repository: {path}") from error
    value = relative.as_posix()
    if not value or value == ".":
        raise PlanError(f"{label} does not name a bounded repository input")
    return value


def _metadata_document(output: str) -> dict[str, object]:
    selected: dict[str, object] | None = None
    notices: list[str] = []
    for line in output.splitlines():
        try:
            candidate = json.loads(line)
        except json.JSONDecodeError:
            notices.append(line)
            continue
        if (
            isinstance(candidate, dict)
            and isinstance(candidate.get("packages"), list)
            and isinstance(candidate.get("resolve"), dict)
        ):
            if selected is not None:
                raise PlanError("Cargo metadata returned more than one graph document")
            selected = candidate
        else:
            notices.append(line)
    for notice in notices:
        print(notice)
    if selected is None:
        raise PlanError("Cargo metadata returned no resolved graph document")
    return selected


def _profile_test_contract(manifest: Path) -> object:
    try:
        document = tomllib.loads(manifest.read_text(encoding="utf-8"))
    except (OSError, UnicodeError, tomllib.TOMLDecodeError) as error:
        raise PlanError(f"cannot read application test profile {manifest}: {error}") from error
    profile = document.get("profile", {})
    if not isinstance(profile, dict):
        raise PlanError(f"application Cargo profile is not a table: {manifest}")
    test = profile.get("release", {})
    if not isinstance(test, dict):
        raise PlanError(f"application test profile is not a table: {manifest}")
    # Include the complete release profile rather than guessing which package
    # selectors Cargo will apply. This may preserve an extra execution; it can
    # never merge two builds whose code generation differs. The policy name is
    # the checked-test compilation `scripts/cargo.sh` lays over that profile;
    # v2 is the one without link-time optimization and with sixteen codegen
    # units, so a receipt sealed under the earlier code generation never
    # answers for this one.
    return {"cargo_profile": "release", "test_policy": "checked-compact-v2", "settings": test}


def _locked_packages(manifest: Path) -> dict[tuple[str, str, str], object]:
    """Return exact external lock records, excluding the app-specific root."""

    lockfile = manifest.parent / "Cargo.lock"
    try:
        metadata = lockfile.lstat()
        if stat.S_ISLNK(metadata.st_mode) or not stat.S_ISREG(metadata.st_mode):
            raise PlanError(f"application lockfile is not a real regular file: {lockfile}")
        if metadata.st_size > MAX_LOCKFILE_BYTES:
            raise PlanError(
                f"application lockfile exceeds {MAX_LOCKFILE_BYTES} bytes: {lockfile}"
            )
        document = tomllib.loads(lockfile.read_text(encoding="utf-8"))
    except PlanError:
        raise
    except (OSError, UnicodeError, tomllib.TOMLDecodeError) as error:
        raise PlanError(f"cannot read application lockfile {lockfile}: {error}") from error
    raw_packages = document.get("package")
    if not isinstance(raw_packages, list):
        raise PlanError(f"application lockfile has no package array: {lockfile}")
    packages: dict[tuple[str, str, str], object] = {}
    for package in raw_packages:
        if not isinstance(package, dict):
            raise PlanError(f"application lockfile has a malformed package: {lockfile}")
        name = package.get("name")
        version = package.get("version")
        source = package.get("source")
        if source is None:
            continue
        if not all(isinstance(value, str) for value in (name, version, source)):
            raise PlanError(
                f"application lockfile has a malformed external package: {lockfile}"
            )
        key = (name, version, source)
        if key in packages:
            raise PlanError(
                f"application lockfile repeats external package {name} {version}: {lockfile}"
            )
        packages[key] = package
    return packages


def _graph_fingerprint(
    package_id: str,
    nodes: dict[str, dict[str, object]],
    packages: dict[str, dict[str, object]],
    locked_packages: dict[tuple[str, str, str], object],
    root: Path,
    profile_test: object,
) -> str:
    pending = [package_id]
    reached: set[str] = set()
    while pending:
        current = pending.pop()
        if current in reached:
            continue
        node = nodes.get(current)
        package = packages.get(current)
        if node is None or package is None:
            raise PlanError(f"Cargo metadata omits resolved package {current!r}")
        reached.add(current)
        dependencies = node.get("deps")
        if not isinstance(dependencies, list):
            raise PlanError(f"Cargo metadata has malformed dependencies for {current!r}")
        for dependency in dependencies:
            if not isinstance(dependency, dict) or not isinstance(
                dependency.get("pkg"), str
            ):
                raise PlanError(f"Cargo metadata has a malformed edge from {current!r}")
            pending.append(dependency["pkg"])

    normalized = []
    for current in sorted(reached):
        package = packages[current]
        node = nodes[current]
        manifest = package.get("manifest_path")
        source = package.get("source")
        features = node.get("features")
        dependencies = node.get("deps")
        if (
            not isinstance(features, list)
            or any(not isinstance(feature, str) for feature in features)
            or len(features) != len(set(features))
            or not isinstance(dependencies, list)
        ):
            raise PlanError(f"Cargo metadata has malformed build inputs for {current!r}")
        source_identity: dict[str, object]
        if source is None:
            if not isinstance(manifest, str):
                raise PlanError(f"local package {current!r} has no manifest path")
            # Every candidate in one attempt reads the same trusted worktree.
            # The canonical manifest path therefore identifies the exact local
            # source input, while external inputs additionally require their
            # immutable source ID and exact lock record below.
            source_identity = {
                "kind": "local",
                "manifest": _repository_path(
                    root, Path(manifest), f"local package {current!r} manifest"
                ),
            }
        else:
            name = package.get("name")
            version = package.get("version")
            if not all(isinstance(value, str) for value in (name, version, source)):
                raise PlanError(f"external package {current!r} is malformed")
            locked_package = locked_packages.get((name, version, source))
            if locked_package is None:
                raise PlanError(
                    f"Cargo metadata package {current!r} has no exact lock record"
                )
            source_identity = {
                "kind": "external",
                "package_id": current,
                "source": source,
                "lock": locked_package,
            }
        normalized.append(
            {
                "features": sorted(features),
                "name": package.get("name"),
                "version": package.get("version"),
                "dependencies": dependencies,
                "source_identity": source_identity,
            }
        )
    encoded = json.dumps(
        {"packages": normalized, "test_profile": profile_test},
        ensure_ascii=True,
        separators=(",", ":"),
        sort_keys=True,
    ).encode("ascii")
    return hashlib.sha256(encoded).hexdigest()


def load_application_graph(
    root: Path,
    target_directory: Path,
    wrapper: Path,
    application: ApplicationLike,
    *,
    cargo_jobs: int | None = None,
) -> ApplicationGraph:
    """Ask trusted Cargo for one app's exact locked dependency graph."""

    command = [os.fspath(wrapper)]
    if cargo_jobs is not None:
        command.extend(("--app-cargo-jobs", str(cargo_jobs)))
    command.extend(
        (
            "--manifest-path",
            os.fspath(application.cargo_manifest),
            "--target-dir",
            os.fspath(target_directory),
            "metadata",
            "--locked",
            "--format-version",
            "1",
        )
    )
    try:
        required_value = os.environ.get(ATTEMPT_REQUIRED_ENVIRONMENT)
        if required_value not in {None, "1"}:
            raise PlanError("the dependency-security attempt requirement is malformed")
        pass_fds = inherited_attempt_descriptors(required=required_value == "1")
        completed = subprocess.run(
            command,
            cwd=application.directory,
            check=False,
            stdout=subprocess.PIPE,
            text=True,
            encoding="utf-8",
            errors="strict",
            pass_fds=pass_fds,
        )
    except AttemptError as error:
        raise PlanError(
            f"the dependency-security attempt is unavailable: {error}"
        ) from error
    except (OSError, UnicodeError) as error:
        raise PlanError(
            f"cannot resolve app {application.identifier!r} dependency graph: {error}"
        ) from error
    if not isinstance(completed, subprocess.CompletedProcess):
        raise PlanError(
            f"app {application.identifier!r} Cargo metadata returned no process result"
        )
    if len(completed.stdout.encode("utf-8")) > MAX_METADATA_BYTES:
        raise PlanError(
            f"app {application.identifier!r} Cargo metadata exceeds its size limit"
        )
    if completed.returncode != 0:
        status = (
            128 + -completed.returncode
            if completed.returncode < 0
            else completed.returncode
        )
        raise PlanError(
            f"app {application.identifier!r} Cargo metadata failed with status {status}"
        )
    document = _metadata_document(completed.stdout)

    raw_packages = document.get("packages")
    raw_resolve = document.get("resolve")
    workspace_members = document.get("workspace_members")
    if (
        not isinstance(raw_packages, list)
        or not isinstance(raw_resolve, dict)
        or not isinstance(workspace_members, list)
    ):
        raise PlanError(
            f"app {application.identifier!r} Cargo metadata has no complete workspace graph"
        )
    raw_nodes = raw_resolve.get("nodes")
    if not isinstance(raw_nodes, list):
        raise PlanError(
            f"app {application.identifier!r} Cargo metadata has no resolved nodes"
        )

    packages: dict[str, dict[str, object]] = {}
    for package in raw_packages:
        if not isinstance(package, dict) or not isinstance(package.get("id"), str):
            raise PlanError(
                f"app {application.identifier!r} Cargo metadata has a malformed package"
            )
        packages[package["id"]] = package
    nodes: dict[str, dict[str, object]] = {}
    for node in raw_nodes:
        if not isinstance(node, dict) or not isinstance(node.get("id"), str):
            raise PlanError(
                f"app {application.identifier!r} Cargo metadata has a malformed node"
            )
        nodes[node["id"]] = node

    pending = []
    for member in workspace_members:
        if not isinstance(member, str):
            raise PlanError(
                f"app {application.identifier!r} Cargo metadata has a malformed workspace member"
            )
        pending.append(member)
    reached: set[str] = set()
    while pending:
        current = pending.pop()
        if current in reached:
            continue
        node = nodes.get(current)
        if node is None:
            raise PlanError(
                f"app {application.identifier!r} Cargo metadata omits node {current!r}"
            )
        reached.add(current)
        dependencies = node.get("deps")
        if not isinstance(dependencies, list):
            raise PlanError(
                f"app {application.identifier!r} Cargo metadata has malformed dependencies"
            )
        for dependency in dependencies:
            if not isinstance(dependency, dict) or not isinstance(
                dependency.get("pkg"), str
            ):
                raise PlanError(
                    f"app {application.identifier!r} Cargo metadata has a malformed edge"
                )
            pending.append(dependency["pkg"])

    local_inputs: set[str] = set()
    shared: list[SharedTestResolution] = []
    profile_test = _profile_test_contract(application.cargo_manifest)
    locked_packages = _locked_packages(application.cargo_manifest)
    for package_id in sorted(reached):
        package = packages.get(package_id)
        if package is None:
            raise PlanError(
                f"app {application.identifier!r} Cargo metadata omits package {package_id!r}"
            )
        if package.get("source") is not None:
            continue
        manifest = package.get("manifest_path")
        name = package.get("name")
        if not isinstance(manifest, str) or not isinstance(name, str):
            raise PlanError(
                f"app {application.identifier!r} has a malformed local package"
            )
        manifest_path = Path(manifest).resolve()
        directory = manifest_path.parent
        relative = _repository_path(
            root, directory, f"app {application.identifier!r} local package"
        )
        local_inputs.add(relative)
        if relative.startswith(SHARED_APP_CRATE_PREFIX):
            shared.append(
                SharedTestResolution(
                    name,
                    manifest_path,
                    _graph_fingerprint(
                        package_id,
                        nodes,
                        packages,
                        locked_packages,
                        root,
                        profile_test,
                    ),
                )
            )
    own = _repository_path(
        root, application.directory, f"app {application.identifier!r} directory"
    )
    if own not in local_inputs:
        raise PlanError(
            f"app {application.identifier!r} Cargo graph does not contain its own package"
        )
    return ApplicationGraph(
        application.identifier,
        tuple(sorted(local_inputs)),
        tuple(sorted(shared, key=lambda item: (item.package, item.fingerprint))),
    )
