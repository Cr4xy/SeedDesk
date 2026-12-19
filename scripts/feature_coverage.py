#!/usr/bin/env python3
"""Compare Rust source-region coverage across SeedDesk feature matrices."""

from __future__ import annotations

import argparse
from collections import Counter
from dataclasses import dataclass
from datetime import datetime, timezone
import hashlib
import json
import os
from pathlib import Path, PurePosixPath
import pwd
import re
import shutil
import signal
import stat
import subprocess
import sys
import time
import uuid
# scripts/atomic_file.py, also under `python3 -I`, which leaves this directory off the path.
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import atomic_file  # noqa: E402
import rust_toolchain  # noqa: E402


SCHEMA = 1
REPORT_KIND = "seeddesk-rust-feature-coverage"
REPORT_PARENT = Path(".artifacts/feature-coverage")
REMAPPED_ROOT = "/seeddesk"
SOURCE_ID_DOMAIN = b"seeddesk-rust-source-v1\0"
REGION_ID_DOMAIN = b"seeddesk-rust-coverage-region-v1\0"
LLVM_COVERAGE_EXPORT_MAJORS = frozenset({2, 3})
LLVM_CODE_REGION_KIND = 0
SAFE_DIGEST_PREFIX = re.compile(r"[0-9a-f]{12,64}\Z")
SAFE_IDENTITY = re.compile(r"[A-Za-z0-9 ._+():=#-]{1,200}\Z")
RAW_PROFILE_NAME = re.compile(r"(.+)-[0-9]+\.profraw\Z")
LLVM_TOOL_VERSION = re.compile(r"LLVM version ([0-9]+\.[0-9]+(?:\.[0-9]+)?)")
EXTERNAL_SOURCE_PATTERN = (
    r"(^/rustc/|/\.cargo/(registry|git)/|/\.rustup/|/third-party/|"
    r"/\.artifacts/|/target/)"
)


class CoverageError(RuntimeError):
    """A typed failure which must prevent a coverage comparison."""

    def __init__(self, code: str):
        super().__init__(code)
        self.code = code


@dataclass(frozen=True)
class MatrixSpec:
    family: str
    configuration: str
    packages: tuple[str, ...]
    feature_option: str

    @property
    def key(self) -> str:
        return f"{self.family}-{self.configuration.replace('_', '-')}"

    @property
    def cargo_arguments(self) -> tuple[str, ...]:
        packages = tuple(
            argument
            for package in self.packages
            for argument in ("-p", package)
        )
        return (
            "--release",
            *packages,
            "--tests",
            self.feature_option,
            "--locked",
        )


MATRIX_SPECS = (
    MatrixSpec(
        "root",
        "all_features",
        ("seeddesk", "seeddesk-ui", "seeddesk-appearance", "seeddesk-text", "seeddesk-interaction", "seeddesk-accessibility", "seeddesk-gpu", "seeddesk-scene", "seeddesk-render", "seeddesk-renderer", "seeddesk-test-seal", "seeddesk-atomic-file", "seeddesk-wait", "seeddesk-sound", "seeddesk-asset-repositories"),
        "--all-features",
    ),
    MatrixSpec(
        "root",
        "no_default_features",
        ("seeddesk", "seeddesk-ui", "seeddesk-appearance", "seeddesk-text", "seeddesk-interaction", "seeddesk-accessibility", "seeddesk-gpu", "seeddesk-scene", "seeddesk-render", "seeddesk-renderer", "seeddesk-test-seal", "seeddesk-atomic-file", "seeddesk-wait", "seeddesk-sound", "seeddesk-asset-repositories"),
        "--no-default-features",
    ),
    MatrixSpec(
        "desktop",
        "all_features",
        ('seeddesk-desktop', 'seeddesk-portal-service', 'seeddesk-shell-paint', 'seeddesk-shell-workspace', 'seeddesk-window-policy', 'seeddesk-shell-status', 'seeddesk-session-policy', 'seeddesk-shell-accessibility', 'seeddesk-shell-notifications', 'seeddesk-shell-capture', 'seeddesk-storage-services', 'seeddesk-private-bus', 'seeddesk-desktop-applications', 'seeddesk-portal-policy', 'seeddesk-desktop-input', 'seeddesk-portal-contract'),
        "--all-features",
    ),
    MatrixSpec(
        "desktop",
        "no_default_features",
        ('seeddesk-desktop', 'seeddesk-portal-service', 'seeddesk-shell-paint', 'seeddesk-shell-workspace', 'seeddesk-window-policy', 'seeddesk-shell-status', 'seeddesk-session-policy', 'seeddesk-shell-accessibility', 'seeddesk-shell-notifications', 'seeddesk-shell-capture', 'seeddesk-storage-services', 'seeddesk-private-bus', 'seeddesk-desktop-applications', 'seeddesk-portal-policy', 'seeddesk-desktop-input', 'seeddesk-portal-contract'),
        "--no-default-features",
    ),
)


@dataclass(frozen=True, order=True)
class Region:
    source_id: str
    source_group: str
    start_line: int
    start_column: int
    end_line: int
    end_column: int

    @property
    def region_id(self) -> str:
        identity = (
            f"{self.source_id}\0{self.start_line}\0{self.start_column}\0"
            f"{self.end_line}\0{self.end_column}\0code"
        ).encode("ascii")
        return hashlib.sha256(REGION_ID_DOMAIN + identity).hexdigest()


@dataclass(frozen=True)
class SourceIdentity:
    source_id: str
    group: str
    relative_path: str


@dataclass(frozen=True)
class CoverageSnapshot:
    regions: dict[Region, bool]
    export_format_version: str
    statistics: dict[str, int]


@dataclass(frozen=True)
class CoverageTools:
    profdata: Path
    cov: Path


@dataclass(frozen=True)
class CompiledBinaries:
    test_binaries: list[Path]
    non_test_bins: list[Path]

    @property
    def export_objects(self) -> list[Path]:
        seen = set(self.test_binaries)
        return [
            *self.test_binaries,
            *(path for path in self.non_test_bins if path not in seen),
        ]


def _git(root: Path, *arguments: str, binary: bool = False) -> str | bytes:
    completed = subprocess.run(
        ["/usr/bin/git", "-C", os.fspath(root), *arguments],
        check=True,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        text=not binary,
    )
    if binary:
        return completed.stdout
    return completed.stdout.rstrip("\n")


