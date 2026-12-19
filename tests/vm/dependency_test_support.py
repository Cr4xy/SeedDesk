"""Shared dependency-security and dependency-updates test fixtures for `tests/vm/`."""

from __future__ import annotations

from contextlib import contextmanager
import fcntl
import hashlib
import io
import json
import os
from pathlib import Path
from typing import Any, Iterator, Mapping, Sequence
from unittest import mock

from gate_script_fixture import copy_gate_scripts
from pool_host_stand_in import fixture_run
from repo_test_support import (
    capture_streams,
    init_git_repo,
    tar_bytes,
    write_file,
)

import atomic_file  # noqa: E402
import crate_standing  # noqa: E402
import dependency_security  # noqa: E402
import host_pressure  # noqa: E402

CHECKSUM = "a" * 64
CRATES_IO_SOURCE = "registry+https://github.com/rust-lang/crates.io-index"


def established_crates_patch():
    """Patch `dependency_security.default_crate_standing` so non-standing tests never touch crates.io dumps."""
    return mock.patch.object(
        dependency_security,
        "default_crate_standing",
        crate_standing.FixedStanding.everything_established,
    )


def real_cargo_bound(written_seconds: float = 180.0) -> float:
    """Hang guard for cold Cargo builds (180s quiet-host budget scaled by `host_pressure.dilated`
    for loaded hosts). `fixture_run` executes inside the test's own admission, so this bounds only
    the build itself.
    """
    return host_pressure.dilated(written_seconds)


class FakeRecords:

    def __init__(
        self,
        registry: dict[str, bytes],
        *,
        results: list[dict[str, object]] | None = None,
        advisories: dict[str, dict[str, object]] | None = None,
    ) -> None:
        self.registry = registry
        self.results = results
        self.advisories = advisories or {}
        self.registry_calls: list[str] = []
        self.osv_calls = 0

    def registry_index(self, package: dependency_security.Package) -> bytes:
        self.registry_calls.append(package.name)
        return self.registry[package.name]

    def osv_query(
        self, packages: tuple[dependency_security.Package, ...]
    ) -> dict[str, object]:
        self.osv_calls += 1
        return {
            "results": self.results
            if self.results is not None
            else [{} for _package in packages]
        }

    def osv_advisory(self, advisory: str) -> dict[str, object]:
        return self.advisories[advisory]

    def crate_standing_source(self) -> crate_standing.FixedStanding:
        return crate_standing.FixedStanding.everything_established()


def index_record(
    name: str,
    version: str,
    *,
    checksum: str = CHECKSUM,
    yanked: bool = False,
    published: str = "2026-01-01T00:00:00Z",
    rust_version: str | None = None,
    deps: tuple[tuple[str, str], ...] = (),
) -> bytes:
    value: dict[str, Any] = {
        "name": name,
        "vers": version,
        "deps": [
            {
                "name": dependency,
                "req": requirement,
                "features": [],
                "optional": False,
                "default_features": True,
                "target": None,
                "kind": "normal",
            }
            for dependency, requirement in deps
        ],
        "cksum": checksum,
        "features": {},
        "yanked": yanked,
        "pubtime": published,
    }
    if rust_version is not None:
        value["rust_version"] = rust_version
    return json.dumps(value, separators=(",", ":")).encode("utf-8") + b"\n"


def index_records(name: str, releases: Sequence[tuple[Any, ...]]) -> bytes:
    chunks: list[bytes] = []
    for entry in releases:
        if len(entry) == 2:
            version, published = entry
            chunks.append(index_record(name, version, published=published))
        else:
            version, published, kwargs = entry
            chunks.append(index_record(name, version, published=published, **kwargs))
    return b"".join(chunks)


