#!/usr/bin/env python3
"""Build SeedDesk's native package claims from the declared host requirements.

The install claim owns fixed boot/NVMe policy, console login, account power/backlight
policy and the device-group setup marker. The development claim depends on it and may
own two vendor user-unit drop-ins when it brought PulseAudio to this host. On Debian it also
owns two vendor-unit drop-ins that keep QEMU's machine-wide boot preparation off unless libvirt
uses it. No maintainer script changes account membership, apt marks, enablement, a running
unit or a running sound server. The only mask is the runtime mask the install claim's removal
puts on its own console login template; the claim's configure step lifts it and boot clears it.
"""

from __future__ import annotations

# fixture-dependency: root/config/host-kernel-settings.json
# fixture-dependency: root/scripts/host_kernel_settings.py
# fixture-dependency: root/scripts/host_console_login.py
# fixture-dependency: root/setup/device_groups.py

import argparse
from dataclasses import dataclass
import errno
import hashlib
import json
import os
import stat
import pwd
from pathlib import Path
import shlex
import struct
import subprocess
import sys
from typing import Sequence

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import host_requirements  # noqa: E402
import host_device_groups  # noqa: E402
import host_kernel_settings  # noqa: E402
import host_console_login  # noqa: E402
import host_power_access  # noqa: E402
import host_ddc_access  # noqa: E402
import host_privileged_service  # noqa: E402
import host_spawner  # noqa: E402
import host_network_service  # noqa: E402
import host_media_access  # noqa: E402
import host_printing  # noqa: E402
import host_saved_builds  # noqa: E402
from host_python_package import GRANT_MODE, HostPackageSources, collect_payload_modes, collected_access
# fixture-dependency: root/package/kernel.json
# fixture-dependency: root/package/kernel
# fixture-dependency: root/package/maintainers.json
# fixture-dependency: root/package/maintainers
# fixture-dependency: root/package/userns.json
# fixture-dependency: root/package/userns
# fixture-dependency: root/config/user-namespace-policy.json
KERNEL_SOURCES = HostPackageSources("root/package/kernel.json")
MAINTAINERS = HostPackageSources("root/package/maintainers.json")
USERNS = HostPackageSources("root/package/userns.json")
# fixture-dependency: root/package/unlock.json
# fixture-dependency: root/package/unlock
# fixture-dependency: root/config/pam
UNLOCK = HostPackageSources("root/package/unlock.json")
# The device services the lock screen runs beside the password. Each profile's
# policy for one is the password policy's file with the credential after
# ``seeddesk-unlock``: config/pam/seeddesk-unlock-arch becomes
# config/pam/seeddesk-unlock-fingerprint-arch.
DEVICE_UNLOCK_CREDENTIALS = ("fingerprint", "security-key")


def device_unlock_policy(policy_source: str, credential: str) -> str:
    directory, _, name = policy_source.rpartition("/")
    if not name.startswith("seeddesk-unlock") or credential not in DEVICE_UNLOCK_CREDENTIALS:
        raise host_requirements.RequirementsError(
            f"unlock policy {policy_source} names no device policy for {credential}")
    return f"{directory}/seeddesk-unlock-{credential}{name[len('seeddesk-unlock'):]}"


def unlock_files(root: Path, policy_source: str) -> tuple[tuple[str, str], ...]:
    """The password's private default and each device's, as package files."""
    values = {"POLICY_SOURCE": policy_source,
              "POLICY_BYTES": (root / policy_source).read_text().rstrip("\n")}
    for credential in DEVICE_UNLOCK_CREDENTIALS:
        source = device_unlock_policy(policy_source, credential)
        key = credential.upper().replace("-", "_")
        values[key + "_POLICY_SOURCE"] = source
        values[key + "_POLICY_BYTES"] = (root / source).read_text().rstrip("\n")
    return UNLOCK.read(root, **values)

CLAIMS = {"install": "seeddesk-host-install", "development": "seeddesk-host-development"}
# Bump this when the packaging contract changes. Hashes identify content,
# not chronological releases; apt is explicitly given the local archives
# even when the new digest sorts before the installed one.
FORMAT_VERSION = "2.0"
HELD_STATUS = 4
DROP_IN_NAME = "60-seeddesk-host-development.conf"
PULSE_PATHS = tuple(f"usr/lib/systemd/user/{unit}.d/{DROP_IN_NAME}"
                    for unit in ("pulseaudio.service", "pulseaudio.socket"))