def _source_fingerprint(root: Path) -> str:
    helper = root / "scripts/source-fingerprint.sh"
    if helper.is_symlink() or not helper.is_file():
        raise CoverageError("source_fingerprint_helper_unavailable")
    completed = subprocess.run(
        ["/bin/sh", os.fspath(helper), "--print"],
        cwd=root,
        check=False,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        text=True,
    )
    fingerprint = completed.stdout.strip()
    if completed.returncode != 0 or re.fullmatch(r"[0-9a-f]{64}", fingerprint) is None:
        raise CoverageError("source_fingerprint_unavailable")
    return fingerprint


def _atomic_text(path: Path, text: str) -> None:
    temporary = path.with_name(f".{path.name}.tmp-{os.getpid()}-{uuid.uuid4().hex}")
    atomic_file.write_text(temporary, text, encoding="utf-8")
    os.chmod(temporary, 0o600)
    os.replace(temporary, path)


def _atomic_json(path: Path, value: object) -> None:
    _atomic_text(path, json.dumps(value, indent=2, sort_keys=True) + "\n")


def _allocate_report_directory(root: Path, revision: str) -> Path:
    parent = root / REPORT_PARENT
    for directory in (parent.parent, parent):
        if directory.is_symlink():
            raise CoverageError("coverage_output_parent_is_symlink")
        directory.mkdir(mode=0o700, parents=True, exist_ok=True)
        if not directory.is_dir():
            raise CoverageError("coverage_output_parent_unavailable")
    timestamp = datetime.now(timezone.utc).strftime("%Y%m%dT%H%M%SZ")
    stem = f"{timestamp}-{revision[:12]}-{os.getpid()}"
    for suffix in range(1000):
        name = stem if suffix == 0 else f"{stem}-{suffix}"
        directory = parent / name
        try:
            directory.mkdir(mode=0o700)
            return directory.resolve(strict=True)
        except FileExistsError:
            continue
    raise CoverageError("coverage_output_allocation_failed")


def _source_group(relative_path: str) -> str | None:
    if relative_path.startswith("src/") or relative_path.startswith("tests/vm/"):
        return "root"
    if relative_path.startswith(('crates/seeddesk-desktop/', 'crates/seeddesk-portal-service/', 'crates/seeddesk-shell-paint/', 'crates/seeddesk-shell-workspace/', 'crates/seeddesk-window-policy/', 'crates/seeddesk-shell-status/', 'crates/seeddesk-session-policy/', 'crates/seeddesk-shell-accessibility/', 'crates/seeddesk-shell-notifications/', 'crates/seeddesk-shell-capture/', 'crates/seeddesk-storage-services/', 'crates/seeddesk-private-bus/', 'crates/seeddesk-desktop-applications/', 'crates/seeddesk-portal-policy/', 'crates/seeddesk-desktop-input/', 'crates/seeddesk-portal-contract/')):
        return "desktop"
    if relative_path.startswith(("crates/seeddesk-ui/", "crates/seeddesk-appearance/", "crates/seeddesk-text/", "crates/seeddesk-interaction/", "crates/seeddesk-accessibility/")):
        return "shared_ui"
    if relative_path.startswith(("crates/seeddesk-core/", "crates/seeddesk-protocol-clients/", "crates/seeddesk-gpu/", "crates/seeddesk-scene/", "crates/seeddesk-render/", "crates/seeddesk-renderer/", "crates/seeddesk-test-seal/", "crates/seeddesk-atomic-file/", "crates/seeddesk-wait/", "crates/seeddesk-sound/", "crates/seeddesk-asset-repositories/")):
        return "root"
    return None


def _source_id(relative_path: str) -> str:
    return hashlib.sha256(SOURCE_ID_DOMAIN + relative_path.encode("utf-8")).hexdigest()


def repository_sources(root: Path) -> dict[str, SourceIdentity]:
    """Return first-party Rust sources without putting their paths in a report."""

    raw = _git(
        root,
        "ls-files",
        "--cached",
        "--others",
        "--exclude-standard",
        "-z",
        "--",
        "*.rs",
        binary=True,
    )
    assert isinstance(raw, bytes)
    sources: dict[str, SourceIdentity] = {}
    for encoded in raw.split(b"\0"):
        if not encoded:
            continue
        try:
            relative = encoded.decode("utf-8")
        except UnicodeDecodeError as error:
            raise CoverageError("source_path_is_not_utf8") from error
        path = PurePosixPath(relative)
        if path.is_absolute() or ".." in path.parts or not relative.endswith(".rs"):
            raise CoverageError("source_path_is_unsafe")
        group = _source_group(relative)
        if group is None:
            continue
        candidate = root / relative
        try:
            metadata = candidate.lstat()
        except OSError as error:
            raise CoverageError("source_file_unavailable") from error
        if stat.S_ISLNK(metadata.st_mode) or not stat.S_ISREG(metadata.st_mode):
            raise CoverageError("source_file_is_not_regular")
        identity = SourceIdentity(_source_id(relative), group, relative)
        sources[relative] = identity
    if not sources:
        raise CoverageError("first_party_rust_sources_unavailable")
    return sources


def _normalize_coverage_filename(
    filename: str, root: Path, sources: dict[str, SourceIdentity]
) -> SourceIdentity | None:
    normalized = filename.replace("\\", "/")
    remapped_prefix = f"{REMAPPED_ROOT}/"
    root_prefix = root.as_posix().rstrip("/") + "/"
    if normalized.startswith(remapped_prefix):
        relative = normalized.removeprefix(remapped_prefix)
    elif normalized.startswith(root_prefix):
        relative = normalized.removeprefix(root_prefix)
    elif not normalized.startswith("/"):
        relative = normalized.removeprefix("./")
    else:
        return None
    path = PurePosixPath(relative)
    if path.is_absolute() or ".." in path.parts:
        return None
    return sources.get(path.as_posix())