class FakeResponse:
    """One public HTTPS answer, optionally declaring a length it cannot deliver."""

    def __init__(
        self, url: str, body: bytes, *, declared_length: int | None = None
    ) -> None:
        self.url = url
        self.body = body
        self.headers = {
            "Content-Length": str(len(body) if declared_length is None else declared_length)
        }

    def __enter__(self) -> FakeResponse:
        return self

    def __exit__(self, *_args: object) -> None:
        return None

    def geturl(self) -> str:
        return self.url

    def read(self, maximum: int) -> bytes:
        return self.body[:maximum]


class FakeTransport:
    """Answer scripted requests and count calls; `faults` overrides `registry` per URL before
    falling back, raising exceptions, serving raw bytes, or returning `FakeResponse` unchanged
    (e.g., mismatched declared length).
    """

    def __init__(
        self,
        registry: dict[str, bytes],
        *,
        faults: dict[str, list[object]] | None = None,
    ) -> None:
        self.registry = registry
        self.faults = {url: list(queue) for url, queue in (faults or {}).items()}
        self.calls: list[tuple[str, str, bytes | None]] = []

    def __call__(self, request: object, *, timeout: float) -> FakeResponse:
        url = request.full_url
        payload = request.data
        self.calls.append((request.get_method(), url, payload))
        queue = self.faults.get(url)
        if queue:
            fault = queue.pop(0)
            if isinstance(fault, BaseException):
                raise fault
            if isinstance(fault, FakeResponse):
                return fault
            assert isinstance(fault, bytes)
            return FakeResponse(url, fault)
        if url.startswith(dependency_security.CRATES_IO_INDEX + "/"):
            name = url.rsplit("/", 1)[1]
            if name not in self.registry:
                raise dependency_security.HTTPError(url, 404, "missing", {}, io.BytesIO())
            return FakeResponse(url, self.registry[name])
        if url == dependency_security.OSV_QUERY_BATCH:
            queries = json.loads(payload)["queries"]
            return FakeResponse(
                url, json.dumps({"results": [{} for _query in queries]}).encode()
            )
        raise AssertionError(f"unexpected public request {url}")

    def count(self, method: str, url: str) -> int:
        return sum(
            1
            for called_method, called_url, _payload in self.calls
            if (called_method, called_url) == (method, url)
        )


def index_url(name: str) -> str:
    return f"{dependency_security.CRATES_IO_INDEX}/{dependency_security.sparse_index_path(name)}"


def record_summaries(output: str) -> list[str]:
    return [line for line in output.splitlines() if line.startswith("Public dependency records:")]


@contextmanager
def public_transport(transport: FakeTransport) -> Iterator[None]:
    with (
        mock.patch.object(dependency_security, "urlopen", side_effect=transport),
        mock.patch.object(dependency_security, "HTTP_RETRY_DELAYS", (0.0, 0.0)),
        mock.patch.object(dependency_security.time, "sleep"),
        mock.patch.object(dependency_security.random, "uniform", return_value=1.0),
    ):
        yield


def lockfile_text(
    packages: Sequence[tuple[str, str, str]],
    *,
    root_name: str | None = "fixture",
    root_version: str = "0.1.0",
    root_deps: Sequence[str] = (),
    source: str = CRATES_IO_SOURCE,
    header: bool = True,
) -> str:
    lines: list[str] = []
    if header:
        lines.append("# This file is automatically @generated by Cargo.")
    lines.append("version = 4")
    if root_name is not None:
        lines.extend(["", "[[package]]", f'name = "{root_name}"', f'version = "{root_version}"'])
        if root_deps:
            deps_block = "\n".join(f' "{dep}",' for dep in root_deps)
            lines.append(f"dependencies = [\n{deps_block}\n]")
    for name, version, checksum in packages:
        lines.extend([
            "",
            "[[package]]",
            f'name = "{name}"',
            f'version = "{version}"',
            f'source = "{source}"',
            f'checksum = "{checksum}"',
        ])
    return "\n".join(lines) + "\n"


def write_project(root: Path, packages: Sequence[tuple[str, str, str]]) -> Path:
    manifest = write_file(root / "Cargo.toml", '[package]\nname = "fixture"\nversion = "0.1.0"\n')
    write_file(root / "Cargo.lock", lockfile_text(packages))
    return manifest