PULSE_DROP_IN = (
    "# Owned by seeddesk-host-development; removing the package removes this policy.\n"
    "# Test servers are launched directly and do not use these user units.\n"
    "# Test the installed provider, not its socket: both sockets may start at login.\n"
    "[Unit]\n"
    "ConditionPathExists=!/usr/bin/pipewire-pulse\n"
)
# Debian's QEMU enables and starts qemu-kvm.service (KVM modules, which udev
# loads anyway, and kernel same-page merging switched on machine-wide) and
# run-qemu.mount (a /run/qemu tmpfs for libvirt's guests across QEMU upgrades).
# SeedDesk's tests start QEMU directly and need neither; libvirt keeps both.
QEMU_PACKAGE = "qemu-system-x86"
QEMU_PATHS = tuple(f"usr/lib/systemd/system/{unit}.d/{DROP_IN_NAME}"
                   for unit in ("qemu-kvm.service", "run-qemu.mount"))
QEMU_DROP_IN = (
    "# Owned by seeddesk-host-development; removing the package removes this policy.\n"
    "# SeedDesk's tests start QEMU directly and need no machine-wide QEMU preparation.\n"
    "# libvirt, which starts QEMU for the machine, keeps it as the distribution ships it.\n"
    "[Unit]\n"
    "ConditionPathExists=|/usr/sbin/libvirtd\n"
    "ConditionPathExists=|/usr/sbin/virtqemud\n"
)
KERNEL_CONFIGURATION = "usr/lib/seeddesk/host-kernel-settings.json"
_ROOT = Path(__file__).resolve().parents[2]


def user_namespace_policy(root: Path = _ROOT) -> dict:
    """The capability definition shared with the native controller."""
    policy = json.loads((root / "root/config/user-namespace-policy.json").read_text())
    if (not isinstance(policy, dict)
            or set(policy) != {"version", "enabled_parameter", "enabled_value"}
            or type(policy["version"]) is not int or policy["version"] != 1
            or not isinstance(policy["enabled_parameter"], str)
            or not policy["enabled_parameter"].startswith("/sys/")
            or ".." in Path(policy["enabled_parameter"]).parts
            or not isinstance(policy["enabled_value"], str)
            or not policy["enabled_value"] or policy["enabled_value"].strip() != policy["enabled_value"]):
        raise ValueError("invalid user namespace capability definition")
    return policy


def apparmor_enabled(root: Path = _ROOT, host_root: Path = Path("/")) -> bool:
    policy = user_namespace_policy(root)
    try:
        value = (host_root / policy["enabled_parameter"].lstrip("/")).read_text()
    except FileNotFoundError:
        return False
    return value.strip() == policy["enabled_value"]


def namespace_hook_values(root: Path = _ROOT) -> dict[str, str]:
    policy = user_namespace_policy(root)
    return {"APPARMOR_ENABLED_PARAMETER": shlex.quote(policy["enabled_parameter"]),
            "APPARMOR_ENABLED_VALUE": shlex.quote(policy["enabled_value"])}



def kernel_files(root: Path) -> tuple[tuple[str, str], ...]:
    settings = json.loads((root / "root/config/host-kernel-settings.json").read_text())
    return KERNEL_SOURCES.read(root, DELAY_ACCOUNTING=str(settings["delay_accounting"]))


ACCESS_LIST_ATTRIBUTE = "system.posix_acl_access"
SETFACL = "/usr/bin/setfacl"
# Linux's access-list xattr: version 2, then (tag, permissions, id) entries in
# tag order; entries without an account carry the undefined id.
_ACCESS_LIST_VERSION, _UNDEFINED_ID = 2, 0xFFFFFFFF
_USER_OBJ, _USER, _GROUP_OBJ, _MASK, _OTHER = 0x01, 0x02, 0x04, 0x10, 0x20