def parse_coverage_export(
    payload: object, root: Path, sources: dict[str, SourceIdentity]
) -> CoverageSnapshot:
    """Project LLVM's export into stable, path-free source region states."""

    if (
        not isinstance(payload, dict)
        or payload.get("type") != "llvm.coverage.json.export"
    ):
        raise CoverageError("coverage_export_type_unsupported")
    version = payload.get("version")
    if not isinstance(version, str):
        raise CoverageError("coverage_export_version_missing")
    try:
        major = int(version.partition(".")[0])
    except ValueError as error:
        raise CoverageError("coverage_export_version_invalid") from error
    if major not in LLVM_COVERAGE_EXPORT_MAJORS:
        raise CoverageError("coverage_export_version_unsupported")
    data = payload.get("data")
    if not isinstance(data, list) or not data:
        raise CoverageError("coverage_export_data_missing")

    regions: dict[Region, bool] = {}
    statistics: Counter[str] = Counter()
    for unit in data:
        if not isinstance(unit, dict) or not isinstance(unit.get("functions"), list):
            raise CoverageError("coverage_export_functions_missing")
        for function in unit["functions"]:
            statistics["function_records"] += 1
            if not isinstance(function, dict):
                raise CoverageError("coverage_function_record_invalid")
            filenames = function.get("filenames")
            raw_regions = function.get("regions")
            if not isinstance(filenames, list) or not all(
                isinstance(filename, str) for filename in filenames
            ):
                raise CoverageError("coverage_function_filenames_invalid")
            if not isinstance(raw_regions, list):
                raise CoverageError("coverage_function_regions_invalid")
            for raw_region in raw_regions:
                statistics["raw_regions"] += 1
                if not isinstance(raw_region, list) or len(raw_region) < 8:
                    raise CoverageError("coverage_region_shape_unsupported")
                values = raw_region[:8]
                if not all(
                    isinstance(value, int) and not isinstance(value, bool)
                    for value in values
                ):
                    raise CoverageError("coverage_region_value_unsupported")
                (
                    start_line,
                    start_column,
                    end_line,
                    end_column,
                    execution_count,
                    file_index,
                    _expanded_file_index,
                    region_kind,
                ) = values
                if region_kind != LLVM_CODE_REGION_KIND:
                    statistics["ignored_non_code_regions"] += 1
                    continue
                if file_index < 0 or file_index >= len(filenames):
                    raise CoverageError("coverage_region_file_index_invalid")
                source = _normalize_coverage_filename(
                    filenames[file_index], root, sources
                )
                if source is None:
                    statistics["ignored_non_seeddesk_regions"] += 1
                    continue
                if (
                    start_line < 1
                    or start_column < 1
                    or end_line < start_line
                    or end_column < 1
                    or (end_line == start_line and end_column < start_column)
                    or execution_count < 0
                ):
                    raise CoverageError("coverage_region_coordinates_invalid")
                region = Region(
                    source.source_id,
                    source.group,
                    start_line,
                    start_column,
                    end_line,
                    end_column,
                )
                covered = execution_count > 0
                if region in regions:
                    statistics["coalesced_duplicate_regions"] += 1
                    regions[region] = regions[region] or covered
                else:
                    regions[region] = covered
                    statistics["accepted_regions"] += 1
    if not regions:
        raise CoverageError("coverage_has_no_seeddesk_regions")
    statistics["covered_regions"] = sum(regions.values())
    statistics["source_units"] = len({region.source_id for region in regions})
    return CoverageSnapshot(regions, version, dict(sorted(statistics.items())))


def _pinned_toolchain_environment(root: Path) -> dict[str, str] | None:
    try:
        account = pwd.getpwuid(os.geteuid())
    except KeyError:
        return None
    trusted_home = Path(account.pw_dir)
    if (
        not trusted_home.is_absolute()
        or trusted_home == Path("/")
        or not (trusted_home / ".rustup").is_dir()
    ):
        return None
    try:
        toolchain = rust_toolchain.checkout_toolchain(root)
    except rust_toolchain.PinError:
        return None
    return {
        "HOME": os.fspath(trusted_home),
        "USER": account.pw_name,
        "LOGNAME": account.pw_name,
        "PATH": "/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin",
        "LANG": "C.UTF-8",
        "LC_ALL": "C.UTF-8",
        "TMPDIR": "/tmp",
        "TMP": "/tmp",
        "TEMP": "/tmp",
        "RUSTUP_HOME": os.fspath(trusted_home / ".rustup"),
        "RUSTUP_TOOLCHAIN": toolchain,
    }


def _tool_version(arguments: list[str], environment: dict[str, str]) -> str | None:
    try:
        completed = subprocess.run(
            arguments,
            cwd="/",
            env=environment,
            check=False,
            stdout=subprocess.PIPE,
            stderr=subprocess.STDOUT,
            text=True,
            timeout=15,
        )
    except (OSError, subprocess.TimeoutExpired):
        return None
    if completed.returncode != 0:
        return None
    for line in completed.stdout.splitlines()[:20]:
        candidate = line.strip()
        if (
            candidate
            and SAFE_IDENTITY.fullmatch(candidate)
            and LLVM_TOOL_VERSION.search(candidate)
        ):
            return candidate
    return None