def write_attempt_project(root: Path, applications: tuple[str, ...] = ()) -> Path:
    fixture_run(["git", "init", "-q", "-b", "main", root], check=True)
    scripts = root / "scripts"
    scripts.mkdir()
    copy_gate_scripts(root, "cargo.sh", stand_ins=("app_catalog.py",))
    # This is a synthetic Cargo package, without SeedDesk's app registry.
    atomic_file.write_text(scripts / "app_catalog.py", "raise SystemExit(0)\n")
    manifest = write_project(root, [])
    for application in applications:
        directory = root / "apps" / application
        directory.mkdir(parents=True)
        write_project(directory, [])
    return manifest


def make_advisory(
    advisory_id: str,
    crate_name: str,
    summary: str,
    *,
    ecosystem: str = "crates.io",
    informational: str | None = None,
    withdrawn: str | None = None,
) -> dict[str, object]:
    advisory: dict[str, object] = {"id": advisory_id, "summary": summary}
    if withdrawn is not None:
        advisory["withdrawn"] = withdrawn
        return advisory
    affected: dict[str, object] = {"package": {"ecosystem": ecosystem, "name": crate_name}}
    if informational is not None:
        affected["database_specific"] = {"informational": informational}
    advisory["affected"] = [affected]
    return advisory


def make_sealed_memfd(name: str, payload: bytes, seals: int, *, flags: int = os.MFD_ALLOW_SEALING) -> int:
    descriptor = os.memfd_create(name, flags)
    try:
        written = os.write(descriptor, payload)
        if written != len(payload):
            raise OSError(f"short write to memfd: {written} != {len(payload)}")
        os.fchmod(descriptor, 0o400)
        fcntl.fcntl(descriptor, fcntl.F_ADD_SEALS, seals)
    except BaseException:
        os.close(descriptor)
        raise
    return descriptor


def make_crate_archive(
    name: str,
    version: str,
    files: Mapping[str, str | bytes],
    *,
    destination: Path | None = None,
) -> tuple[bytes, str]:
    raw = tar_bytes(files, mode="w:gz", prefix=f"{name}-{version}/")
    digest = hashlib.sha256(raw).hexdigest()
    if destination is not None:
        write_file(destination, raw)
    return raw, digest


def write_wrapper_checkout(
    root: Path,
    stand_in_script: str,
    *,
    makefile: str | None = None,
) -> tuple[Path, Path]:
    root.mkdir(parents=True, exist_ok=True)
    copy_gate_scripts(root, "cargo.sh", stand_ins=("dependency_security_attempt.py", "app_catalog.py"))
    write_file(root / "scripts/app_catalog.py", "raise SystemExit(0)\n")
    write_file(root / "scripts/dependency_security_attempt.py", stand_in_script)
    app = root / "apps/fixture"
    write_file(app / "Cargo.toml", '[package]\nname = "fixture"\nversion = "0.1.0"\nedition = "2021"\n[workspace]\n')
    write_file(app / "src/lib.rs", "")
    write_file(app / "Cargo.lock", 'version = 4\n\n[[package]]\nname = "fixture"\nversion = "0.1.0"\n')
    if makefile is not None:
        write_file(app / "Makefile", makefile)
    init_git_repo(root, branch=None, user_name="Fixture", user_email="fixture@invalid",
                  commit_message="Fixture", binary="/usr/bin/git")
    return root, app


def run_precheck_captured(
    manifest: Path,
    cache: Path | None = None,
    *,
    records: object = None,
    now: object = None,
    accept_known_advisories: bool = False,
    invoked_as: str | None = None,
) -> tuple[int, str, str]:
    with capture_streams() as (out, err):
        status = dependency_security.run_precheck(
            manifest,
            cache,
            records=records,
            now=now,
            accept_known_advisories=accept_known_advisories,
            invoked_as=invoked_as,
        )
    return status, out.getvalue(), err.getvalue()