def _bits(text: str) -> int:
    return sum(bit for flag, bit in zip(text, (4, 2, 1)) if flag != "-")


def _text(bits: int) -> str:
    return "".join(flag if bits & bit else "-" for flag, bit in zip("rwx", (4, 2, 1)))


def access_list(mode: int, uid: int, permissions: str) -> tuple[tuple[int, int, int], ...]:
    """The exact access list a declared grant installs: the mode's own entries
    plus the desktop account's, with a mask that admits exactly that grant."""
    granted = _bits(permissions)
    return ((_USER_OBJ, (mode >> 6) & 7, _UNDEFINED_ID), (_USER, granted, uid),
            (_GROUP_OBJ, (mode >> 3) & 7, _UNDEFINED_ID), (_MASK, granted | (mode >> 3) & 7, _UNDEFINED_ID),
            (_OTHER, mode & 7, _UNDEFINED_ID))


def access_list_text(mode: int, uid: int, permissions: str) -> str:
    names = {_USER_OBJ: "u", _USER: "u", _GROUP_OBJ: "g", _MASK: "m", _OTHER: "o"}
    return ",".join(f"{names[tag]}:{'' if identifier == _UNDEFINED_ID else identifier}:{_text(bits)}"
                    for tag, bits, identifier in access_list(mode, uid, permissions))


def access_list_bytes(mode: int, uid: int, permissions: str) -> bytes:
    return struct.pack("<I", _ACCESS_LIST_VERSION) + b"".join(
        struct.pack("<HHI", *entry) for entry in access_list(mode, uid, permissions))


def granted_mode(mode: int, uid: int, permissions: str) -> int:
    """With a named entry the kernel reports the mask in the group bits."""
    entries = {tag: bits for tag, bits, _ in access_list(mode, uid, permissions)}
    return entries[_USER_OBJ] << 6 | entries[_MASK] << 3 | entries[_OTHER]


def access_hook_values(files) -> dict[str, str]:
    """Shell-quoted list/path word pairs for the install hook, never shell code."""
    return {"ACCESS_GRANTS": " ".join(shlex.quote(word) for path, uid, permissions in collected_access(files)
                                      for word in (access_list_text(GRANT_MODE, uid, permissions), "/" + path))}


@dataclass(frozen=True)
class Claim:
    name: str
    tier: str
    dependencies: tuple[str, ...]
    files: tuple[tuple[str, str], ...]
    maintainer_scripts: tuple[tuple[str, str], ...] = ()
    backend: str = "dpkg"
    native_root: Path | None = None
    guest_spawner: Path | None = None
    guest_census: Path | None = None
    file_modes: tuple[tuple[str, int], ...] = ()
    # Each (path, uid, permissions) grant names the desktop account it admits,
    # so a different account is a different claim.
    file_access: tuple[tuple[str, int, str], ...] = ()

    def payload_mode(self, path: str) -> int:
        return dict(self.file_modes).get(path, 0o755 if path in (
            host_console_login.ENTRY_PATH, host_spawner.EXECUTABLE,
            host_privileged_service.CENSUS_LIBRARY) else 0o644)

    @property
    def version(self) -> str:
        identity = {"name": self.name, "dependencies": self.dependencies, "files": self.files}
        if self.file_modes:
            identity["file_modes"] = self.file_modes
        if self.file_access:
            identity["file_access"] = self.file_access
        # Keep unchanged development claims current after an install-only update.
        if self.maintainer_scripts:
            identity["maintainer_scripts"] = self.maintainer_scripts
            if host_requirements.BACKENDS[self.backend].hooks_in_identity:
                identity["install_script"] = self.install_script
        content = json.dumps(identity,
                             sort_keys=True, separators=(",", ":")).encode()
        digest = hashlib.sha256(content).hexdigest()
        return host_requirements.BACKENDS[self.backend].claim_version(FORMAT_VERSION, digest)

    @property
    def control(self) -> str:
        return host_requirements.BACKENDS[self.backend].claim_metadata(self)

    @property
    def pkginfo(self) -> str:
        return host_requirements.BACKENDS[self.backend].claim_metadata(self)

    @property
    def install_script(self) -> str:
        return host_requirements.BACKENDS[self.backend].claim_hooks(self)