def probe_coverage_tools(root: Path) -> tuple[dict[str, object], CoverageTools | None]:
    """Use only LLVM tools shipped beside the rustc the checkout pins."""

    environment = _pinned_toolchain_environment(root)
    if environment is None:
        return {"status": "trusted_toolchain_store_unavailable"}, None
    try:
        rustc_command = rust_toolchain.rustup_command("run", environment["RUSTUP_TOOLCHAIN"], "rustc")
        rustc = subprocess.run(
            [*rustc_command, "-vV"],
            cwd="/",
            env=environment,
            check=False,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            text=True,
            timeout=15,
        )
    except (OSError, subprocess.TimeoutExpired):
        return {"status": "rustc_probe_failed"}, None
    if rustc.returncode != 0:
        return {"status": "rustc_probe_failed"}, None
    fields: dict[str, str] = {}
    for line in rustc.stdout.splitlines():
        name, separator, value = line.partition(": ")
        if separator:
            fields[name] = value.strip()
    release = fields.get("release")
    commit = fields.get("commit-hash")
    host = fields.get("host")
    llvm_version = fields.get("LLVM version")
    if (
        release is None
        or re.fullmatch(r"[0-9]+\.[0-9]+\.[0-9]+(?:[-A-Za-z0-9.]*)?", release) is None
        or commit is None
        or re.fullmatch(r"[0-9a-f]{40}", commit) is None
        or host is None
        or re.fullmatch(r"[A-Za-z0-9_.-]{1,100}", host) is None
        or llvm_version is None
        or re.fullmatch(r"[0-9]+\.[0-9]+(?:\.[0-9]+)?", llvm_version) is None
    ):
        return {"status": "rustc_identity_unsupported"}, None
    identity: dict[str, object] = {
        "status": "probing",
        "rustc_release": release,
        "rustc_commit": commit,
        "host": host,
        "rustc_llvm_version": llvm_version,
    }
    try:
        sysroot_result = subprocess.run(
            [*rustc_command, "--print", "sysroot"],
            cwd="/",
            env=environment,
            check=False,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            text=True,
            timeout=15,
        )
    except (OSError, subprocess.TimeoutExpired):
        identity["status"] = "sysroot_probe_failed"
        return identity, None
    sysroot_text = sysroot_result.stdout.strip()
    if sysroot_result.returncode != 0 or not sysroot_text.startswith("/"):
        identity["status"] = "sysroot_probe_failed"
        return identity, None
    try:
        sysroot = Path(sysroot_text).resolve(strict=True)
    except OSError:
        identity["status"] = "sysroot_probe_failed"
        return identity, None
    tool_directory = sysroot / "lib/rustlib" / host / "bin"
    profdata = tool_directory / "llvm-profdata"
    cov = tool_directory / "llvm-cov"
    for tool in (profdata, cov):
        try:
            resolved = tool.resolve(strict=True)
            resolved.relative_to(sysroot)
            metadata = resolved.stat()
        except (OSError, ValueError):
            identity.update(
                {
                    "status": "llvm_tools_component_missing",
                    "required_component": "llvm-tools",
                }
            )
            return identity, None
        if not stat.S_ISREG(metadata.st_mode) or not os.access(resolved, os.X_OK):
            identity.update(
                {
                    "status": "llvm_tools_component_missing",
                    "required_component": "llvm-tools",
                }
            )
            return identity, None
    profdata_version = _tool_version(
        [os.fspath(profdata), "--version"], environment
    )
    cov_version = _tool_version([os.fspath(cov), "--version"], environment)
    rustc_match = re.match(r"([0-9]+\.[0-9]+(?:\.[0-9]+)?)", llvm_version)
    profdata_match = LLVM_TOOL_VERSION.search(profdata_version or "")
    cov_match = LLVM_TOOL_VERSION.search(cov_version or "")
    if (
        rustc_match is None
        or profdata_match is None
        or cov_match is None
        or profdata_match.group(1) != rustc_match.group(1)
        or cov_match.group(1) != rustc_match.group(1)
    ):
        identity["status"] = "llvm_tool_version_mismatch"
        return identity, None
    identity.update(
        {
            "status": "supported",
            "llvm_profdata_version": profdata_match.group(1),
            "llvm_cov_version": cov_match.group(1),
            "matching_bundled_tools": True,
        }
    )
    return identity, CoverageTools(profdata.resolve(), cov.resolve())


def _returncode(process: subprocess.Popen[object]) -> int:
    returncode = process.wait()
    return 128 + -returncode if returncode < 0 else returncode


def _stop_process_group(process: subprocess.Popen[object]) -> None:
    if process.poll() is not None:
        return
    try:
        os.killpg(process.pid, signal.SIGTERM)
        process.wait(timeout=5)
    except (ProcessLookupError, subprocess.TimeoutExpired):
        if process.poll() is None:
            try:
                os.killpg(process.pid, signal.SIGKILL)
            except ProcessLookupError:
                pass
            process.wait()


def _run_status(arguments: list[str], root: Path, *, stdout: object = None) -> int:
    process = subprocess.Popen(
        arguments,
        cwd=root,
        stdout=stdout,
        start_new_session=True,
    )
    try:
        return _returncode(process)
    except KeyboardInterrupt:
        _stop_process_group(process)
        raise


def _compile_test_binaries(
    arguments: list[str], root: Path, target: Path
) -> tuple[int, CompiledBinaries]:
    process = subprocess.Popen(
        arguments,
        cwd=root,
        stdout=subprocess.PIPE,
        text=True,
        start_new_session=True,
    )
    test_binaries: set[Path] = set()
    non_test_bins: set[Path] = set()
    target_root = target.resolve(strict=True)
    assert process.stdout is not None
    try:
        for raw_line in process.stdout:
            line = raw_line.rstrip("\n")
            try:
                message = json.loads(line)
            except json.JSONDecodeError:
                print(line)
                continue
            if not isinstance(message, dict):
                continue
            if message.get("reason") == "compiler-message":
                diagnostic = message.get("message")
                rendered = (
                    diagnostic.get("rendered")
                    if isinstance(diagnostic, dict)
                    else None
                )
                if isinstance(rendered, str):
                    print(
                        rendered,
                        end="" if rendered.endswith("\n") else "\n",
                        file=sys.stderr,
                    )
                continue
            if message.get("reason") != "compiler-artifact":
                continue
            executable = message.get("executable")
            profile = message.get("profile")
            target_description = message.get("target")
            kinds = (
                target_description.get("kind")
                if isinstance(target_description, dict)
                else None
            )
            if (
                not isinstance(executable, str)
                or not isinstance(profile, dict)
                or not isinstance(kinds, list)
                or "custom-build" in kinds
            ):
                continue
            is_test = profile.get("test") is True
            is_non_test_bin = profile.get("test") is False and "bin" in kinds
            if not is_test and not is_non_test_bin:
                continue
            try:
                candidate = Path(executable).resolve(strict=True)
                candidate.relative_to(target_root)
                metadata = candidate.stat()
            except (OSError, ValueError) as error:
                raise CoverageError("cargo_test_executable_invalid") from error
            if not stat.S_ISREG(metadata.st_mode) or not os.access(candidate, os.X_OK):
                raise CoverageError("cargo_test_executable_invalid")
            if is_test:
                test_binaries.add(candidate)
            else:
                non_test_bins.add(candidate)
        status = _returncode(process)
    except (KeyboardInterrupt, CoverageError):
        _stop_process_group(process)
        raise
    finally:
        process.stdout.close()
    return status, CompiledBinaries(sorted(test_binaries), sorted(non_test_bins))


def _cargo_command(
    root: Path,
    target: Path,
    raw_profiles: Path,
    spec: MatrixSpec,
    *,
    compile_only: bool,
) -> list[str]:
    command = [
        os.fspath(root / "scripts/cargo.sh"),
        "--target-dir",
        os.fspath(target),
        "--rust-coverage-profile-dir",
        os.fspath(raw_profiles),
        "test",
        *spec.cargo_arguments,
    ]
    if compile_only:
        command.extend(("--no-run", "--message-format=json-render-diagnostics"))
    return command


def _raw_profile_files(directory: Path) -> list[Path]:
    profiles: list[Path] = []
    for candidate in directory.iterdir():
        metadata = candidate.lstat()
        if candidate.suffix != ".profraw":
            continue
        if stat.S_ISLNK(metadata.st_mode) or not stat.S_ISREG(metadata.st_mode):
            raise CoverageError("raw_profile_is_not_regular")
        profiles.append(candidate.resolve(strict=True))
    return sorted(profiles)


