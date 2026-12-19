"""Shared deterministic test helpers strictly inside root/tests/.

All helpers stay within root/'s own trust boundary and never import user-space
`scripts/` or `crates/`.
"""
from __future__ import annotations

from contextlib import ExitStack, contextmanager
import configparser
from dataclasses import replace
import hashlib
import importlib.machinery
import importlib.util
import io
import json
import os
from pathlib import Path
import subprocess
import sys
import tarfile
import tempfile
from types import SimpleNamespace
from unittest.mock import patch

ROOT = Path(__file__).resolve().parents[2]
_ROOT_SCRIPTS = str(ROOT / "root/scripts")
if _ROOT_SCRIPTS not in sys.path:
    sys.path.insert(0, _ROOT_SCRIPTS)

import atomic_file  # noqa: E402


def load_module(name: str, path: Path, *, register: bool = True):
    if path.suffix == ".py":
        spec = importlib.util.spec_from_file_location(name, path)
    else:
        loader = importlib.machinery.SourceFileLoader(name, str(path))
        spec = importlib.util.spec_from_loader(loader.name, loader)
    module = importlib.util.module_from_spec(spec)
    if register:
        sys.modules[name] = module
    spec.loader.exec_module(module)
    return module


def assemblable(requirements):
    """A declared gap refuses claim assembly. Checks of the rest of a profile's
    claims treat its gaps as exempt, and gap refusal is tested on its own."""
    return replace(requirements, packages=tuple(
        replace(package, gap=None, not_applicable=package.gap) if package.gap is not None else package
        for package in requirements.packages))


def seed_fake_spawner(test_case, spawner_mod, *,
                      payload: bytes = b"\x7fELF fixture account-built native spawner",
                      name: str = "spawner") -> Path:
    """Create a fake compiled spawner binary and patch `spawner_mod.package_bytes`."""
    temporary = tempfile.TemporaryDirectory()
    test_case.addCleanup(temporary.cleanup)
    binary = Path(temporary.name) / name
    atomic_file.write_bytes(binary, payload)
    compiler = patch.object(spawner_mod, "package_bytes", side_effect=lambda _root: binary.read_bytes())
    compiler.start()
    test_case.addCleanup(compiler.stop)
    return binary


def seed_fake_census(test_case, privileged_mod, *,
                     payload: bytes = b"\x7fELF fixture account-built native census",
                     name: str = "privileged-census.so") -> Path:
    """Create a fake compiled census library and patch `privileged_mod.census_package_bytes`."""
    temporary = tempfile.TemporaryDirectory()
    test_case.addCleanup(temporary.cleanup)
    binary = Path(temporary.name) / name
    atomic_file.write_bytes(binary, payload)
    compiler = patch.object(privileged_mod, "census_package_bytes", side_effect=lambda _root: binary.read_bytes())
    compiler.start()
    test_case.addCleanup(compiler.stop)
    return binary


def write_executable(path: Path, script: str) -> Path:
    path.parent.mkdir(parents=True, exist_ok=True)
    atomic_file.write_text(path, script)
    path.chmod(0o755)
    return path


def write_hook_recorder(path: Path, status: int = 0, *, with_cmd: bool = False, extra: str = "") -> Path:
    """Write a POSIX shell stub recording its invocation to `$HOOK_CALLS`."""
    fmt = '"$0 $*"' if with_cmd else '"$*"'
    body = f"#!/bin/sh\nprintf '%s\\n' {fmt} >> \"$HOOK_CALLS\"\n"  # atomic-write: exempt the recorder is read after its process exits
    if extra:
        body += extra
    return write_executable(path, f"{body}exit {status}\n")


def parse_systemd_unit(text: str, *, strict: bool = True) -> configparser.ConfigParser:
    parsed = configparser.ConfigParser(interpolation=None, strict=strict)
    parsed.read_string(text)
    return parsed


def make_pacman_archive(path: Path, pkgname: str, pkgver: str, *,
                        depends: tuple[str, ...] = (),
                        extra_files: dict[str, bytes] | None = None) -> None:
    lines = [f"pkgname = {pkgname}", f"pkgver = {pkgver}", *(f"depend = {dep}" for dep in depends)]
    payload = ("\n".join(lines) + "\n").encode("utf-8")
    buffer = io.BytesIO()
    with tarfile.open(fileobj=buffer, mode="w:xz") as archive:  # atomic-write: exempt in-memory BytesIO buffer
        entries = [(".PKGINFO", payload, 0o644), *((name, data, 0o644) for name, data in (extra_files or {}).items())]
        for name, data, mode in entries:
            info = tarfile.TarInfo(name)
            info.size = len(data)
            info.mode = mode
            info.uid = 0
            info.gid = 0
            archive.addfile(info, io.BytesIO(data))
    atomic_file.write_bytes(path, buffer.getvalue())
    path.chmod(0o644)


def seed_maintenance_host(host: Path, publication_mod, *,
                          root_bytes: bytes = b"\x7fELFroot-v1",
                          account_bytes: bytes = b"\x7fELFacc-v1") -> dict:
    uid = os.geteuid()
    publication_mod.write(host / "var/lib/seeddesk/maintenance/seeddeskctl",
                          root_bytes, 0o555, owner=uid, anchor=host)
    publication_mod.write(host / "var/lib/seeddesk/maintenance/seeddeskctl-account",
                          account_bytes, 0o555, owner=uid, anchor=host)
    return {
        "seeddeskctl-root": {"sha256": hashlib.sha256(root_bytes).hexdigest(), "bytes": len(root_bytes)},
        "seeddeskctl-account": {"sha256": hashlib.sha256(account_bytes).hexdigest(), "bytes": len(account_bytes)},
    }