def dependency(package: host_requirements.Package, backend: str = "dpkg") -> str:
    return host_requirements.BACKENDS[backend].dependency(package)


@collect_payload_modes
def claims(requirements: host_requirements.Requirements, tier: str, *,
           pulse_drop_ins: bool = False, root: Path = Path(__file__).resolve().parents[2],
           account: host_power_access.Account | None = None,
           apparmor: bool = True) -> tuple[Claim, ...]:
    # Archive assembly is pure: guest callers model an enabled image by default.
    # The host CLI supplies its current kernel capability, never its distro.
    account = account or host_power_access.invoking_account()
    result = []
    for selected in host_requirements.tiers_for(tier):
        # Schema-1 historical requirements have no not_applicable field.
        # A reasoned profile exemption names no native dependency.
        packages = tuple(package for package in requirements.in_tiers([selected])
                         if getattr(package, "not_applicable", None) is None)
        gaps = [package for package in packages if package.gap is not None]
        if gaps:
            raise host_requirements.RequirementsError("host profile has unresolved needs: "
                + "; ".join(f"{package.name}: {package.gap}" for package in gaps))
        dependencies = host_requirements.BACKENDS[requirements.backend].dependencies(packages)
        files: tuple[tuple[str, str], ...] = ()
        maintainer_scripts: tuple[tuple[str, str], ...] = ()
        if selected == "install":
            # A policy change makes run-fast offer the already approved host
            # setup step even on a host whose package dependencies are current.
            # The digest is of the setup code that adds the groups.
            policy = json.dumps({"version": 1, "groups": host_device_groups.GROUPS,
                "setup_sha256": hashlib.sha256((root / "root/setup/device_groups.py").read_bytes()).hexdigest()},
                sort_keys=True) + "\n"
            policy_source = requirements.unlock_pam_policy or "root/config/pam/seeddesk-unlock"
            unlock = unlock_files(root, policy_source)
            userns = tuple((path, text) for path, text in USERNS.read(root, DESKTOP_UID=str(account.uid))
                           if apparmor or not path.startswith("etc/apparmor.d/"))
            files = (*kernel_files(root), *userns, *unlock, *host_console_login.files(root, account),
                     *host_power_access.files(root, account), *host_ddc_access.files(root, account),
                     *host_privileged_service.files(root, account), *host_network_service.files(root, account),
                     *host_spawner.files(root, account), *host_media_access.files(root), *host_printing.files(root),
                     *host_saved_builds.files(root),
                     (host_spawner.EXECUTABLE, "native source identity: " + host_spawner.identity(root) + "\n"),
                     (host_privileged_service.CENSUS_LIBRARY,
                      "native source identity: " + host_privileged_service.census_identity(root) + "\n"),
                     ("usr/share/seeddesk/host-device-groups.json", policy))
            maintainer_scripts = MAINTAINERS.read(root, DESKTOP_UID=str(account.uid),
                                                  **namespace_hook_values(root), **access_hook_values(files))
        if selected == "development":
            dependencies = (CLAIMS["install"], *dependencies)
            files = host_requirements.BACKENDS[requirements.backend].development_files(requirements, pulse_drop_ins)
        result.append(Claim(CLAIMS[selected], selected, dependencies, files, maintainer_scripts,
                            backend=requirements.backend,
                            native_root=root if selected == "install" else None))
    return tuple(result)


def payload(claim: Claim, path: str, content: str) -> bytes:
    if path == host_spawner.EXECUTABLE and claim.native_root is not None:
        if claim.guest_spawner is not None:
            if os.geteuid() == 0:
                raise host_requirements.RequirementsError("guest fixture inputs cannot assemble a host root package")
            return claim.guest_spawner.read_bytes()
        return host_spawner.package_bytes(claim.native_root)
    if path == host_privileged_service.CENSUS_LIBRARY and claim.native_root is not None:
        if claim.guest_census is not None:
            if os.geteuid() == 0:
                raise host_requirements.RequirementsError("guest fixture inputs cannot assemble a host root package")
            return claim.guest_census.read_bytes()
        return host_privileged_service.census_package_bytes(claim.native_root)
    return content.encode("utf-8")


