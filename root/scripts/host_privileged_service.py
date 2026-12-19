"""Build the fixed root service's host-package payload; never a runtime module."""
from __future__ import annotations

# fixture-dependency: root/scripts/host_privileged_service.py
# fixture-dependency: root/privileged_service
# fixture-dependency: root/census
# fixture-dependency: root/rust-toolchain.toml

import hashlib
import json
from pathlib import Path
import platform
import sys

_SCRIPTS_DIRECTORY = Path(__file__).resolve().parent
if str(_SCRIPTS_DIRECTORY) not in sys.path:
    sys.path.insert(0, str(_SCRIPTS_DIRECTORY))
import root_helper_build
from host_python_package import PythonPackageSources, HostPackageSources

SOURCES = PythonPackageSources("root/privileged_service")

HELPER = "usr/lib/seeddesk/privileged-service.py"
MODULE_DIRECTORY = "usr/lib/seeddesk/privileged_service"
CENSUS_LIBRARY = "usr/lib/seeddesk/privileged-census.so"
CENSUS_ARTIFACT = "privileged-census.so"
CENSUS_SUBDIRECTORY = "census"
CENSUS_SOURCES = ("root/census/lib.rs",)
CENSUS_RECIPE = ("--edition=2024", "-Copt-level=2", "-Cpanic=abort", "-Cstrip=symbols", "--crate-type=cdylib")
# fixture-dependency: root/package/privileged.json
# fixture-dependency: root/package/privileged
POLICY = HostPackageSources("root/package/privileged.json")


def census_identity(root: Path) -> str:
    digest = hashlib.sha256()
    recipe = json.dumps({"recipe": CENSUS_RECIPE, "architecture": platform.machine()}, sort_keys=True).encode()
    digest.update(len(recipe).to_bytes(8, "little") + recipe)
    for name in (*CENSUS_SOURCES, "root/rust-toolchain.toml", "root/scripts/host_privileged_service.py",
                 "root/scripts/root_helper_build.py"):
        content = (root / name).read_bytes()
        digest.update(name.encode() + b"\0" + len(content).to_bytes(8, "little") + content)
    return digest.hexdigest()


def census_binary(root: Path) -> Path:
    return root_helper_build.binary(
        root, census_identity(root), CENSUS_RECIPE, CENSUS_SOURCES[0],
        artifact=CENSUS_ARTIFACT, subdirectory=CENSUS_SUBDIRECTORY,
    )


def census_package_bytes(root: Path) -> bytes:
    return root_helper_build.package_bytes(
        root, census_identity(root), CENSUS_RECIPE, CENSUS_SOURCES[0],
        artifact=CENSUS_ARTIFACT, subdirectory=CENSUS_SUBDIRECTORY,
    )


def guest_census_binary(root: Path, directory: Path) -> Path:
    return root_helper_build.guest_binary(
        root, directory, census_identity(root), CENSUS_RECIPE, CENSUS_SOURCES[0],
        artifact=CENSUS_ARTIFACT, subdirectory=CENSUS_SUBDIRECTORY,
    )


def files(root: Path, account) -> tuple[tuple[str, str], ...]:
    account.validate()
    sources = dict(SOURCES.read(root))
    entry = SOURCES.source / "entry.py"
    modules = tuple((MODULE_DIRECTORY + "/" + path.relative_to(SOURCES.source).as_posix(), text)
                    for path, text in sources.items() if path != entry)
    return ((HELPER, sources[entry]), *modules,
            *POLICY.read(root, DESKTOP_ACCOUNT=json.dumps(account.user), DESKTOP_UID=str(account.uid)))
