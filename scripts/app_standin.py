"""
Stand-in binary for undeclared apps in VM runs (`make test-vm`), required because the guest catalog
lists all `apps/` and the broker rejects a generation missing an artifact.
Passes build-identity checks via its identity slot and fails deterministically if launched without
declaration.
"""

from __future__ import annotations

import os
from pathlib import Path
import shutil
import stat
import subprocess
import tempfile

import rust_toolchain

SOURCE = Path("tests") / "vm" / "focused_app_standin.rs"
TARGET = "seeddesk-focused-app-standin"
BINARY = "focused-app-standin"
CRATE_NAME = "seeddesk_focused_app_standin"
BUILD_ID_ENVIRONMENT = "SEEDDESK_FOCUSED_APP_STANDIN_BUILD_ID"


class StandinError(RuntimeError):
    """The stand-in could not be provided."""


def standin_path(target_directory: Path) -> Path:
    return target_directory / TARGET / BINARY


def build_standin(root: Path, target_directory: Path, build_id: str) -> Path:
    """Compile the stand-in answering `build_id` below `target_directory`.

    Compiled directly rather than through the trusted Cargo wrapper because it
    is one file of dependency-free `std` — the shape that wrapper already
    exempts from its dependency-security attempt.
    """
    source = root / SOURCE
    try:
        metadata = source.stat(follow_symlinks=False)
    except OSError as error:
        raise StandinError(
            f"the VM application stand-in source {source} cannot be read: {error}"
        ) from error
    if not stat.S_ISREG(metadata.st_mode):
        raise StandinError(
            f"the VM application stand-in source {source} is not a regular file"
        )
    try:
        release = rust_toolchain.checkout_toolchain(root)
    except rust_toolchain.PinError as error:
        raise StandinError(f"the VM application stand-in cannot be compiled: {error}") from error
    output = standin_path(target_directory)
    output.parent.mkdir(parents=True, exist_ok=True)
    # Isolate each build in its own temp dir: `rustc` writes crate-named objects beside `-o`, so
    # concurrent VM builds sharing `output.parent` overwrite each other's objects and fail to link
    # ("undefined symbol: __rust_dealloc").
    workspace = Path(tempfile.mkdtemp(prefix=f".{output.name}.build-", dir=output.parent))
    temporary = workspace / output.name
    try:
        subprocess.run(
            [
                *rust_toolchain.rustup_command("run", release, "rustc"), "--edition=2021",
                # Small rather than quick to build: every generation copy in a
                # guest carries it once per application it stands in for.
                "--crate-name", CRATE_NAME, "-C", "opt-level=s", "-C", "strip=symbols",
                "-C", "panic=abort",
                f"--remap-path-prefix={root}=/seeddesk",
                "-o", os.fspath(temporary), os.fspath(source),
            ],
            check=True,
            env={**os.environ, BUILD_ID_ENVIRONMENT: build_id},
        )
    except (OSError, subprocess.CalledProcessError) as error:
        shutil.rmtree(workspace, ignore_errors=True)
        raise StandinError(
            f"the VM application stand-in could not be built: {error}"
        ) from error
    try:
        os.chmod(temporary, 0o755)
        os.replace(temporary, output)
    finally:
        shutil.rmtree(workspace, ignore_errors=True)
    return output


def ensure_standin(root: Path, target_directory: Path, build_id: str) -> Path:
    """Reuse an existing stand-in when newer than both its source and this script and matching
    `build_id`, so concurrent/consecutive runs stage the identical file and can share one artifact
    medium.
    """
    output = standin_path(target_directory)
    try:
        current = (
            output.stat().st_mtime_ns >= max((root / SOURCE).stat().st_mtime_ns,
                                             Path(__file__).stat().st_mtime_ns)
            and subprocess.run(
                [os.fspath(output), "--seeddesk-build-id"],
                capture_output=True, text=True, timeout=30, check=False,
            ).stdout.strip() == build_id
        )
    except (OSError, subprocess.SubprocessError):
        current = False
    return output if current else build_standin(root, target_directory, build_id)