def _raw_profile_binary_signature_count(profiles: list[Path]) -> int:
    signatures: set[str] = set()
    for profile in profiles:
        match = RAW_PROFILE_NAME.fullmatch(profile.name)
        if match is None:
            raise CoverageError("raw_profile_name_unsupported")
        signatures.add(match.group(1))
    return len(signatures)


def _merge_and_export(
    tools: CoverageTools,
    root: Path,
    work: Path,
    raw_profiles: list[Path],
    binaries: list[Path],
    sources: dict[str, SourceIdentity],
) -> tuple[CoverageSnapshot | None, list[str], dict[str, int]]:
    failures: list[str] = []
    phase_status: dict[str, int] = {}
    profile_list = work / "raw-profiles.list"
    if any("\n" in os.fspath(path) for path in raw_profiles):
        return None, ["raw_profile_path_unsupported"], phase_status
    atomic_file.write_text(profile_list,
        "".join(f"{path}\n" for path in raw_profiles), encoding="utf-8"
    )
    merged = work / "merged.profdata"
    merge_status = _run_status(
        [
            os.fspath(tools.profdata),
            "merge",
            "--sparse",
            f"--input-files={profile_list}",
            f"--output={merged}",
        ],
        root,
    )
    phase_status["profile_merge"] = merge_status
    if merge_status != 0 or not merged.is_file() or merged.is_symlink():
        return None, ["profile_merge_failed"], phase_status

    exported = work / "coverage-export.json"
    command = [
        os.fspath(tools.cov),
        "export",
        "--format=text",
        f"--instr-profile={merged}",
        "--skip-expansions",
        "--check-binary-ids",
        f"--ignore-filename-regex={EXTERNAL_SOURCE_PATTERN}",
        os.fspath(binaries[0]),
    ]
    for binary in binaries[1:]:
        command.extend(("--object", os.fspath(binary)))
    with atomic_file.replacing(exported, "wb") as output:
        export_status = _run_status(command, root, stdout=output)
    phase_status["coverage_export"] = export_status
    if export_status != 0 or not exported.is_file() or exported.is_symlink():
        return None, ["coverage_export_failed"], phase_status
    try:
        payload = json.loads(exported.read_text(encoding="utf-8"))
        snapshot = parse_coverage_export(payload, root, sources)
    except (OSError, json.JSONDecodeError):
        return None, ["coverage_export_json_invalid"], phase_status
    except CoverageError as error:
        return None, [error.code], phase_status
    return snapshot, failures, phase_status


def collect_matrix(
    root: Path,
    work_parent: Path,
    spec: MatrixSpec,
    tools: CoverageTools,
    sources: dict[str, SourceIdentity],
) -> tuple[dict[str, object], CoverageSnapshot | None]:
    started = time.monotonic()
    work = work_parent / spec.key
    target = work / "target"
    raw_profiles = work / "raw"
    target.mkdir(parents=True)
    raw_profiles.mkdir()
    result: dict[str, object] = {
        "status": "incomplete",
        "failure_codes": [],
        "test_binary_count": 0,
        "raw_profile_count": 0,
        "raw_profile_binary_signature_count": 0,
        "phase_exit_status": {},
        "instrumented_region_count": 0,
        "covered_region_count": 0,
        "source_unit_count": 0,
    }
    failures: list[str] = []
    try:
        compile_status, compiled = _compile_test_binaries(
            _cargo_command(
                root, target, raw_profiles, spec, compile_only=True
            ),
            root,
            target,
        )
        binaries = compiled.test_binaries
        result["phase_exit_status"] = {"compile_without_running": compile_status}
        result["test_binary_count"] = len(binaries)
        if compile_status != 0:
            failures.append("instrumented_test_compile_failed")
            result["failure_codes"] = failures
            return result, None
        if not binaries:
            failures.append("instrumented_test_binaries_missing")
            result["failure_codes"] = failures
            return result, None

        # Build scripts may themselves be instrumented. Only profiles written
        # after compilation belong to the test execution being compared.
        for stale in _raw_profile_files(raw_profiles):
            stale.unlink()
        test_status = _run_status(
            _cargo_command(
                root, target, raw_profiles, spec, compile_only=False
            ),
            root,
        )
        phase_status = dict(result["phase_exit_status"])
        phase_status["test_execution"] = test_status
        result["phase_exit_status"] = phase_status
        if test_status != 0:
            failures.append("instrumented_tests_failed")

        raw = _raw_profile_files(raw_profiles)
        result["raw_profile_count"] = len(raw)
        if not raw:
            failures.append("raw_profiles_missing")
            result["failure_codes"] = failures
            return result, None
        if len(raw) < len(binaries):
            failures.append("raw_profiles_fewer_than_test_binaries")
        signature_count = _raw_profile_binary_signature_count(raw)
        result["raw_profile_binary_signature_count"] = signature_count
        if signature_count < len(binaries):
            failures.append("raw_profile_binary_signatures_incomplete")

        snapshot, export_failures, export_statuses = _merge_and_export(
            tools, root, work, raw, compiled.export_objects, sources
        )
        phase_status = dict(result["phase_exit_status"])
        phase_status.update(export_statuses)
        result["phase_exit_status"] = phase_status
        failures.extend(export_failures)
        if snapshot is not None:
            result.update(
                {
                    "coverage_export_format_version": snapshot.export_format_version,
                    "instrumented_region_count": len(snapshot.regions),
                    "covered_region_count": sum(snapshot.regions.values()),
                    "source_unit_count": len(
                        {region.source_id for region in snapshot.regions}
                    ),
                    "coverage_projection_statistics": snapshot.statistics,
                }
            )
        result["failure_codes"] = sorted(set(failures))
        if not failures and snapshot is not None:
            result["status"] = "complete"
        return result, snapshot
    except CoverageError as error:
        failures.append(error.code)
        result["failure_codes"] = sorted(set(failures))
        return result, None
    finally:
        result["duration_seconds"] = time.monotonic() - started