def build(claim: Claim, output: Path) -> Path:
    """Build the selected native format without probing the host."""
    return host_requirements.BACKENDS[claim.backend].build_claim(claim, output)



def verify_host_files(wanted: tuple[Claim, ...], root: Path = Path("/")) -> None:
    """Do not overwrite a same-named file SeedDesk's native claim does not own."""
    for claim in wanted:
        for relative, _ in claim.files:
            target = root / relative
            if not target.exists() and not target.is_symlink():
                continue
            if not target.is_file() or target.is_symlink():
                raise host_requirements.RequirementsError(f"refusing to replace {target}: it is not a regular file")
            command = host_requirements.BACKENDS[claim.backend].owner_query("/" + relative)
            owner = subprocess.run(
                command, capture_output=True, text=True, check=False,
                timeout=host_requirements.PROBE_TIMEOUT_SECONDS, env={"PATH": "/usr/bin:/bin", "LC_ALL": "C"}, cwd="/",
            )
            if owner.returncode != 0 or not owner_matches(claim.backend, owner.stdout, claim.name, "/" + relative):
                raise host_requirements.RequirementsError(
                    f"refusing to replace {target}: {claim.backend} does not identify it as owned by {claim.name}")


def owner_matches(backend: str, output: str, name: str, path: str) -> bool:
    return host_requirements.BACKENDS[backend].owner_matches(output, name, path)


@dataclass(frozen=True)
class InstalledClaim:
    version: str
    dependencies: str
    held: bool = False
    configured: bool = True

    def matches(self, claim: Claim) -> bool:
        return host_requirements.BACKENDS[claim.backend].matches_claim(self, claim)


def installed_claims(names: Sequence[str], backend: str = "dpkg") -> dict[str, InstalledClaim]:
    return host_requirements.BACKENDS[backend].installed_claims(names)



def held_note(claim: Claim, installed: InstalledClaim) -> str:
    if installed.matches(claim):
        return f"{claim.name} is installed and held; leaving it unchanged."
    return host_requirements.BACKENDS[claim.backend].held_note(claim)


def check(wanted: tuple[Claim, ...], present: dict[str, InstalledClaim] | None = None, *, quiet: bool = False) -> int:
    if present is None:
        present = installed_claims([claim.name for claim in wanted], wanted[0].backend)
    blocked = False
    for claim in wanted:
        installed = present.get(claim.name)
        if installed is not None and installed.held and (not quiet or not installed.matches(claim)):
            print(held_note(claim, installed), file=sys.stderr)
            blocked = blocked or not installed.matches(claim)
    if blocked:
        return HELD_STATUS
    if all(claim.name in present and present[claim.name].matches(claim) for claim in wanted):
        return 0
    if not quiet:
        description = host_requirements.BACKENDS[wanted[0].backend].claim_description
        print(f"SeedDesk's {description} are missing or use a different requirements list.", file=sys.stderr)
        print("Install them with: sudo make run-fast", file=sys.stderr)
    return host_requirements.MISSING_STATUS


def buildable_claims(wanted: tuple[Claim, ...], present: dict[str, InstalledClaim]) -> tuple[Claim, ...]:
    # Never override a hold, nor pass a held archive to apt --yes. Refuse a
    # stale hold before building anything or letting apt change dependencies.
    result = []
    for claim in wanted:
        installed = present.get(claim.name)
        if installed is not None and installed.held:
            note = held_note(claim, installed)
            if not installed.matches(claim):
                raise host_requirements.RequirementsError(note)
            print(note, file=sys.stderr)
        else:
            result.append(claim)
    return tuple(result)


def check_effective_settings(wanted: tuple[Claim, ...], root: Path = Path("/")) -> int:
    settings = json.loads(dict(wanted[0].files)[KERNEL_CONFIGURATION])
    failures = host_kernel_settings.effective_failures(root, settings)
    if failures:
        print("SeedDesk's host kernel settings need repair: " + "; ".join(failures), file=sys.stderr)
        print("Run sudo systemctl restart seeddesk-host-kernel-settings.service to apply the installed policy. "
              "If the unit is missing, run sudo make run-fast from the SeedDesk checkout. "
              "Settings already applied this boot stay until reboot.", file=sys.stderr)
        return host_requirements.MISSING_STATUS
    return 0