def seed_archived_state(
    host: Path,
    compute_id_fn,
    *,
    publication_mod=None,
    backend: str = "pacman",
    install_version: str = "2.0+1",
    dev_version: str | None = None,
    depends: tuple[str, ...] = (),
    extra_files: dict[str, bytes] | None = None,
    root_bytes: bytes = b"\x7fELFroot-v1",
    account_bytes: bytes = b"\x7fELFacc-v1",
) -> tuple[str, Path, dict]:
    uid = os.geteuid()
    states_dir = host / "var/lib/seeddesk/root-states"
    if publication_mod is not None:
        fd = publication_mod.directory(states_dir, mode=0o755, owner=uid, anchor=host, create=True)
        os.close(fd)
    else:
        for rel in ("var", "var/lib", "var/lib/seeddesk", "var/lib/seeddesk/root-states"):
            (host / rel).mkdir(exist_ok=True)
            (host / rel).chmod(0o755)
    staging = states_dir / f".seed-{os.urandom(6).hex()}"
    staging.mkdir(mode=0o755)
    archives: dict[str, dict[str, object]] = {}
    claim_versions: dict[str, str] = {}
    ext = {"dpkg": ".deb", "pacman": ".pkg.tar.xz", "dnf": ".rpm"}[backend]
    for claim, version in (("seeddesk-host-install", install_version), ("seeddesk-host-development", dev_version)):
        if version is None:
            continue
        filename = claim + ext
        target = staging / filename
        if backend == "pacman":
            make_pacman_archive(target, claim, version, depends=depends, extra_files=extra_files)
        else:
            atomic_file.write_bytes(target, f"{claim}:{version}".encode("utf-8"))
            target.chmod(0o644)
        raw = target.read_bytes()
        archives[filename] = {"sha256": hashlib.sha256(raw).hexdigest(), "bytes": len(raw)}
        claim_versions[claim] = version
    maintenance = {}
    for name, raw in (("seeddeskctl-root", root_bytes), ("seeddeskctl-account", account_bytes)):
        target = staging / name
        atomic_file.write_bytes(target, raw)
        target.chmod(0o555)
        maintenance[name] = {"sha256": hashlib.sha256(raw).hexdigest(), "bytes": len(raw)}
    state_id = compute_id_fn(backend, archives, maintenance)
    state_doc = {
        "version": 1, "root_state_id": state_id, "backend": backend,
        "installed_at": "2026-01-01T00:00:00Z", "claim_versions": claim_versions,
        "archives": archives, "maintenance": maintenance,
    }
    atomic_file.write_bytes(
        staging / "state.json",
        (json.dumps(state_doc, sort_keys=True, separators=(",", ":")) + "\n").encode("utf-8"),
    )
    (staging / "state.json").chmod(0o644)
    final_dir = states_dir / state_id
    staging.rename(final_dir)
    return state_id, final_dir, state_doc


_UNSET = object()


@contextmanager
def patch_work_status(
    root_work_status,
    *,
    packages_return=0,
    protected=None,
    protected_side_effect=_UNSET,
    selected=True,
    selected_side_effect=_UNSET,
    patch_selected: bool = True,
    installed_query=_UNSET,
    installed_query_side_effect=_UNSET,
    maintenance_ready=_UNSET,
    spawner_versions=_UNSET,
    checkout_recorded=_UNSET,
    hardware_fixes_due=_UNSET,
    extra=(),
):
    """Enter common `root_work_status` patches cleanly with explicit return vs side_effect."""
    with ExitStack() as stack:
        mocks = SimpleNamespace(stack=stack)
        if packages_return is not _UNSET:
            mocks.packages = stack.enter_context(patch.object(root_work_status.packages, "main", return_value=packages_return))
        if protected_side_effect is not _UNSET:
            mocks.protected_record = stack.enter_context(patch.object(root_work_status, "protected_record", side_effect=protected_side_effect))
        elif protected is not _UNSET:
            mocks.protected_record = stack.enter_context(patch.object(root_work_status, "protected_record", return_value=protected))
        if selected_side_effect is not _UNSET:
            mocks.account_selected = stack.enter_context(patch.object(root_work_status, "account_selected", side_effect=selected_side_effect))
        elif patch_selected:
            mocks.account_selected = stack.enter_context(patch.object(root_work_status, "account_selected", return_value=selected))
        if installed_query_side_effect is not _UNSET:
            mocks.installed_query = stack.enter_context(patch.object(root_work_status, "installed_query", side_effect=installed_query_side_effect))
        elif installed_query is not _UNSET:
            mocks.installed_query = stack.enter_context(patch.object(root_work_status, "installed_query", return_value=installed_query))
        if maintenance_ready is not _UNSET:
            mocks.maintenance_ready = stack.enter_context(patch.object(root_work_status, "maintenance_ready", return_value=maintenance_ready))
        if spawner_versions is not _UNSET:
            mocks.spawner_versions = stack.enter_context(patch.object(root_work_status, "spawner_versions", return_value=spawner_versions))
        if checkout_recorded is not _UNSET:
            mocks.checkout_recorded = stack.enter_context(patch.object(root_work_status, "checkout_recorded", return_value=checkout_recorded))
        if hardware_fixes_due is not _UNSET:
            mocks.hardware_fixes_due = stack.enter_context(patch.object(root_work_status, "hardware_fixes_due", return_value=hardware_fixes_due))
        for patcher in extra:
            stack.enter_context(patcher)
        yield mocks


def completed(stdout="", stderr="", returncode=0, args=()):
    return subprocess.CompletedProcess(list(args), returncode, stdout, stderr)