def _coverage_counts(
    all_features: bool | None, no_default_features: bool | None
) -> Counter[str]:
    counts: Counter[str] = Counter()
    if all_features is not None and no_default_features is not None:
        counts["instrumented_in_both"] += 1
    elif all_features is not None:
        counts["instrumented_only_in_all_features"] += 1
    else:
        counts["instrumented_only_in_no_default_features"] += 1

    if all_features is True and no_default_features is True:
        counts["covered_in_both"] += 1
    elif all_features is True:
        counts["covered_only_in_all_features"] += 1
        counts[
            "all_features_exclusive_because_other_was_not_instrumented"
            if no_default_features is None
            else "all_features_exclusive_because_other_was_uncovered"
        ] += 1
    elif no_default_features is True:
        counts["covered_only_in_no_default_features"] += 1
        counts[
            "no_default_features_exclusive_because_other_was_not_instrumented"
            if all_features is None
            else "no_default_features_exclusive_because_other_was_uncovered"
        ] += 1
    elif all_features is False and no_default_features is False:
        counts["uncovered_in_both"] += 1
    return counts


COUNT_KEYS = (
    "instrumented_in_both",
    "instrumented_only_in_all_features",
    "instrumented_only_in_no_default_features",
    "covered_in_both",
    "covered_only_in_all_features",
    "covered_only_in_no_default_features",
    "all_features_exclusive_because_other_was_not_instrumented",
    "all_features_exclusive_because_other_was_uncovered",
    "no_default_features_exclusive_because_other_was_not_instrumented",
    "no_default_features_exclusive_because_other_was_uncovered",
    "uncovered_in_both",
)


def _complete_counts(counter: Counter[str]) -> dict[str, int]:
    return {key: counter[key] for key in COUNT_KEYS}


def compare_snapshots(
    all_features: CoverageSnapshot, no_default_features: CoverageSnapshot
) -> dict[str, object]:
    universe = sorted(set(all_features.regions) | set(no_default_features.regions))
    totals: Counter[str] = Counter()
    by_group: dict[str, Counter[str]] = {}
    exclusive_sources: Counter[str] = Counter()
    rows: list[dict[str, object]] = []
    for region in universe:
        all_state = all_features.regions.get(region)
        no_default_state = no_default_features.regions.get(region)
        counts = _coverage_counts(all_state, no_default_state)
        totals.update(counts)
        by_group.setdefault(region.source_group, Counter()).update(counts)
        if all_state is True and no_default_state is not True:
            coverage_classification = "all_features_only"
            exclusive_sources[region.source_id] += 1
        elif no_default_state is True and all_state is not True:
            coverage_classification = "no_default_features_only"
            exclusive_sources[region.source_id] += 1
        elif all_state is True and no_default_state is True:
            coverage_classification = "common"
        else:
            coverage_classification = "none"
        if all_state is not None and no_default_state is not None:
            instrumentation_classification = "common"
        elif all_state is not None:
            instrumentation_classification = "all_features_only"
        else:
            instrumentation_classification = "no_default_features_only"
        rows.append(
            {
                "region_id": region.region_id,
                "source_id": region.source_id,
                "source_group": region.source_group,
                "start": [region.start_line, region.start_column],
                "end": [region.end_line, region.end_column],
                "region_kind": "code",
                "all_features": (
                    "not_instrumented"
                    if all_state is None
                    else "covered" if all_state else "uncovered"
                ),
                "no_default_features": (
                    "not_instrumented"
                    if no_default_state is None
                    else "covered" if no_default_state else "uncovered"
                ),
                "instrumentation_classification": instrumentation_classification,
                "coverage_classification": coverage_classification,
            }
        )
    common_instrumented = totals["instrumented_in_both"]
    common_covered = totals["covered_in_both"]
    return {
        "status": "complete",
        "comparison_is_optimization_authority": False,
        "equivalence_conclusion": "not_established",
        "region_universe_count": len(universe),
        "counts": _complete_counts(totals),
        "common_instrumented_region_covered_in_both_fraction": (
            common_covered / common_instrumented if common_instrumented else None
        ),
        "source_groups": {
            group: _complete_counts(counts)
            for group, counts in sorted(by_group.items())
        },
        "sources_with_exclusive_coverage": [
            {"source_id": source_id, "exclusive_region_count": count}
            for source_id, count in sorted(
                exclusive_sources.items(), key=lambda item: (-item[1], item[0])
            )
        ],
        "regions": rows,
    }


def _matrix_is_complete(
    matrices: dict[str, object], family: str, configuration: str
) -> bool:
    family_result = matrices.get(family)
    if not isinstance(family_result, dict):
        return False
    matrix_result = family_result.get(configuration)
    return isinstance(matrix_result, dict) and matrix_result.get("status") == "complete"


def build_comparisons(
    matrices: dict[str, object],
    snapshots: dict[tuple[str, str], CoverageSnapshot],
    source_unchanged: bool,
) -> dict[str, object]:
    """Compare only complete paired collections from one unchanged source tree."""

    comparisons: dict[str, object] = {}
    for family in ("root", "desktop"):
        if not source_unchanged:
            comparisons[family] = {
                "status": "unavailable",
                "reason_codes": ["source_changed_during_collection"],
                "equivalence_conclusion": "not_established",
            }
            continue
        if not all(
            _matrix_is_complete(matrices, family, configuration)
            for configuration in ("all_features", "no_default_features")
        ):
            comparisons[family] = {
                "status": "unavailable",
                "reason_codes": ["one_or_more_matrices_incomplete"],
                "equivalence_conclusion": "not_established",
            }
            continue
        all_snapshot = snapshots.get((family, "all_features"))
        no_snapshot = snapshots.get((family, "no_default_features"))
        if all_snapshot is None or no_snapshot is None:
            comparisons[family] = {
                "status": "unavailable",
                "reason_codes": ["complete_matrix_snapshot_missing"],
                "equivalence_conclusion": "not_established",
            }
            continue
        comparisons[family] = compare_snapshots(all_snapshot, no_snapshot)
    return comparisons


def _empty_matrix_result() -> dict[str, object]:
    return {
        "status": "not_run",
        "failure_codes": [],
        "test_binary_count": 0,
        "raw_profile_count": 0,
        "raw_profile_binary_signature_count": 0,
        "phase_exit_status": {},
        "instrumented_region_count": 0,
        "covered_region_count": 0,
        "source_unit_count": 0,
    }