def access_failures(wanted: tuple[Claim, ...], root: Path = Path("/")) -> list[str]:
    """Installed files whose declared desktop account grant is not exactly in effect.

    Package formats carry only modes, so the install hook applies each grant;
    a host that could not apply one keeps the file root-only. Reading an access
    list needs no permission on the file itself, so the account can check.
    """
    failures = []
    for claim in wanted:
        for path, uid, permissions in claim.file_access:
            target = root / path
            mode = claim.payload_mode(path)
            try:
                metadata = os.lstat(target)
                current = os.getxattr(target, ACCESS_LIST_ATTRIBUTE, follow_symlinks=False)
            except FileNotFoundError:
                failures.append(f"/{path} is missing")
                continue
            except OSError as error:
                if error.errno == errno.ENODATA:
                    failures.append(f"/{path} has no access list for account {uid}")
                elif error.errno == errno.EOPNOTSUPP:
                    failures.append(f"the filesystem holding /{path} does not support access lists")
                else:
                    failures.append(f"/{path} could not be inspected: {error.strerror}")
                continue
            if (not stat.S_ISREG(metadata.st_mode) or metadata.st_uid != 0
                    or stat.S_IMODE(metadata.st_mode) != granted_mode(mode, uid, permissions)
                    or current != access_list_bytes(mode, uid, permissions)):
                failures.append(f"/{path} is not a root-owned file whose only extra access is {permissions} for account {uid}")
    return failures


def check_access(wanted: tuple[Claim, ...], root: Path = Path("/"), *, quiet: bool = False) -> int:
    failures = access_failures(wanted, root)
    if failures and not quiet:
        print("SeedDesk's installed files do not give the desktop account the access they declare: "
              + "; ".join(failures) + ". Run sudo make run-fast to install them again. If this stays, make sure the "
              "filesystem supports access lists, then apply the grant with "
              + "; ".join(f"sudo {SETFACL} --set {access_list_text(claim.payload_mode(path), uid, permissions)} /{path}"
                          for claim in wanted for path, uid, permissions in claim.file_access)
              + ". Verify: getfacl " + " ".join(f"/{path}" for claim in wanted for path, _, _ in claim.file_access),
              file=sys.stderr)
    return host_requirements.MISSING_STATUS if failures else 0


def check_installed_profile(root: Path, tier: str, *, quiet: bool = False) -> int:
    """Recover read-only claim verification from native inventory, not os-release.

    A known package digest still has to match this checkout's complete payload,
    dependencies and live kernel capability. This cannot authorize installation
    on an unknown host or accept an older root package after source changes.
    """
    profiles = host_requirements.load_profiles(root)
    names = list(CLAIMS.values())
    inventories = []
    failures = []
    for name, backend in host_requirements.BACKENDS.items():
        try:
            present = installed_claims(backend.claim_probe_names(names, tier), name)
        except (host_requirements.RequirementsError, OSError, subprocess.SubprocessError) as error:
            failures.append(f"{name}: {error}")
            continue
        if any(claim in present for claim in names):
            inventories.append((name, backend, present))
    if len(inventories) > 1:
        raise host_requirements.RequirementsError("SeedDesk claims occur in multiple native package databases; their installed identity is ambiguous")
    if not inventories:
        if failures:
            raise host_requirements.RequirementsError("could not locate installed SeedDesk claims safely: " + "; ".join(failures))
        return host_requirements.MISSING_STATUS
    name, backend, present = inventories[0]
    enabled = apparmor_enabled(root)
    policy = tier == "development" and backend.pulse_policy(present)
    for requirements in profiles.values():
        if requirements.backend != name:
            continue
        # A profile with an unresolved need never assembled installed claims.
        if any(package.gap is not None for package in requirements.in_tiers(host_requirements.tiers_for(tier))):
            continue
        wanted = claims(requirements, tier, pulse_drop_ins=policy, root=root, apparmor=enabled)
        if all(claim.name in present and present[claim.name].matches(claim) for claim in wanted):
            if not quiet:
                print(f"The host identity is unrecognised; verified installed {name} claims against committed profile {requirements.profile_id}. Installation still requires a recognised host identity.", file=sys.stderr)
            return check(wanted, present, quiet=quiet) or check_access(wanted, quiet=quiet)
    if not quiet:
        print("Installed SeedDesk claims do not match any committed native profile's current payload and dependencies; no restart was authorized.", file=sys.stderr)
    return host_requirements.MISSING_STATUS


