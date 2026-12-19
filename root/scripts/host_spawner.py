#!/usr/bin/env python3
"""Install-only native launch component, keyed on its declared sources/recipe.

Computing payload identity never compiles. Explicit host-package assembly builds
as the account, or consumes an account-built cached binary when running as root.
No ordinary runtime build, merge or Restart SeedDesk calls the native compiler.
"""
from __future__ import annotations
# fixture-dependency: root/scripts/host_spawner.py
# fixture-dependency: root/spawner
# fixture-dependency: root/support/spawner-interface
# fixture-dependency: root/rust-toolchain.toml
import hashlib
import json
from pathlib import Path
import platform
import sys

_SCRIPTS_DIRECTORY = Path(__file__).resolve().parent
if str(_SCRIPTS_DIRECTORY) not in sys.path:
    sys.path.insert(0,str(_SCRIPTS_DIRECTORY))
import root_helper_build
from host_python_package import HostPackageSources
# fixture-dependency: root/package/spawner.json
# fixture-dependency: root/package/spawner
POLICY = HostPackageSources("root/package/spawner.json")

DIRECTORY = "usr/lib/seeddesk/spawner"
EXECUTABLE = DIRECTORY + "/seeddesk-spawner"
# The one library the spawner links, compiled first with the same recipe: the
# framing and launch mode record it shares with the root controller.
LIBRARIES = (("seeddesk_root_spawner_interface", "root/support/spawner-interface/src/lib.rs"),)
SOURCES = tuple("root/spawner/" + name + ".rs" for name in
                ("main", "sys", "wire", "policy", "mounts", "guard", "spawn", "session", "login", "cleanup", "runtime", "background", "background_holder", "background_policy", "console", "display_manager", "capability", "free_time", "memory_protection", "held_clock", "selinux", "unlock_policy", "pam_policy")) + tuple(
                "root/support/spawner-interface/src/" + name + ".rs" for name in ("lib", "frame", "sys_socket", "launch_mode"))
RECIPE = ("--edition=2024", "-Copt-level=2", "-Cpanic=abort")

def identity(root: Path) -> str:
    digest = hashlib.sha256()
    recipe = json.dumps({"recipe": RECIPE, "architecture": platform.machine()}, sort_keys=True).encode()
    digest.update(len(recipe).to_bytes(8, "little") + recipe)
    for name in (*SOURCES, "root/rust-toolchain.toml", "root/scripts/host_spawner.py", "root/scripts/root_helper_build.py"):
        content = (root / name).read_bytes()
        digest.update(name.encode() + b"\0" + len(content).to_bytes(8, "little") + content)
    return digest.hexdigest()

def files(root: Path, account) -> tuple[tuple[str,str], ...]:
    # Account escaping retains the original systemd instance bytes.
    instance = "".join(chr(b) if chr(b).isascii() and (chr(b).isalnum() or chr(b) == "_" or (chr(b) == "." and index != 0)) else f"\\x{b:02x}" for index, b in enumerate(account.user.encode()))
    return POLICY.read(root, DESKTOP_USER=account.user, DESKTOP_UID=str(account.uid),
                       DESKTOP_INSTANCE=instance, SPAWNER_IDENTITY=identity(root))

def binary(root: Path) -> Path:
    return root_helper_build.binary(root, identity(root), RECIPE, SOURCES[0], LIBRARIES)

def package_bytes(root: Path) -> bytes:
    return root_helper_build.package_bytes(root, identity(root), RECIPE, SOURCES[0], LIBRARIES)

def guest_binary(root: Path, directory: Path) -> Path:
    return root_helper_build.guest_binary(root, directory, identity(root), RECIPE, SOURCES[0], LIBRARIES)