def _initial_report(
    revision: str, dirty: bool, source_fingerprint: str
) -> dict[str, object]:
    matrices: dict[str, dict[str, object]] = {}
    for spec in MATRIX_SPECS:
        matrices.setdefault(spec.family, {})[
            spec.configuration
        ] = _empty_matrix_result()
    return {
        "schema": SCHEMA,
        "kind": REPORT_KIND,
        "status": "running",
        "reason_codes": [],
        "revision": revision,
        "dirty": dirty,
        "source_fingerprint_at_start": source_fingerprint,
        "source_fingerprint_at_finish": None,
        "source_unchanged": None,
        "started_at": datetime.now(timezone.utc).isoformat(),
        "finished_at": None,
        "toolchain": {"status": "not_probed"},
        "instrumentation": {
            "rust_source_based_coverage": True,
            "dead_code_regions_retained": True,
            "incremental_compilation_disabled": True,
            "repository_root_remapped": True,
            "coverage_cfg_not_defined": True,
            "isolated_target_per_configuration": True,
            "compile_phase_raw_profiles_discarded": True,
            "production_and_acceptance_artifacts_unchanged": True,
        },
        "matrices": matrices,
        "comparisons": {
            family: {
                "status": "unavailable",
                "reason_codes": ["collection_not_finished"],
                "equivalence_conclusion": "not_established",
            }
            for family in ("root", "desktop")
        },
        "completeness": {
            "all_four_matrices_required": True,
            "every_discovered_test_binary_requires_a_raw_profile": True,
            "matching_bundled_llvm_tools_required": True,
            "unchanged_source_fingerprint_required": True,
            "partial_data_is_never_equivalence": True,
        },
        "limitations": [
            "source_regions_coalesce_monomorphizations_and_identical_macro_spans",
            "stable_source_coverage_does_not_expose_rust_branch_coverage",
            "build_script_and_generated_source_execution_is_outside_the_comparison",
            "uninstantiated_generic_code_has_no_runtime_coverage_region",
            "one_execution_does_not_prove_feature_neutrality_for_future_source",
            "the_report_does_not_authorize_skipping_any_test",
        ],
        "privacy": {
            "content_free": True,
            "source_text_recorded": False,
            "source_paths_recorded": False,
            "function_names_recorded": False,
            "test_names_recorded": False,
            "command_arguments_recorded": False,
            "source_ids_are_domain_separated_sha256_path_identifiers": True,
        },
        "source_locator": (
            "python3 scripts/feature_coverage.py locate --root . SOURCE_ID_PREFIX"
        ),
        "content_free": True,
    }


def _matrix_summary(
    lines: list[str], family: str, family_result: dict[str, object]
) -> None:
    all_features = family_result["all_features"]
    no_default = family_result["no_default_features"]
    assert isinstance(all_features, dict) and isinstance(no_default, dict)
    lines.append(f"{family.capitalize()} matrix:")
    for label, result in (
        ("all features", all_features),
        ("no default features", no_default),
    ):
        status = result.get("status", "unknown")
        lines.append(
            f"  {label}: {status}; {result.get('test_binary_count', 0)} test binaries; "
            f"{result.get('covered_region_count', 0)} / "
            f"{result.get('instrumented_region_count', 0)} regions covered"
        )
        failures = result.get("failure_codes")
        if isinstance(failures, list) and failures:
            lines.append(f"    incomplete: {', '.join(str(item) for item in failures)}")


def render_summary(report: dict[str, object]) -> str:
    lines = [
        "SeedDesk Rust feature-matrix coverage",
        f"status: {report.get('status', 'unknown')}",
        "",
    ]
    toolchain = report.get("toolchain")
    if isinstance(toolchain, dict) and toolchain.get("status") != "supported":
        lines.extend(
            [
                f"Coverage tooling: {toolchain.get('status', 'unknown')}",
                "No feature-equivalence conclusion is available.",
            ]
        )
        if toolchain.get("status") == "llvm_tools_component_missing":
            lines.extend(
                [
                    "Install the matching optional tools with:",
                    "  rustup component add llvm-tools --toolchain "
                    f"{toolchain.get('rustc_release', '<the release rust-toolchain.toml pins>')}",
                ]
            )
        lines.extend(
            [
                "",
                "This diagnostic never changes or replaces authoritative gate "
                "coverage.",
            ]
        )
        return "\n".join(lines) + "\n"

    reason_codes = report.get("reason_codes")
    if (
        report.get("status") != "complete"
        and isinstance(reason_codes, list)
        and reason_codes
    ):
        lines.extend(
            [
                "Collection incomplete: "
                + ", ".join(str(reason) for reason in reason_codes),
                "",
            ]
        )

    matrices = report.get("matrices")
    comparisons = report.get("comparisons")
    if isinstance(matrices, dict):
        for family in ("root", "desktop"):
            family_result = matrices.get(family)
            if isinstance(family_result, dict):
                _matrix_summary(lines, family, family_result)
                comparison = (
                    comparisons.get(family)
                    if isinstance(comparisons, dict)
                    else None
                )
                if (
                    isinstance(comparison, dict)
                    and comparison.get("status") == "complete"
                ):
                    counts = comparison["counts"]
                    assert isinstance(counts, dict)
                    lines.extend(
                        [
                            f"  common covered regions: {counts['covered_in_both']}",
                            "  configuration-exclusive covered regions: "
                            f"all features {counts['covered_only_in_all_features']}; "
                            "no default features "
                            f"{counts['covered_only_in_no_default_features']}",
                            "  configuration-exclusive instrumented regions: "
                            "all features "
                            f"{counts['instrumented_only_in_all_features']}; "
                            "no default features "
                            f"{counts['instrumented_only_in_no_default_features']}",
                        ]
                    )
                    exclusive = comparison.get("sources_with_exclusive_coverage")
                    if isinstance(exclusive, list) and exclusive:
                        top = ", ".join(
                            f"{row['source_id'][:16]} ({row['exclusive_region_count']})"
                            for row in exclusive[:6]
                            if isinstance(row, dict)
                            and isinstance(row.get("source_id"), str)
                        )
                        lines.append(f"  leading exclusive source IDs: {top}")
                elif isinstance(comparison, dict):
                    reasons = comparison.get("reason_codes", [])
                    lines.append(
                        "  comparison unavailable: "
                        + ", ".join(str(reason) for reason in reasons)
                    )
                lines.append("")
    lines.extend(
        [
            "Interpretation:",
            "  coverage.json identifies every compiler code region by a stable "
            "source ID",
            "  and numeric span, then labels common and configuration-exclusive "
            "coverage.",
            "  Resolve a displayed source-ID prefix locally with the source_locator "
            "command.",
            "  Complete collection is evidence, not a feature-equivalence conclusion,",
            "  and does not by itself authorize changing an authoritative gate.",
            "  Missing tools, failed tests, absent profiles, export errors, or source "
            "changes",
            "  make the affected comparison unavailable instead of equivalent.",
        ]
    )
    return "\n".join(lines) + "\n"