def main(argv: Sequence[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--root", type=Path, default=Path(__file__).resolve().parents[2])
    parser.add_argument("--profile", help="explicit guest profile for archive builds; never used for host installation")
    commands = parser.add_subparsers(dest="command", required=True)
    commands.add_parser("backend", help="native package backend for this host")
    for name in ("build", "check"):
        command = commands.add_parser(name)
        command.add_argument("--tier", choices=host_requirements.TIERS, required=True)
        if name == "check":
            command.add_argument("--quiet", action="store_true", help="omit missing/current-claim notes; still explain an outdated hold")
            command.add_argument("--installed-only", action="store_true",
                                 help="check only installed package identity and its declared access; no live settings or account-group checks")
        if name == "build":
            command.add_argument("--output", type=Path, required=True)
            command.add_argument("--keep-pulseaudio", action="store_true",
                                 help="omit the PulseAudio user-unit drop-ins, including on later updates")
            command.add_argument("--verify-host", action="store_true",
                                 help="refuse existing payload files another owner may have installed")
    arguments = parser.parse_args(argv)
    try:
        try:
            requirements = host_requirements.load(arguments.root, profile=arguments.profile) if arguments.profile else host_requirements.load(arguments.root)
        except host_requirements.HostDistributionUnavailable:
            if arguments.command == "check" and arguments.installed_only and not arguments.profile:
                return check_installed_profile(arguments.root, arguments.tier, quiet=arguments.quiet)
            raise
        if arguments.profile:
            if arguments.command != "build" or arguments.verify_host:
                raise host_requirements.RequirementsError("an explicit profile is only allowed for guest archive builds without --verify-host")
        if arguments.command == "backend":
            print(requirements.backend)
            return 0
        names = [CLAIMS[tier] for tier in host_requirements.tiers_for(arguments.tier)]
        backend = host_requirements.BACKENDS[requirements.backend]
        names = backend.claim_probe_names(names, arguments.tier)
        present = {} if arguments.profile else installed_claims(names, requirements.backend)
        policy = arguments.tier == "development" and backend.pulse_policy(
            present, keep_pulseaudio=getattr(arguments, "keep_pulseaudio", False))
        wanted = claims(requirements, arguments.tier, pulse_drop_ins=policy, root=arguments.root,
                        apparmor=True if arguments.profile else apparmor_enabled(arguments.root))
        if arguments.command == "check":
            result = check(wanted, present, quiet=arguments.quiet)
            if not result:
                result = check_access(wanted, quiet=arguments.quiet)
            if arguments.installed_only:
                return result
            if not result:
                result = check_effective_settings(wanted)
            groups = host_device_groups.missing(pwd.getpwuid(os.geteuid()).pw_name)
            if groups:
                print("The desktop account needs sound/render groups: " + ", ".join(groups)
                      + ". Run sudo make run-fast, then reboot.", file=sys.stderr)
                return result or host_requirements.MISSING_STATUS
            return result
        output = arguments.output.resolve()
        root = arguments.root.resolve()
        if output == root or root in output.parents:
            raise host_requirements.RequirementsError("package archives must be built outside the checkout")
        wanted = buildable_claims(wanted, present)
        if arguments.verify_host:
            verify_host_files(wanted)
        output.mkdir(parents=True, exist_ok=True)
        for claim in wanted:
            build(claim, output)
        return 0
    except (host_requirements.RequirementsError, ValueError, KeyError, OSError, subprocess.SubprocessError) as error:
        print(f"Could not prepare SeedDesk's package claims: {error}. No package was activated; repair the reported problem, then run sudo make run-fast.", file=sys.stderr)
        return 1


if __name__ == "__main__":
    raise SystemExit(main())