def _write_report(directory: Path, report: dict[str, object]) -> None:
    _atomic_json(directory / "coverage.json", report)
    _atomic_text(directory / "summary.txt", render_summary(report))


def run_feature_coverage(root: Path) -> tuple[int, Path]:
    root = root.resolve(strict=True)
    if root != Path(__file__).resolve().parent.parent:
        raise CoverageError("coverage_root_is_not_this_checkout")
    if os.geteuid() == 0:
        raise CoverageError("coverage_must_not_run_as_root")
    revision_value = _git(root, "rev-parse", "--verify", "HEAD")
    status_value = _git(root, "status", "--porcelain", "--untracked-files=normal")
    assert isinstance(revision_value, str) and isinstance(status_value, str)
    fingerprint = _source_fingerprint(root)
    directory = _allocate_report_directory(root, revision_value)
    report = _initial_report(revision_value, bool(status_value), fingerprint)
    _write_report(directory, report)
    print(f"Feature-matrix coverage report: {directory}")
    work = directory.parent / f".work-{directory.name}-{uuid.uuid4().hex}"
    snapshots: dict[tuple[str, str], CoverageSnapshot] = {}
    exit_status = 1
    try:
        work.mkdir(mode=0o700)
        toolchain, tools = probe_coverage_tools(root)
        report["toolchain"] = toolchain
        _write_report(directory, report)
        if tools is None:
            report["status"] = "unsupported"
            report["reason_codes"] = [
                str(toolchain.get("status", "tooling_unavailable"))
            ]
            report["comparisons"] = {
                family: {
                    "status": "unavailable",
                    "reason_codes": list(report["reason_codes"]),
                    "equivalence_conclusion": "not_established",
                }
                for family in ("root", "desktop")
            }
            exit_status = 2
            return exit_status, directory
        sources = repository_sources(root)
        for spec in MATRIX_SPECS:
            configuration = spec.configuration.replace("_", " ")
            print(f"Collecting {spec.family} {configuration} source coverage.")
            result, snapshot = collect_matrix(
                root, work, spec, tools, sources
            )
            matrices = report["matrices"]
            assert isinstance(matrices, dict)
            family = matrices[spec.family]
            assert isinstance(family, dict)
            family[spec.configuration] = result
            if snapshot is not None:
                snapshots[(spec.family, spec.configuration)] = snapshot
            shutil.rmtree(work / spec.key, ignore_errors=True)
            _write_report(directory, report)

        finish_fingerprint = _source_fingerprint(root)
        report["source_fingerprint_at_finish"] = finish_fingerprint
        source_unchanged = finish_fingerprint == fingerprint
        report["source_unchanged"] = source_unchanged
        matrices = report["matrices"]
        assert isinstance(matrices, dict)
        all_complete = all(
            _matrix_is_complete(matrices, spec.family, spec.configuration)
            for spec in MATRIX_SPECS
        )
        report["comparisons"] = build_comparisons(
            matrices, snapshots, source_unchanged
        )
        if source_unchanged and all_complete:
            report["status"] = "complete"
            report["reason_codes"] = []
            exit_status = 0
        else:
            report["status"] = "incomplete"
            reasons = []
            if not source_unchanged:
                reasons.append("source_changed_during_collection")
            if not all_complete:
                reasons.append("one_or_more_matrices_incomplete")
            report["reason_codes"] = reasons
        return exit_status, directory
    except KeyboardInterrupt:
        report["status"] = "incomplete"
        report["reason_codes"] = ["collection_interrupted"]
        exit_status = 130
        return exit_status, directory
    except CoverageError as error:
        report["status"] = "incomplete"
        report["reason_codes"] = [error.code]
        return 1, directory
    except (OSError, subprocess.SubprocessError):
        report["status"] = "incomplete"
        report["reason_codes"] = ["collector_runtime_failure"]
        return 1, directory
    except (AssertionError, KeyError, TypeError, ValueError):
        report["status"] = "incomplete"
        report["reason_codes"] = ["collector_internal_failure"]
        return 1, directory
    finally:
        report["finished_at"] = datetime.now(timezone.utc).isoformat()
        if report.get("source_fingerprint_at_finish") is None:
            try:
                finish_fingerprint = _source_fingerprint(root)
                report["source_fingerprint_at_finish"] = finish_fingerprint
                report["source_unchanged"] = finish_fingerprint == fingerprint
            except CoverageError:
                report["source_unchanged"] = False
        _write_report(directory, report)
        shutil.rmtree(work, ignore_errors=True)
        print(render_summary(report), end="")


def locate_sources(root: Path, prefixes: list[str]) -> int:
    root = root.resolve(strict=True)
    sources = repository_sources(root)
    by_id = {source.source_id: source.relative_path for source in sources.values()}
    failed = False
    for prefix in prefixes:
        if SAFE_DIGEST_PREFIX.fullmatch(prefix) is None:
            print(f"Invalid source-ID prefix: {prefix}", file=sys.stderr)
            failed = True
            continue
        matches = sorted(
            (source_id, path)
            for source_id, path in by_id.items()
            if source_id.startswith(prefix)
        )
        if len(matches) != 1:
            outcome = "not found" if not matches else "ambiguous"
            print(f"Source-ID prefix {prefix} is {outcome}.", file=sys.stderr)
            failed = True
            continue
        source_id, path = matches[0]
        print(f"{source_id}\t{path}")
    return 1 if failed else 0


def _parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(description=__doc__)
    commands = parser.add_subparsers(dest="command", required=True)
    run = commands.add_parser("run")
    run.add_argument("--root", type=Path, required=True)
    locate = commands.add_parser("locate")
    locate.add_argument("--root", type=Path, required=True)
    locate.add_argument("source_ids", nargs="+")
    return parser


def main() -> int:
    arguments = _parser().parse_args()
    try:
        if arguments.command == "run":
            status, _directory = run_feature_coverage(arguments.root)
            return status
        if arguments.command == "locate":
            return locate_sources(arguments.root, arguments.source_ids)
        raise AssertionError(arguments.command)
    except (CoverageError, OSError, subprocess.SubprocessError) as error:
        code = (
            error.code
            if isinstance(error, CoverageError)
            else "collector_start_failed"
        )
        print(f"Could not collect feature coverage: {code}", file=sys.stderr)
        return 2


if __name__ == "__main__":
    raise SystemExit(main())
