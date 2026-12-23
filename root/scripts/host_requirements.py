#!/usr/bin/env python3
"""Host needs, distribution identity and native package backends.

Schema 3 of root/config/host-requirements.json declares neutral needs and one
complete native profile per distribution family, with its validated releases
and their package-name overrides. check and missing select the
install/development tiers; on a release of a known family that SeedDesk has
not validated, check first asks the release's own repositories for every
needed package. gate refuses missing packages, explicit profile gaps and
unvalidated releases as a host condition (status 78).
"""

from __future__ import annotations

# fixture-dependency: root/config/host-requirements.json

import argparse
import fnmatch
import gzip
import hashlib
import io
import tarfile
from contextlib import contextmanager
from dataclasses import dataclass, field, replace
import json
import os
from pathlib import Path
import re
import shlex
import signal
import subprocess
import sys
import tempfile
from typing import Callable, Iterable, Sequence, TYPE_CHECKING

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import rust_toolchain  # noqa: E402
import atomic_file  # noqa: E402
from host_python_package import HostPackageSources
# fixture-dependency: root/package/pacman.json
# fixture-dependency: root/package/pacman
PACMAN_HOOKS = HostPackageSources("root/package/pacman.json")
# fixture-dependency: root/package/dnf.json
# fixture-dependency: root/package/dnf
# fixture-dependency: root/scripts/host_rpm_package.py
DNF_HOOKS = HostPackageSources("root/package/dnf.json")


REQUIREMENTS_FILE = "root/config/host-requirements.json"
TIERS = ("install", "development")
PACKAGE_NAME = re.compile(r"[a-z0-9][a-z0-9+.-]*\Z")
PACKAGE_VERSION = re.compile(r"[0-9][a-zA-Z0-9.+:~\-]*\Z")
# A check that found something missing, apart from every other failure, so a
# caller can tell "install these" from "the check itself could not run".
MISSING_STATUS = 3
# The job gate's reserved status for a host that cannot run the gate at all
# (scripts/host_storage.py), which every launcher reads as a host condition.
HOST_UNAVAILABLE_STATUS = 78
PROBE_TIMEOUT_SECONDS = 60


class RequirementsError(RuntimeError):
    """The requirements file cannot be read or does not say what it must."""


class HostDistributionUnavailable(RequirementsError):
    """This machine has no supported, readable distribution identity."""


@dataclass(frozen=True)
class Package:
    name: str
    tier: str
    purpose: str
    alternatives: tuple[str, ...] = ()
    minimum_version: str | None = None
    gap: str | None = None
    need_id: str | None = None
    not_applicable: str | None = None
    native_dependency: str | None = None
    replaces: tuple[str, ...] = ()

    def satisfied(self, installed: Callable[[str], bool]) -> bool:
        return self.not_applicable is not None or (self.gap is None and any(installed(name) for name in (self.name, *self.alternatives)))


@dataclass(frozen=True)
class Requirements:
    packages: tuple[Package, ...]
    test_environment: tuple[str, ...]
    backend: str = "dpkg"
    profile_id: str = "ubuntu-24.04"
    capabilities: dict[str, dict] = field(default_factory=dict)
    unlock_pam_policy: str = ""
    # The distribution family's profile, and whether profile_id names one of
    # its validated releases rather than a release SeedDesk has not validated.
    family: str = ""
    validated: bool = True

    def in_tiers(self, tiers: Iterable[str]) -> tuple[Package, ...]:
        wanted = set(tiers)
        return tuple(package for package in self.packages if package.tier in wanted)


    def names_for_needs(self, needs: Iterable[str]) -> tuple[str, ...]:
        names = []
        for id in needs:
            package = next((p for p in self.packages if p.need_id == id), None)
            if package is None:
                raise RequirementsError(f"host profile {self.profile_id} has no need {id}")
            if package.gap is not None:
                raise RequirementsError(f"host need {id} is unavailable: {package.gap}")
            if package.not_applicable is None:
                names.append(package.name)
        return tuple(dict.fromkeys(names))

    def install_hint(self, needs: Iterable[str]) -> str:
        return BACKENDS[self.backend].install_command(self.names_for_needs(needs))

    def reinstall_hint(self, needs: Iterable[str]) -> str:
        return BACKENDS[self.backend].reinstall_command(self.names_for_needs(needs))

    def verify_hint(self, needs: Iterable[str]) -> str:
        return BACKENDS[self.backend].verify_command(self.names_for_needs(needs))


def tiers_for(tier: str) -> tuple[str, ...]:
    """The tiers a launch of `tier` needs: development includes install."""

    if tier not in TIERS:
        raise RequirementsError(f"{tier!r} is not a requirements tier; the tiers are {', '.join(TIERS)}")
    return TIERS[: TIERS.index(tier) + 1]


# os-release is data, never a shell program. Inject the path or parsed values
# at the caller boundary; a privileged controller never accepts an environment
# override for host identity.
OS_RELEASE = Path("/etc/os-release")
PROFILE_ID = re.compile(r"[a-z0-9][a-z0-9.-]*\Z")
PACMAN_NAME = re.compile(r"[a-zA-Z0-9_@+][a-zA-Z0-9+._@-]*\Z")
PACMAN_VERSION = re.compile(r"[a-zA-Z0-9][a-zA-Z0-9.+:_~^\-]*\Z")
# Fedora's naming guidelines, and rpm's [epoch:]version[-release].
RPM_NAME = re.compile(r"[A-Za-z0-9_][A-Za-z0-9._+-]*\Z")
RPM_VERSION = re.compile(r"(?:[0-9]+:)?[A-Za-z0-9][A-Za-z0-9._+~^]*(?:-[A-Za-z0-9][A-Za-z0-9._+~^]*)?\Z")
# [epoch:]version-release as rpm prints it, omitting a zero epoch like dnf.
RPM_EVR = "%|EPOCH?{%{EPOCH}:}:{}|%{VERSION}-%{RELEASE}"
NEED_ID = re.compile(r"[a-z0-9]+(?:-[a-z0-9]+)*\Z")


def parse_os_release(text: str) -> dict[str, str]:
    values: dict[str, str] = {}
    wanted = {"ID", "ID_LIKE", "VERSION_ID", "UBUNTU_CODENAME"}
    for line in text.splitlines():
        line = line.strip()
        if not line or line.startswith("#"):
            continue
        key, separator, raw = line.partition("=")
        if not separator or key not in wanted:
            continue
        if key in values:
            raise RequirementsError(f"os-release declares {key} twice")
        try:
            fields = shlex.split(raw, comments=True, posix=True)
        except ValueError as error:
            raise RequirementsError(f"os-release has an invalid {key}: {error}") from error
        if len(fields) > 1:
            raise RequirementsError(f"os-release has an invalid {key}")
        values[key] = fields[0] if fields else ""
    return values


def require_fixture_identity(path: Path) -> None:
    """Refuse real identity in test children, including standalone CLI readers."""
    if os.environ.get("SEEDDESK_TEST_FIXTURE_IDENTITIES") and path.resolve() in {
                Path("/etc/os-release").resolve(), Path("/usr/lib/os-release").resolve()}:
        raise RequirementsError("tests must inject an os-release identity with identity= or --os-release; real host identity is forbidden")


def read_os_release(path: Path = OS_RELEASE, *, fallback: Path | None = None) -> dict[str, str]:
    # An explicit fixture path never falls back to the real host identity.
    fallback = Path("/usr/lib/os-release") if fallback is None and path == OS_RELEASE else fallback
    def read_identity(candidate):
        require_fixture_identity(candidate)
        return candidate.read_text(encoding="utf-8")
    try:
        try:
            text = read_identity(path)
        except FileNotFoundError:
            # A dangling /etc entry is an error, not permission to hide it.
            if fallback is None or path.is_symlink():
                raise
            path = fallback
            text = read_identity(path)
        return parse_os_release(text)
    except (OSError, UnicodeError, RequirementsError) as error:
        raise HostDistributionUnavailable(f"cannot recognise host distribution from {path}: {error}") from error


def matches(rule: dict[str, str], identity: dict[str, str]) -> bool:
    return (identity.get("ID") == rule["id"]
            and ("version_id" not in rule or identity.get("VERSION_ID") == rule["version_id"])
            and ("version_id_prefix" not in rule or
                 identity.get("VERSION_ID", "").split(".")[0] == rule["version_id_prefix"])
            and ("id_like" not in rule or rule["id_like"] in identity.get("ID_LIKE", "").split())
            and ("ubuntu_codename" not in rule or identity.get("UBUNTU_CODENAME") == rule["ubuntu_codename"]))


def valid_pam_policy_path(path: str) -> bool:
    parts = path.split("/")
    return (parts[:3] == ["root", "config", "pam"] and len(parts) >= 4
            and all(re.fullmatch(r"[a-zA-Z0-9][a-zA-Z0-9_.-]*", part) is not None
                    and part not in (".", "..") for part in parts[3:]))


# A family rule may name the os-release field that identifies an undeclared
# release's base release; its identity becomes "<family>-<value>".
RELEASE_FROM = {"version_id": "VERSION_ID", "ubuntu_codename": "UBUNTU_CODENAME"}


@dataclass(frozen=True)
class Family:
    """One distribution family: exact membership rules, and the requirements
    an undeclared release of it resolves to before its identity is known."""
    id: str
    rules: tuple[dict, ...]
    base: Requirements


class Profiles(dict):
    """Validated releases by identity: {release id: (requirements, matches)},
    and the families that select undeclared releases."""
    families: tuple[Family, ...] = ()


def member(rule: dict[str, str], identity: dict[str, str]) -> bool:
    """Exact family membership: the ID, and a required ID_LIKE token if any."""
    return identity.get("ID") == rule["id"] and ("id_like" not in rule or rule["id_like"] in identity.get("ID_LIKE", "").split())



def parse_profiles(document: dict, where: str = REQUIREMENTS_FILE) -> Profiles:
    """Validate every profile and release, including ones this host will never select."""
    def require(condition: bool, message: str) -> None:
        if not condition:
            raise RequirementsError(f"{where}: {message}")

    def fields(raw: object, allowed: set[str], label: str) -> dict:
        require(isinstance(raw, dict), f"{label} must be an object")
        require(not (set(raw) - allowed), f"{label} has fields it does not define")
        return raw

    fields(document, {"schema", "about", "needs", "profiles"}, "document")
    require(type(document.get("schema")) is int and document["schema"] == 3, "must declare schema 3")
    require("about" not in document or isinstance(document["about"], str), "about must be text")
    raw_needs = document.get("needs")
    require(isinstance(raw_needs, list) and bool(raw_needs), "needs must be a non-empty list")
    needs: dict[str, dict] = {}
    for raw in raw_needs:
        need = fields(raw, {"id", "tier", "for", "minimum_version"}, "need")
        id = need.get("id")
        require(isinstance(id, str) and NEED_ID.fullmatch(id) is not None, "invalid need id")
        require(id not in needs, f"need {id!r} is declared twice")
        require(need.get("tier") in TIERS, f"need {id!r} has an invalid tier")
        require(isinstance(need.get("for"), str) and bool(need["for"].strip()), f"need {id!r} must say what it is for")
        if "minimum_version" in need:
            require(isinstance(need["minimum_version"], str) and bool(need["minimum_version"]),
                    f"need {id!r} has an invalid minimum_version")
        needs[id] = need

    def match_rules(rules: object, label: str) -> list[dict]:
        require(isinstance(rules, list) and bool(rules), f"{label} must declare matches")
        for rule in rules:
            fields(rule, {"id", "version_id", "version_id_prefix", "id_like", "ubuntu_codename"}, "match")
            require("id" in rule and all(isinstance(v, str) and bool(v.strip()) for v in rule.values()), "invalid distribution match")
            require(not ("version_id" in rule and "version_id_prefix" in rule), "match declares two version rules")
        return rules

    def resolve(id: str, backend: str, mappings: dict, environment: object) -> tuple[tuple[Package, ...], tuple[str, ...]]:
        packages = []; declared = set(); minima = {}
        for need_id, need in needs.items():
            mapping = fields(mappings[need_id], {"name", "alternatives", "native_dependency", "gap", "not_applicable", "for", "replaces", "minimum_version"}, f"mapping {need_id!r}")
            if "gap" in mapping:
                require(set(mapping) == {"gap"} and isinstance(mapping["gap"], str) and bool(mapping["gap"].strip()), "a gap must contain only its non-empty reason")
                packages.append(Package(need_id, need["tier"], need["for"], gap=mapping["gap"], need_id=need_id))
                continue
            if "not_applicable" in mapping:
                reason = mapping["not_applicable"]
                require(set(mapping) == {"not_applicable"} and isinstance(reason, str) and bool(reason.strip()),
                        "a not_applicable mapping must contain only its non-empty reason")
                packages.append(Package(need_id, need["tier"], need["for"], need_id=need_id, not_applicable=reason))
                continue
            name = mapping.get("name")
            alternatives = mapping.get("alternatives", [])
            require(isinstance(alternatives, list), "alternatives must be a list")
            names = [name, *alternatives]
            require(all(isinstance(n, str) and BACKENDS[backend].valid_name(n) for n in names), "invalid native package name")
            require(len(names) == len(set(names)), "a mapping declares a package twice")
            dependency = mapping.get("native_dependency")
            require("native_dependency" not in mapping or
                    (isinstance(dependency, str) and BACKENDS[backend].valid_name(dependency)),
                    "invalid native dependency name")
            replaces = mapping.get("replaces", [])
            require(isinstance(replaces, list) and all(isinstance(n, str) and BACKENDS[backend].valid_name(n) for n in replaces)
                    and len(replaces) == len(set(replaces)) and not set(replaces).intersection(names),
                    "replaces must name distinct conflicting packages outside the provider alternatives")
            require(not replaces or backend == "dpkg", "provider replacement needs a supported transaction backend")
            minimum = mapping.get("minimum_version", need.get("minimum_version"))
            require(("minimum_version" not in mapping and minimum is None) or
                    (isinstance(minimum, str) and BACKENDS[backend].valid_version(minimum)),
                    f"need {need_id!r} has an invalid {backend} minimum_version")
            purpose = mapping.get("for", need["for"])
            require(isinstance(purpose, str) and bool(purpose.strip()), "mapping must say what it is for")
            for n in names:
                require(n not in minima or minima[n] is None or minimum is None or minima[n] == minimum, f"package {n!r} has conflicting minimum versions")
                minima[n] = minimum or minima.get(n)
            declared.update(names)
            packages.append(Package(name, need["tier"], purpose, tuple(alternatives), minimum,
                                    need_id=need_id, native_dependency=dependency, replaces=tuple(replaces)))
        require(isinstance(environment, list) and all(isinstance(n, str) and n in declared for n in environment), f"profile {id!r} test_environment must name mapped packages")
        require(len(environment) == len(set(environment)), "test_environment names a package twice")
        return tuple(packages), tuple(environment)

    raw_profiles = document.get("profiles")
    require(isinstance(raw_profiles, list) and bool(raw_profiles), "profiles must be a non-empty list")
    profiles = Profiles()
    families: list[Family] = []
    profile_ids: set[str] = set()
    members: set[str] = set()
    for raw in raw_profiles:
        profile = fields(raw, {"id", "backend", "packages", "test_environment", "capabilities", "unlock_pam_policy", "family", "releases"}, "profile")
        id = profile.get("id")
        require(isinstance(id, str) and PROFILE_ID.fullmatch(id) is not None, "invalid profile id")
        require(id not in profile_ids, f"profile {id!r} is declared twice")
        profile_ids.add(id)
        backend = profile.get("backend")
        require(isinstance(backend, str) and backend in BACKENDS, f"profile {id!r} has an unknown package backend")
        policy = profile.get("unlock_pam_policy")
        require(isinstance(policy, str) and valid_pam_policy_path(policy),
                f"profile {id!r} unlock_pam_policy must be a repository-relative root/config/pam/... path")
        capabilities = profile.get("capabilities", {})
        require(isinstance(capabilities, dict), "capabilities must be an object")
        for capability, raw_capability in capabilities.items():
            require(NEED_ID.fullmatch(capability) is not None, "invalid capability id")
            value = fields(raw_capability, {"available", "reason"}, "capability")
            require(type(value.get("available")) is bool, "capability available must be a boolean")
            require((value["available"] and set(value) == {"available"}) or
                    (not value["available"] and isinstance(value.get("reason"), str) and bool(value["reason"].strip())),
                    "an unavailable capability must say why; an available one has no reason")
        mappings = profile.get("packages")
        require(isinstance(mappings, dict) and set(mappings) == set(needs), f"profile {id!r} must map every need exactly once")
        environment = profile.get("test_environment")
        packages, test_environment = resolve(id, backend, mappings, environment)
        base = Requirements(packages, test_environment, backend, id, capabilities, policy, family=id)
        rules = profile.get("family")
        require(isinstance(rules, list) and bool(rules), f"profile {id!r} must declare its family")
        for rule in rules:
            fields(rule, {"id", "id_like", "release_from"}, "family rule")
            require("id" in rule and all(isinstance(v, str) and bool(v.strip()) for v in rule.values()), "invalid family rule")
            require(rule.get("release_from", "version_id") in RELEASE_FROM, "release_from must name version_id or ubuntu_codename")
            require(rule["id"] not in members, f"distribution {rule['id']!r} belongs to more than one family rule")
            members.add(rule["id"])
        releases = profile.get("releases")
        require(isinstance(releases, list) and bool(releases), f"profile {id!r} must list its releases")
        for release in releases:
            fields(release, {"id", "validated", "matches", "packages"}, "release")
            release_id = release.get("id")
            require(isinstance(release_id, str) and PROFILE_ID.fullmatch(release_id) is not None, "invalid release id")
            require(release_id not in profiles, f"release {release_id!r} is declared twice")
            require(type(release.get("validated")) is bool, f"release {release_id!r} must say whether it is validated")
            release_matches = match_rules(release.get("matches"), f"release {release_id!r}")
            for rule in release_matches:
                require(any(rule["id"] == family["id"] and ("id_like" not in family or rule.get("id_like") == family["id_like"])
                            for family in rules), f"release {release_id!r} matches a distribution outside its family")
            overrides = release.get("packages", {})
            require(isinstance(overrides, dict) and ("packages" not in release or bool(overrides))
                    and set(overrides) <= set(needs), f"release {release_id!r} overrides must map known needs")
            packages, test_environment = resolve(release_id, backend, {**mappings, **overrides}, environment)
            profiles[release_id] = (replace(base, packages=packages, test_environment=test_environment,
                                            profile_id=release_id, validated=release["validated"]), release_matches)
        families.append(Family(id, tuple(rules), base))
    profiles.families = tuple(families)
    return profiles


def select_profile(profiles: dict, identity: dict[str, str]) -> Requirements:
    found = ", ".join(f"{key}={identity.get(key, '(absent)')!r}" for key in
                      ("ID", "ID_LIKE", "VERSION_ID", "UBUNTU_CODENAME"))
    families = getattr(profiles, "families", ())
    candidates = [(family, rule) for family in families for rule in family.rules if member(rule, identity)]
    if len(candidates) != 1:
        state = "unsupported" if not candidates else "belongs to more than one distribution family"
        raise HostDistributionUnavailable(f"host distribution {state}: {found}. Add or correct a profile in {REQUIREMENTS_FILE}; see docs/agents/reference/HOST_DISTRIBUTIONS.md")
    family, rule = candidates[0]
    releases = [requirements for requirements, rules in profiles.values()
                if requirements.family == family.id and any(matches(match, identity) for match in rules)]
    if len(releases) > 1:
        raise HostDistributionUnavailable(f"host distribution matches more than one {family.id} release: {found}. Correct the releases in {REQUIREMENTS_FILE}; see docs/agents/reference/HOST_DISTRIBUTIONS.md")
    if releases:
        return releases[0]
    value = identity.get(RELEASE_FROM[rule["release_from"]], "") if "release_from" in rule else ""
    release = f"{family.id}-{value}"
    if not value or PROFILE_ID.fullmatch(release) is None or release in profiles:
        raise HostDistributionUnavailable(f"host distribution release unsupported: {found}. The {family.id} profile cannot identify this release; add it to {REQUIREMENTS_FILE}; see docs/agents/reference/HOST_DISTRIBUTIONS.md")
    return replace(family.base, profile_id=release, validated=False)


def parse(data: bytes, where: str = REQUIREMENTS_FILE, *,
          identity: dict[str, str] | None = None, profile: str | None = None) -> tuple[Requirements | None, list[str]]:
    try:
        profiles = parse_profiles(json.loads(data), where)
        if profile is not None:
            if profile not in profiles:
                raise RequirementsError(f"{where} has no profile {profile!r}")
            return profiles[profile][0], []
        return select_profile(profiles, read_os_release() if identity is None else identity), []
    except (RequirementsError, UnicodeError, ValueError) as error:
        return None, [str(error)]


def _read(root: Path) -> bytes:
    try:
        return (root / REQUIREMENTS_FILE).read_bytes()
    except OSError as error:
        raise RequirementsError(f"cannot read {REQUIREMENTS_FILE}: {error}") from error


def validated_profiles(data: bytes, where: str = REQUIREMENTS_FILE) -> dict[str, tuple[Requirements, list[dict]]]:
    """Parse and validate a whole tree's requirements without host selection."""
    try:
        document = json.loads(data)
    except (UnicodeError, ValueError) as error:
        raise RequirementsError(f"{where} is not JSON: {error}") from error
    return parse_profiles(document, where)


def load(root: Path, *, os_release: Path = OS_RELEASE, profile: str | None = None,
         identity: dict[str, str] | None = None) -> Requirements:
    profiles = validated_profiles(_read(root))
    if profile is not None:
        if profile not in profiles:
            raise RequirementsError(f"{REQUIREMENTS_FILE} has no profile {profile!r}")
        return profiles[profile][0]
    return select_profile(profiles, read_os_release(os_release) if identity is None else identity)


def load_profiles(root: Path) -> dict[str, Requirements]:
    """Every declared release's validated requirements, by release identity,
    without reading or selecting the host identity.

    Capability vocabulary belongs to the capability checker; this layer only
    validates each declaration's shape. Runners select with load(identity=...).
    """
    return {id: requirements for id, (requirements, _rules) in validated_profiles(_read(root)).items()}


if TYPE_CHECKING:
    from host_dependency_packages import Claim, InstalledClaim


@dataclass
class PackageTransaction:
    interrupted: bool = False

    def interrupt(self, _signal, _frame):
        self.interrupted = True

    def run(self, command, **kwargs):
        if self.interrupted:
            raise KeyboardInterrupt
        try:
            return subprocess.run(command, **kwargs)
        finally:
            # Let the active child handle the signal and finish its cleanup,
            # then stop before starting another transaction step.
            if self.interrupted:
                raise KeyboardInterrupt


@contextmanager
def package_transaction():
    """Let the native child finish or handle Ctrl-C without Python killing it.

    A caught handler is reset on exec. SIG_IGN would instead be inherited
    by the package manager, preventing its own interrupt handling.
    """
    transaction = PackageTransaction()
    previous = signal.signal(signal.SIGINT, transaction.interrupt)
    try:
        yield transaction
    finally:
        signal.signal(signal.SIGINT, previous)


class PackageBackend:
    """Backend interface. Native commands, reply semantics and grammars live
    in implementations; shared requirement handling never switches on id.
    """
    id: str
    implementations: dict[str, type[PackageBackend]] = {}

    def __init_subclass__(cls) -> None:
        super().__init_subclass__()
        name = cls.__dict__.get("id")
        if not isinstance(name, str) or not name or name in PackageBackend.implementations:
            raise TypeError("each native backend must declare its own unique id")
        if not isinstance(getattr(cls, "claim_description", None), str) or not cls.claim_description.strip():
            raise TypeError("each native backend must declare a nonempty claim_description")
        PackageBackend.implementations[name] = cls
    bootstrap_requires_invocation = False
    # Whether the claim's native hook text enters its content version.
    hooks_in_identity = False
    native_package_format: str
    claim_description: str
    query_tool: str
    comparison_tool: str
    comparison_environment: dict[str, str]
    install_prefix: tuple[str, ...]
    reinstall_prefix: tuple[str, ...]
    archive_install_prefix: tuple[str, ...]
    remove_prefix: tuple[str, ...]
    verify_prefix: tuple[str, ...]


    def package_snapshot(self) -> dict[str, tuple[str, bool]]:
        raise NotImplementedError

    def claim_version(self, format_version: str, digest: str) -> str:
        raise NotImplementedError

    def valid_claim_version(self, version: str) -> bool:
        """Validate an archive's full version with the native packaging grammar."""
        raise NotImplementedError

    def claim_metadata(self, claim: Claim) -> str:
        raise NotImplementedError

    def claim_hooks(self, claim: Claim) -> str:
        raise NotImplementedError

    def dependency(self, package: Package) -> str:
        raise NotImplementedError

    def dependencies(self, packages: Sequence[Package]) -> tuple[str, ...]:
        raise NotImplementedError

    def build_claim(self, claim: Claim, output: Path) -> Path:
        raise NotImplementedError

    def owner_query(self, path: str) -> list[str]:
        raise NotImplementedError

    def owner_matches(self, output: str, name: str, path: str) -> bool:
        raise NotImplementedError

    def matches_claim(self, installed: InstalledClaim, claim: Claim) -> bool:
        raise NotImplementedError

    def installed_claims(self, names: Sequence[str]) -> dict[str, InstalledClaim]:
        raise NotImplementedError

    def pulse_policy(self, present: dict[str, InstalledClaim], *, keep_pulseaudio: bool = False) -> bool:
        raise NotImplementedError

    def claim_probe_names(self, names: Sequence[str], tier: str) -> list[str]:
        raise NotImplementedError

    def development_files(self, requirements: Requirements, pulse_drop_ins: bool) -> tuple[tuple[str, str], ...]:
        raise NotImplementedError

    def held_note(self, claim: Claim) -> str:
        raise NotImplementedError

    def report_commands(self, names: Sequence[str]) -> tuple[tuple[str, list[str]], ...]:
        raise NotImplementedError

    def install_sequence(self, archives: Sequence[str]) -> tuple[tuple[str, ...], ...]:
        raise NotImplementedError

    def install_directory(self, directory: Path, *, upgrade_completed: bool = False) -> None:
        raise NotImplementedError

    def bootstrap_native(self, names: Sequence[str]) -> bool:
        """Install missing build tools; report a completed full-system upgrade."""
        raise NotImplementedError

    def valid_name(self, name: str) -> bool:
        raise NotImplementedError

    def valid_version(self, version: str) -> bool:
        raise NotImplementedError

    def query(self, names: Sequence[str], key_order: bool) -> tuple[list[str], dict[str, str] | None]:
        raise NotImplementedError

    def query_result(self, result: subprocess.CompletedProcess, names: Sequence[str], key_order: bool) -> dict[str, str]:
        raise NotImplementedError

    def comparison(self, version: str, minimum: str) -> list[str]:
        raise NotImplementedError

    def comparison_result(self, result: subprocess.CompletedProcess) -> bool:
        raise NotImplementedError

    def repository_query(self, names: Sequence[str]) -> list[str]:
        """A read-only command, needing no sudo, asking this machine's configured
        repositories which of `names` they offer. Used only for a release of a
        known family that SeedDesk has not validated."""
        raise NotImplementedError

    def repository_result(self, result: subprocess.CompletedProcess, names: Sequence[str]) -> dict[str, str]:
        """The offered names among `names`, each with the version it would install."""
        raise NotImplementedError

    def repository_refresh_advice(self) -> str:
        """What to run when the configured package lists may be out of date."""
        raise NotImplementedError

    def installation_instructions(self, tier: str) -> list[str]:
        raise NotImplementedError

    def command(self, prefix: tuple[str, ...], names: Iterable[str]) -> str:
        names = list(dict.fromkeys(names))
        if not all(self.valid_name(name) for name in names):
            raise RequirementsError("install/remove command received an invalid native package name")
        return shlex.join([*prefix, *names]) if names else ""

    def install_command(self, names: Iterable[str]) -> str:
        return self.command(self.install_prefix, names)

    def reinstall_command(self, names: Iterable[str]) -> str:
        return self.command(self.reinstall_prefix, names)

    def remove_command(self, names: Iterable[str]) -> str:
        return self.command(self.remove_prefix, names)

    def verify_command(self, names: Iterable[str]) -> str:
        return self.command(self.verify_prefix, names)

    def archive_install_command(self, paths: Iterable[str]) -> str:
        # A path is always a separate argument, including one beginning with '-'.
        return shlex.join([*self.archive_install_prefix, "--", *paths])

    def versions(self, names: Sequence[str], *, key_order: bool = False) -> dict[str, str]:
        if not names:
            return {}
        if not all(self.valid_name(name) for name in names):
            raise RequirementsError("package query received an invalid native package name")
        names = list(dict.fromkeys(names))
        command, environment = self.query(names, key_order)
        try:
            completed = subprocess.run(command, capture_output=True, text=True,
                                       timeout=PROBE_TIMEOUT_SECONDS, check=False, env=environment, cwd="/")
        except (OSError, subprocess.TimeoutExpired) as error:
            raise RequirementsError(f"{self.query_tool} could not say which packages are installed: {error}") from error
        return self.query_result(completed, names, key_order)

    def version_at_least(self, version: str, minimum: str) -> bool:
        if not all(self.valid_version(value) for value in (version, minimum)):
            raise RequirementsError("invalid native package version")
        try:
            result = subprocess.run(self.comparison(version, minimum), capture_output=True, text=True,
                                    timeout=PROBE_TIMEOUT_SECONDS, check=False,
                                    env=self.comparison_environment, cwd="/")
        except (OSError, subprocess.TimeoutExpired) as error:
            raise RequirementsError(f"{self.comparison_tool} could not compare package versions: {error}") from error
        return self.comparison_result(result)

    def environment_versions(self, names: Sequence[str]) -> tuple[tuple[str, str | None], ...]:
        versions = self.versions(names, key_order=True)
        return tuple(sorted((name, versions.get(name)) for name in names))

    def satisfied_packages(self, names: Sequence[str], minimum_versions: dict[str, str]) -> set[str]:
        return {name for name, version in self.versions(names).items()
                if (minimum := minimum_versions.get(name)) is None or self.version_at_least(version, minimum)}

    def available_versions(self, names: Sequence[str]) -> dict[str, str]:
        if not names:
            return {}
        if not all(self.valid_name(name) for name in names):
            raise RequirementsError("package availability query received an invalid native package name")
        names = list(dict.fromkeys(names))
        try:
            with self.private_query(self.repository_query(names)) as command:
                completed = subprocess.run(command, capture_output=True, text=True, timeout=PROBE_TIMEOUT_SECONDS,
                                           check=False, env=self.comparison_environment, cwd="/")
        except (OSError, subprocess.TimeoutExpired) as error:
            raise RequirementsError(f"{self.repository_query(names)[0]} could not say which packages this machine's repositories offer: {error}") from error
        return self.repository_result(completed, names)

    @contextmanager
    def private_query(self, command: list[str]):
        """The native command a read-only query runs; dnf narrows it."""
        yield command

    def query_failure(self, result: subprocess.CompletedProcess) -> RequirementsError:
        detail = (result.stderr or "").strip() or f"exit status {result.returncode}"
        return RequirementsError(f"{self.query_tool} could not say which packages are installed: {detail}")


class DpkgBackend(PackageBackend):
    id = "dpkg"
    claim_description = "apt package claims"
    native_package_format = ".deb"
    query_tool = "dpkg-query"
    comparison_tool = "/usr/bin/dpkg"
    install_prefix = ("sudo", "apt", "install")
    reinstall_prefix = ("sudo", "apt", "install", "--reinstall")
    archive_install_prefix = ("sudo", "apt", "install")
    remove_prefix = ("sudo", "apt", "remove")
    verify_prefix = ("dpkg-query", "-W")
    comparison_environment = {"PATH": "/usr/bin:/bin", "LC_ALL": "C"}

    def valid_name(self, name: str) -> bool:
        return PACKAGE_NAME.fullmatch(name) is not None

    def valid_version(self, version: str) -> bool:
        return PACKAGE_VERSION.fullmatch(version) is not None

    def query(self, names: Sequence[str], key_order: bool) -> tuple[list[str], dict[str, str] | None]:
        # Historical Debian job keys retain their query format and environment.
        format = "${Package}\\t${Version}\\t${db:Status-Abbrev}\\n" if key_order else "${Package}\\t${db:Status-Abbrev}\\t${Version}\\n"
        return [self.query_tool, "-W", "-f=" + format, *names], None if key_order else self.comparison_environment

    def query_result(self, result: subprocess.CompletedProcess, names: Sequence[str], key_order: bool) -> dict[str, str]:
        if result.returncode not in (0, 1):
            raise self.query_failure(result)
        found = {}
        for line in result.stdout.splitlines():
            fields = line.split("\t")
            if len(fields) != 3:
                continue
            name, second, third = fields
            version, status = (second, third) if key_order else (third, second)
            if not status.strip().startswith(("ii", "hi")):
                continue
            if not key_order:
                name = name.partition(":")[0]
            if name in names and version:
                found[name] = version
        return found

    def comparison(self, version: str, minimum: str) -> list[str]:
        return [self.comparison_tool, "--compare-versions", version, "ge", minimum]

    def comparison_result(self, result: subprocess.CompletedProcess) -> bool:
        if result.returncode in (0, 1):
            return result.returncode == 0
        raise RequirementsError(f"{self.comparison_tool} could not compare package versions")

    def repository_query(self, names: Sequence[str]) -> list[str]:
        return ["/usr/bin/apt-cache", "policy", *names]

    def repository_result(self, result: subprocess.CompletedProcess, names: Sequence[str]) -> dict[str, str]:
        # apt-cache policy prints a "name:" record per known name and nothing
        # for an unknown one; a purely virtual name has Candidate: (none).
        if result.returncode != 0:
            detail = (result.stderr or "").strip() or f"exit status {result.returncode}"
            raise RequirementsError(f"apt-cache could not say which packages this machine's repositories offer: {detail}")
        found: dict[str, str] = {}
        record = None
        for line in result.stdout.splitlines():
            if line and not line[0].isspace():
                record = line[:-1] if line.endswith(":") else None
                continue
            label, separator, value = line.strip().partition(":")
            value = value.strip()
            if (record in names and separator and label == "Candidate" and value != "(none)"
                    and self.valid_version(value)):
                found[record] = value
        return found

    def repository_refresh_advice(self) -> str:
        return "If this machine's package lists may be out of date, refresh them with sudo apt update and try again."

    def installation_instructions(self, tier: str) -> list[str]:
        # Both sudo commands install every claim, development included.
        return ["Install everything at once with:", "  sudo make run-fast", "or by hand:"]


    def package_snapshot(self):
        versions = subprocess.run(
            [self.query_tool, "-W", "-f=${Package}\t${db:Status-Abbrev}\t${Version}\n"],
            check=True, capture_output=True, text=True, timeout=PROBE_TIMEOUT_SECONDS, env=self.comparison_environment, cwd="/")
        marks = subprocess.run(["apt-mark", "showauto"], check=True, capture_output=True,
                               text=True, timeout=PROBE_TIMEOUT_SECONDS, env=self.comparison_environment, cwd="/")
        automatic = set(marks.stdout.splitlines())
        # Ambiguous architecture-qualified marks and duplicate multiarch names
        # remain installed; a bare name must identify exactly one package.
        qualified = {name.split(":", 1)[0] for name in automatic if ":" in name}
        result, duplicates = {}, set()
        for line in versions.stdout.splitlines():
            fields = line.split("\t")
            if len(fields) != 3 or not self.valid_name(fields[0]) or len(fields[1]) != 3:
                raise RequirementsError("dpkg-query returned an invalid dependency snapshot")
            name, status, version = fields
            if status[1] == "n":
                continue
            if not self.valid_version(version):
                raise RequirementsError("dpkg-query returned an invalid dependency version")
            if name in result:
                duplicates.add(name)
            result[name] = (version, status[1:] == "i " and name in automatic and name not in qualified)
        for name in duplicates:
            result[name] = (result[name][0], False)
        return result

    def claim_version(self, format_version: str, digest: str) -> str:
        return format_version + "+sha256." + digest

    def valid_claim_version(self, version: str) -> bool:
        # Debian Policy 5.6.12: optional unsigned epoch; split at the last
        # hyphen, with a nonempty revision and a digit-led upstream version.
        if ":" in version:
            epoch, version = version.split(":", 1)
            if re.fullmatch(r"[0-9]+", epoch) is None:
                return False
        upstream, separator, revision = version.rpartition("-")
        if not separator:
            upstream = version
        elif re.fullmatch(r"[A-Za-z0-9+.~]+", revision) is None:
            return False
        return re.fullmatch(r"[0-9][A-Za-z0-9.+~\-]*", upstream) is not None

    def claim_metadata(self, claim: Claim) -> str:
        architecture = {"x86_64": "amd64", "aarch64": "arm64"}.get(os.uname().machine, os.uname().machine) if claim.native_root else "all"
        return (f"Package: {claim.name}\nVersion: {claim.version}\nArchitecture: {architecture}\n"
                "Maintainer: SeedDesk <seeddesk@localhost>\nSection: metapackages\nPriority: optional\n"
                f"Depends: {', '.join(claim.dependencies)}\n"
                f"Description: SeedDesk {claim.tier} host requirements\n"
                " Holds apt dependencies for this checkout's declared host requirements.\n")

    def dependency(self, package: Package) -> str:
        suffix = f" (>= {package.minimum_version})" if package.minimum_version else ""
        return " | ".join(name + suffix for name in (package.name, *package.alternatives))

    def dependencies(self, packages: Sequence[Package]) -> tuple[str, ...]:
        return tuple(sorted(self.dependency(package) for package in packages))

    def stage_claim(self, claim: Claim, output: Path) -> Path:
        """The unchanged Debian tree, inspectable without a native archive tool."""
        from host_dependency_packages import host_console_login, host_spawner, payload
        staging = output / claim.name
        (staging / "DEBIAN").mkdir(parents=True)
        atomic_file.write_text(staging / "DEBIAN/control", claim.control, encoding="utf-8")
        for name, content in claim.maintainer_scripts:
            atomic_file.write_text(staging / "DEBIAN" / name, content, encoding="utf-8")
        for relative, content in claim.files:
            target = staging / relative
            target.parent.mkdir(parents=True, exist_ok=True)
            atomic_file.write_bytes(target, payload(claim, relative, content))
        # The private output directory protects staging from substitution; package
        # payloads still need ordinary vendor-file modes after dpkg installs them.
        for directory, _, names in os.walk(staging):
            Path(directory).chmod(0o755)
            for name in names:
                target = Path(directory) / name
                relative = target.relative_to(staging).as_posix()
                mode = (0o755 if target.parent == staging / "DEBIAN" and name != "control"
                        else claim.payload_mode(relative))
                target.chmod(mode)
        return staging

    def build_claim(self, claim: Claim, output: Path) -> Path:
        staging = self.stage_claim(claim, output)
        archive = output / (claim.name + self.native_package_format)
        subprocess.run(["dpkg-deb", "--root-owner-group", "--build", os.fspath(staging), os.fspath(archive)], check=True)
        archive.chmod(0o644)
        return archive

    def owner_query(self, path: str) -> list[str]:
        return ["dpkg-query", "-S", path]

    def owner_matches(self, output: str, name: str, path: str) -> bool:
        return output.strip() == f"{name}: {path}"

    def matches_claim(self, installed: InstalledClaim, claim: Claim) -> bool:
        return installed.configured and (installed.version, installed.dependencies) == (claim.version, ", ".join(claim.dependencies))

    def installed_claims(self, names: Sequence[str]) -> dict[str, InstalledClaim]:
        from host_dependency_packages import InstalledClaim
        completed = subprocess.run(
            ["dpkg-query", "-W", "-f=${Package}\t${db:Status-Abbrev}\t${Version}\t${Depends}\n", *names],
            capture_output=True, text=True, check=False, timeout=PROBE_TIMEOUT_SECONDS,
            env={"PATH": "/usr/bin:/bin", "LC_ALL": "C"}, cwd="/",
        )
        if completed.returncode not in (0, 1):
            raise RequirementsError("dpkg-query could not read SeedDesk's package claims")
        found = {}
        for line in completed.stdout.splitlines():
            fields = line.split("\t")
            # The first column is the desired action, the second the actual state,
            # and the third an error flag. A held, fully installed package is hi.
            # Keep unpacked/half-configured claims as policy evidence too; they still need installation repair.
            if (len(fields) == 4 and len(fields[1]) == 3 and fields[1][0] in "ih"
                    and fields[1][1] in "iUF" and fields[1][2] == " "):
                found[fields[0].partition(":")[0]] = InstalledClaim(fields[2], fields[3], fields[1][0] == "h", fields[1][1] == "i")
        return found

    def pulse_policy(self, present: dict[str, InstalledClaim], *, keep_pulseaudio: bool = False) -> bool:
        """Persist the first install's choice in the development claim's file list.

        Even an unpacked or half-configured claim retains its file-list choice.
        Without a claim, a manual apt mark means the person chose PulseAudio;
        an automatic mark means a dependency brought it, including after removal
        of a previous SeedDesk claim. An explicit opt-out always wins.
        """
        from host_dependency_packages import CLAIMS, PULSE_PATHS
        if keep_pulseaudio:
            return False
        name = CLAIMS["development"]
        if name not in present:
            if "pulseaudio" not in present:
                return True
            automatic = subprocess.run(
                ["apt-mark", "showauto", "pulseaudio"], capture_output=True, text=True, check=False,
                timeout=PROBE_TIMEOUT_SECONDS, env={"PATH": "/usr/bin:/bin", "LC_ALL": "C"}, cwd="/",
            )
            if automatic.returncode != 0:
                raise RequirementsError("apt-mark could not read PulseAudio's automatic/manual mark")
            return "pulseaudio" in {line.partition(":")[0] for line in automatic.stdout.splitlines()}
        completed = subprocess.run(
            ["dpkg-query", "-L", name], capture_output=True, text=True, check=False,
            timeout=PROBE_TIMEOUT_SECONDS, env={"PATH": "/usr/bin:/bin", "LC_ALL": "C"}, cwd="/",
        )
        if completed.returncode != 0:
            raise RequirementsError("dpkg-query could not read the development claim's audio policy")
        owned = {line.removeprefix("/") for line in completed.stdout.splitlines()}
        return bool(owned.intersection(PULSE_PATHS))

    def claim_probe_names(self, names: Sequence[str], tier: str) -> list[str]:
        return [*names, "pulseaudio"] if tier == "development" else list(names)

    def development_files(self, requirements: Requirements, pulse_drop_ins: bool) -> tuple[tuple[str, str], ...]:
        from host_dependency_packages import PULSE_PATHS, PULSE_DROP_IN, QEMU_PACKAGE, QEMU_PATHS, QEMU_DROP_IN
        names = {package.name for package in requirements.in_tiers(["development"])}
        pulse = tuple((path, PULSE_DROP_IN) for path in PULSE_PATHS) if pulse_drop_ins and "pulseaudio" in names else ()
        # Unconditional: the drop-ins defer to libvirt, the one machine-wide user of these units.
        qemu = tuple((path, QEMU_DROP_IN) for path in QEMU_PATHS) if QEMU_PACKAGE in names else ()
        return (*pulse, *qemu)

    def held_note(self, claim: Claim) -> str:
        return f"{claim.name} is held and needs updating. Unhold it with: sudo apt-mark unhold {claim.name}; then run the dependency installer again."

    def report_commands(self, names: Sequence[str]) -> tuple[tuple[str, list[str]], ...]:
        return (("claim packages", ["dpkg-query", "-W", "-f", "${Package} ${Version} ${db:Status-Abbrev}\n", *names]), ("held packages", ["apt-mark", "showhold"]))

    def install_sequence(self, archives: Sequence[str]) -> tuple[tuple[str, ...], ...]:
        if not archives:
            return ()
        return (("apt-get", "-o", "DPkg::Lock::Timeout=600", "update"),
                ("apt-get", "-o", "DPkg::Lock::Timeout=600", "install", "--yes", "--no-remove", "--allow-downgrades", "--reinstall", *archives))

    def install_directory(self, directory: Path, *, upgrade_completed: bool = False) -> None:
        from host_dependency_packages import CLAIMS
        archives = ["./" + name + self.native_package_format for name in CLAIMS.values() if (directory / (name + self.native_package_format)).is_file()]
        if archives:
            print("Installing SeedDesk's apt package claims…", flush=True)
        with package_transaction() as transaction:
            for command in self.install_sequence(archives):
                transaction.run(command, check=True, cwd=directory)

    def bootstrap_native(self, names: Sequence[str]) -> bool:
        missing = []
        for package in names:
            probe = subprocess.run(["dpkg-query", "-W", "-f=${Status}", package],
                                   capture_output=True, text=True, check=False,
                                   env=self.comparison_environment)
            if probe.returncode != 0 or probe.stdout.strip() != "install ok installed":
                missing.append(package)
        if missing:
            with package_transaction() as transaction:
                transaction.run(["apt-get", "-o", "DPkg::Lock::Timeout=600", "update"], check=True)
                transaction.run(["apt-get", "-o", "DPkg::Lock::Timeout=600", "install", "--yes",
                                "--no-remove", "--mark-auto", *missing], check=True)
        return False


class PacmanBackend(PackageBackend):
    id = "pacman"
    claim_description = "pacman package claims"
    bootstrap_requires_invocation = True
    hooks_in_identity = True
    native_package_format = ".pkg.tar.xz"
    query_tool = "/usr/bin/pacman"
    comparison_tool = "/usr/bin/vercmp"
    install_prefix = ("sudo", "pacman", "-Syu", "--needed")
    reinstall_prefix = ("sudo", "pacman", "-Syu")
    archive_install_prefix = ("sudo", "pacman", "-U")
    remove_prefix = ("sudo", "pacman", "-R")
    verify_prefix = ("pacman", "-T")
    comparison_environment = {"PATH": "/usr/bin:/bin", "LC_ALL": "C"}

    def valid_name(self, name: str) -> bool:
        return PACMAN_NAME.fullmatch(name) is not None

    def valid_version(self, version: str) -> bool:
        return PACMAN_VERSION.fullmatch(version) is not None

    def query(self, names: Sequence[str], key_order: bool) -> tuple[list[str], dict[str, str]]:
        return [self.query_tool, "-Q", "--", *names], self.comparison_environment

    def repository_query(self, names: Sequence[str]) -> list[str]:
        # Arch is a rolling release: every Arch host is its one validated
        # release, so no unvalidated release ever needs this query.
        raise RequirementsError("Arch is a rolling release with no unvalidated releases to check")

    def repository_result(self, result: subprocess.CompletedProcess, names: Sequence[str]) -> dict[str, str]:
        raise RequirementsError("Arch is a rolling release with no unvalidated releases to check")

    def repository_refresh_advice(self) -> str:
        return "Complete a full system upgrade with sudo pacman -Syu and try again."

    def query_result(self, result: subprocess.CompletedProcess, names: Sequence[str], key_order: bool) -> dict[str, str]:
        errors = self.diagnostics(result.stderr or "")
        if result.returncode == 1:
            # LC_ALL=C is part of the command contract. Unknown packages are
            # the only status-1 reply that may establish package absence.
            expected = {f"error: package '{name}' was not found" for name in names}
            if not errors or any(line not in expected for line in errors):
                raise self.query_failure(result)
        elif result.returncode != 0 or errors:
            raise self.query_failure(result)
        found = {}
        for line in result.stdout.splitlines():
            fields = line.split()
            if len(fields) != 2 or not self.valid_name(fields[0]) or not self.valid_version(fields[1]):
                raise RequirementsError(f"{self.query_tool} returned an invalid installed-package line: {line!r}")
            name, version = fields
            if f"error: package '{name}' was not found" in errors:
                raise RequirementsError(f"{self.query_tool} reported package {name!r} both installed and absent")
            if name in found and found[name] != version:
                raise RequirementsError(f"{self.query_tool} contradicted installed package {name!r}")
            found[name] = version
        return found

    def environment_versions(self, names: Sequence[str]) -> tuple[tuple[str, str | None], ...]:
        found = {}
        # Each target has its own result, so a virtual target is attributed to
        # its actual installed provider without relying on output ordering.
        for name in dict.fromkeys(names):
            versions = self.versions([name], key_order=True)
            if versions:
                found.update(versions)
            else:
                found[name] = None
        return tuple(sorted(found.items()))

    def diagnostics(self, stderr: str) -> list[str]:
        # Only the documented parser's unknown-directive warning is harmless.
        warning = r"warning: config file .+, line [0-9]+: directive '[^']+' in section '[^']+' not recognized\."
        return [line for line in stderr.splitlines() if re.fullmatch(warning, line) is None]

    def satisfied_packages(self, names: Sequence[str], minimum_versions: dict[str, str]) -> set[str]:
        names = list(dict.fromkeys(names))
        if not names:
            return set()
        if not all(self.valid_name(name) for name in names) or not all(self.valid_version(v) for v in minimum_versions.values()):
            raise RequirementsError("invalid native dependency")
        dependencies = {name + (">=" + minimum_versions[name] if name in minimum_versions else ""): name
                        for name in names}
        try:
            result = subprocess.run([self.query_tool, "-T", "--", *dependencies], capture_output=True,
                                    text=True, check=False, timeout=PROBE_TIMEOUT_SECONDS,
                                    env=self.comparison_environment, cwd="/")
        except (OSError, subprocess.TimeoutExpired) as error:
            raise RequirementsError(f"{self.query_tool} could not test dependencies: {error}") from error
        missing = result.stdout.splitlines()
        if (self.diagnostics(result.stderr or "") or
                (result.returncode == 0 and missing) or
                (result.returncode == 127 and (not missing or len(set(missing)) != len(missing))) or
                result.returncode not in (0, 127) or any(dep not in dependencies for dep in missing)):
            raise self.query_failure(result)
        return set(names).difference(dependencies[dep] for dep in missing)

    def comparison(self, version: str, minimum: str) -> list[str]:
        return [self.comparison_tool, version, minimum]

    def comparison_result(self, result: subprocess.CompletedProcess) -> bool:
        if result.returncode == 0 and not result.stderr and re.fullmatch(r"-?[0-9]+", result.stdout.strip()):
            return int(result.stdout.strip()) >= 0
        raise RequirementsError(f"{self.comparison_tool} could not compare package versions")

    def installation_instructions(self, tier: str) -> list[str]:
        return ["Install the mapped packages with:"]


    def claim_version(self, format_version: str, digest: str) -> str:
        return format_version + ".archive5.sha256." + digest + "-1"

    def valid_claim_version(self, version: str) -> bool:
        # PKGBUILD: pkgver excludes whitespace, colon, slash and hyphen;
        # pkgrel is a positive integer with an optional positive subrelease.
        return re.fullmatch(r"(?:[0-9]+:)?[^\s:/\-\x00-\x1f\x7f]+-[1-9][0-9]*(?:\.[1-9][0-9]*)?", version) is not None

    def claim_metadata(self, claim: Claim) -> str:
        from host_dependency_packages import payload
        size = sum(len(payload(claim, path, content)) for path, content in claim.files)
        architecture = os.uname().machine if claim.native_root else "any"
        return (f"pkgname = {claim.name}\npkgbase = {claim.name}\n"
                f"pkgver = {claim.version}\npkgdesc = SeedDesk {claim.tier} host requirements\n"
                "url = \nbuilddate = 0\npackager = SeedDesk <seeddesk@localhost>\n"
                f"size = {size}\narch = {architecture}\nlicense = MIT\nxdata = pkgtype=pkg\n"
                + "".join(f"depend = {value}\n" for value in claim.dependencies)
                + "optdepend = pacman-contrib: refreshed package update notices using a private database\n")

    def claim_hooks(self, claim: Claim) -> str:
        scripts = dict(claim.maintainer_scripts)
        fragments = dict(PACMAN_HOOKS.read(claim.native_root or Path(__file__).resolve().parents[2],
            **{name.upper(): scripts.get(name, "").removeprefix("#!/bin/sh\n")
               for name in ("postinst", "prerm", "postrm")}))
        return "".join(text for name, text in fragments.items()
                       if name in scripts or name == "post_upgrade" and "postinst" in scripts)

    def dependency(self, package: Package) -> str:
        native = getattr(package, "native_dependency", None)
        if package.alternatives and native is None:
            raise RequirementsError(f"pacman claim needs a single package or virtual provider for {package.name}; alternatives cannot express an OR dependency")
        return (native or package.name) + (f">={package.minimum_version}" if package.minimum_version else "")

    def dependencies(self, packages: Sequence[Package]) -> tuple[str, ...]:
        return tuple(sorted({self.dependency(package) for package in packages}))

    def build_claim(self, claim: Claim, output: Path) -> Path:
        from host_dependency_packages import host_console_login, host_spawner, payload
        output.mkdir(parents=True, exist_ok=True)
        archive = output / (claim.name + self.native_package_format)
        entries = ((".PKGINFO", claim.pkginfo),
                   *(((".INSTALL", claim.install_script),) if claim.install_script else ()),
                   *((path, payload(claim, path, content)) for path, content in claim.files))
        # The official Arch core/extra file lists own none of these drop-in
        # directories. Claim them only when the payload creates them. Shared
        # parents, including polkit's rules.d, retain native metadata.
        private_directories = {"usr/lib/seeddesk", "usr/share/seeddesk",
                               "usr/lib/systemd/system/seeddesk.service.d",
                               "usr/lib/systemd/system/sockets.target.d",
                               "usr/lib/systemd/system/sysinit.target.d",
                               "etc/wireplumber",
                               "etc/wireplumber/main.lua.d",
                               "etc/wireplumber/wireplumber.conf.d"}
        directories = sorted({parent.as_posix() for path, _ in claim.files
                              for parent in Path(path).parents
                              if parent.as_posix() in private_directories
                              or parent.as_posix().startswith(("usr/lib/seeddesk/", "usr/share/seeddesk/"))
                              or re.fullmatch(r"usr/lib/systemd/system/user@[0-9]+\.service\.d", parent.as_posix())})
        records = []
        for path in directories:
            records.append(f"./{path} type=dir uid=0 gid=0 mode=755 time=0.0")
        for path, content in entries:
            data = content if isinstance(content, bytes) else content.encode()
            # libalpm stores metadata (including .INSTALL) with mode 0644:
            # https://lists.archlinux.org/pipermail/pacman-dev/2014-October/019412.html
            # Its mtree must describe those installed permissions for -Qkk.
            mode = 0o644 if path.startswith(".") else claim.payload_mode(path)
            escaped = "".join(f"\\{ord(c):03o}" if c.isspace() or c in "\\#" else c for c in path)
            records.append(f"./{escaped} type=file uid=0 gid=0 mode={mode:o} size={len(data)} time=0.0 sha256digest={hashlib.sha256(data).hexdigest()}")
        mtree = gzip.compress(("#mtree\n" + "\n".join(records) + "\n").encode(), mtime=0)
        entries = (*entries, (".MTREE", mtree))
        # Metadata and payload are deterministic and root-owned without requiring
        # root or makepkg. Publish the finished compressed tar as one file.
        with atomic_file.replacing(archive, "wb") as stream:
            with tarfile.open(fileobj=stream, mode="w:xz", format=tarfile.USTAR_FORMAT) as tar:
                for path in directories:
                    member = tarfile.TarInfo(path + "/")
                    member.type = tarfile.DIRTYPE
                    member.mode = 0o755
                    member.uname = member.gname = "root"
                    tar.addfile(member)
                for path, content in entries:
                    member = tarfile.TarInfo(path)
                    data = content if isinstance(content, bytes) else content.encode()
                    member.size = len(data)
                    member.mode = 0o644 if path.startswith(".") else claim.payload_mode(path)
                    member.uname = member.gname = "root"
                    tar.addfile(member, io.BytesIO(data))
        archive.chmod(0o644)
        return archive

    def owner_query(self, path: str) -> list[str]:
        return [self.query_tool, "-Qqo", "--", path]

    def owner_matches(self, output: str, name: str, path: str) -> bool:
        return output.strip() == name

    def matches_claim(self, installed: InstalledClaim, claim: Claim) -> bool:
        return installed.configured and (installed.version, sorted(installed.dependencies.split(", ")) if installed.dependencies else []) == (claim.version, sorted(claim.dependencies))

    def parse_claims(self, output, ignored, names):
        from host_dependency_packages import InstalledClaim
        result = {}
        for record in output.strip().split("\n\n"):
            fields: dict[str, str] = {}
            key = None
            for line in record.splitlines():
                if line.startswith(" ") and key is not None:
                    fields[key] += " " + line.strip()
                else:
                    label, separator, value = line.partition(":")
                    if not separator:
                        raise RequirementsError("pacman returned malformed claim metadata")
                    key = label.strip()
                    fields[key] = value.strip()
            if not fields:
                continue
            name = fields.get("Name")
            if name not in names or not fields.get("Version") or "Depends On" not in fields:
                raise RequirementsError("pacman returned incomplete claim metadata")
            dependencies = fields["Depends On"]
            result[name] = InstalledClaim(fields["Version"], "" if dependencies == "None" else
                                          ", ".join(sorted(dependencies.split())), name in ignored)
        return result

    def installed_claims(self, names: Sequence[str]) -> dict[str, InstalledClaim]:
        ignored = self.ignored_packages(names, include_hold=True)
        completed = self.probe([self.query_tool, "-Qi", "--", *names], absent_ok=True)
        return self.parse_claims(completed.stdout, ignored, names)

    def pulse_policy(self, present: dict[str, InstalledClaim], *, keep_pulseaudio: bool = False) -> bool:
        return False

    def claim_probe_names(self, names: Sequence[str], tier: str) -> list[str]:
        return list(names)

    def development_files(self, requirements: Requirements, pulse_drop_ins: bool) -> tuple[tuple[str, str], ...]:
        return ()

    def held_note(self, claim: Claim) -> str:
        return f"{claim.name} is held and needs updating. Remove its matching IgnorePkg/IgnoreGroup or HoldPkg entry from pacman's configuration, then run the dependency installer again."

    def report_commands(self, names: Sequence[str]) -> tuple[tuple[str, list[str]], ...]:
        return (("claim packages", [self.query_tool, "-Qi", "--", *names]), *((directive, ["/usr/bin/pacman-conf", directive]) for directive in ("IgnorePkg", "IgnoreGroup", "HoldPkg")))

    def install_sequence(self, archives: Sequence[str]) -> tuple[tuple[str, ...], ...]:
        if not archives:
            return ()
        return ((self.query_tool, "-Syu"), (self.query_tool, "-U", "--", *archives))

    def probe(self, command, *, absent_ok=False):
        result = subprocess.run(command, capture_output=True, text=True, check=False,
                                timeout=PROBE_TIMEOUT_SECONDS, env=self.comparison_environment, cwd="/")
        errors = self.diagnostics(result.stderr or "")
        targets = command[command.index("--") + 1:] if "--" in command else []
        expected = {f"error: package '{name}' was not found" for name in targets}
        if (result.returncode not in ((0, 1) if absent_ok else (0,))
                or (result.returncode == 0 and errors)
                or (result.returncode == 1 and (any(line not in expected for line in errors) or (targets and not errors)))):
            raise RequirementsError(f"{command[0]} could not read package policy: {result.stderr.strip()}")
        return result

    def ignored_packages(self, names, *, include_hold=False):
        """Ask pacman's parser so includes, repeated directives and globs agree."""
        patterns = self.probe(["/usr/bin/pacman-conf", "IgnorePkg"]).stdout.split()
        if include_hold:
            patterns += self.probe(["/usr/bin/pacman-conf", "HoldPkg"]).stdout.split()
        groups = self.probe(["/usr/bin/pacman-conf", "IgnoreGroup"]).stdout.split()
        ignored = {name for name in names if any(fnmatch.fnmatchcase(name, pattern) for pattern in patterns)}
        if groups:
            # Installed groups alone miss a held dependency not installed yet,
            # or a new group assignment in the sync repository. -Sgg includes
            # members; -Sg without a target lists only group names.
            for option in ("-Qg", "-Sgg"):
                membership = self.probe([self.query_tool, option], absent_ok=True).stdout
                for line in membership.splitlines():
                    fields = line.split()
                    if len(fields) != 2:
                        raise RequirementsError("pacman returned malformed group membership")
                    group, name = fields
                    if name in names and any(fnmatch.fnmatchcase(group, pattern) for pattern in groups):
                        ignored.add(name)
        return ignored

    def package_snapshot(self):
        versions = self.query_result(self.probe([self.query_tool, "-Q"]), [], False)
        reasons = self.installed_reasons()
        if set(versions) != set(reasons):
            raise RequirementsError("pacman's dependency snapshot changed during inspection")
        return {name: (version, not reasons[name]) for name, version in versions.items()}

    def installed_reasons(self):
        reasons = {}
        for option, explicit in (("-Qqe", True), ("-Qqd", False)):
            for name in self.probe([self.query_tool, option], absent_ok=True).stdout.splitlines():
                if not self.valid_name(name) or name in reasons:
                    raise RequirementsError("pacman returned malformed install reasons")
                reasons[name] = explicit
        return reasons

    def restore_reasons(self, before, after):
        with package_transaction() as transaction:
            for explicit, option in ((False, "--asdeps"), (True, "--asexplicit")):
                changed = [name for name, was_explicit in before.items()
                           if was_explicit == explicit and name in after and after[name] != explicit]
                for offset in range(0, len(changed), 128):
                    transaction.run([self.query_tool, "-D", option, "--", *changed[offset:offset + 128]],
                                   check=True, env=self.comparison_environment, cwd="/")

    def run_transaction(self, commands, before):
        try:
            with package_transaction() as transaction:
                for command in commands:
                    transaction.run(command, check=True, env=os.environ.copy(), cwd="/")
        except BaseException as original:
            try:
                self.restore_reasons(before, self.installed_reasons())
            except BaseException as restoration:
                print(f"SeedDesk warning: package reasons could not be restored after the failed transaction: {restoration}", file=sys.stderr)
                original.add_note(f"Package reason restoration also failed: {restoration}")
            raise
        else:
            self.restore_reasons(before, self.installed_reasons())

    def repository_packages(self):
        repository = set(self.probe([self.query_tool, "-Qqn"], absent_ok=True).stdout.splitlines())
        if not all(self.valid_name(name) for name in repository):
            raise RequirementsError("pacman returned malformed repository package names")
        return repository

    def refuse_ignored_upgrade(self, blocked):
        if blocked:
            raise RequirementsError(
                "A complete Arch upgrade cannot keep ignored packages: " + ", ".join(sorted(blocked))
                + ". Review IgnorePkg/IgnoreGroup in pacman's configuration, complete sudo pacman -Syu, "
                "then run the dependency installer again. SeedDesk never overrides these holds.")

    def bootstrap_native(self, names: Sequence[str]) -> bool:
        from host_dependency_packages import CLAIMS
        before = self.installed_reasons()
        missing = [name for name in names if name not in before]
        if not missing:
            return False
        repository = self.repository_packages()
        blocked = self.ignored_packages(list(before)).intersection(repository).difference(CLAIMS.values())
        blocked.update(self.ignored_packages(missing, include_hold=True))
        self.refuse_ignored_upgrade(blocked)
        self.run_transaction(([self.query_tool, "-Syu", "--asdeps", "--needed", "--", *missing],), before)
        return True

    def install_directory(self, directory: Path, *, upgrade_completed: bool = False) -> None:
        from host_dependency_packages import CLAIMS
        CLAIM_NAMES = tuple(CLAIMS.values())
        archives = [os.fspath(directory / (name + self.native_package_format)) for name in CLAIM_NAMES
                    if (directory / (name + self.native_package_format)).is_file()]
        if not archives:
            return
        before = self.installed_reasons()
        ignored = self.ignored_packages(list(before))
        # Skipping a repository package during -Syu would still be a partial
        # upgrade. Current local claims may be ignored; they have no repository
        # update, and the builder omitted them. All other installed holds require
        # the person to resolve their upgrade policy first.
        repository = self.repository_packages()
        blocked = ignored.intersection(repository).difference(CLAIM_NAMES)
        targets = {Path(archive).name.removesuffix(self.native_package_format) for archive in archives}
        dependencies = set()
        for archive in archives:
            with tarfile.open(archive, "r:xz") as package:
                metadata = package.extractfile(".PKGINFO")
                if metadata is None:
                    raise RequirementsError(f"missing package metadata in {archive}")
                for line in metadata.read().decode().splitlines():
                    if line.startswith("depend = "):
                        dependencies.add(re.split(r"[<>=]", line.removeprefix("depend = "), maxsplit=1)[0])
        blocked.update(self.ignored_packages(list(dependencies)).difference(set(before).difference(repository)))
        blocked.update(self.ignored_packages(list(targets), include_hold=True))
        self.refuse_ignored_upgrade(blocked)
        print("Arch needs a complete system upgrade before local claims; pacman will ask for confirmation.", flush=True)
        commands = self.install_sequence(archives)
        if upgrade_completed:
            commands = commands[1:]
        self.run_transaction(commands, before)


def dnf_holds(versionlock: str, main_config: str) -> list[str]:
    """Patterns protecting installed packages: `dnf versionlock list` names each
    entry on a "Package name: PATTERN" line, and `dnf --dump-main-config`
    prints `excludepkgs = a, b` (exclude is its alias)."""
    patterns = []
    for line in versionlock.splitlines():
        if line.startswith("Package name: "):
            pattern = line.removeprefix("Package name: ").split(" # ")[0].strip()
            if not pattern or any(character.isspace() for character in pattern):
                raise RequirementsError("dnf returned an unrecognized versionlock entry")
            patterns.append(pattern)
    for line in main_config.splitlines():
        key, separator, value = line.partition("=")
        if separator and key.strip() in ("excludepkgs", "exclude"):
            patterns.extend(pattern for pattern in re.split(r"[,\s]+", value) if pattern)
    return patterns


class DnfBackend(PackageBackend):
    """Fedora's dnf over the rpm database. rpm answers installed-package and
    version questions; dnf owns repositories, transactions, holds and reasons."""
    id = "dnf"
    claim_description = "dnf package claims"
    hooks_in_identity = True
    native_package_format = ".rpm"
    query_tool = "/usr/bin/rpm"
    comparison_tool = "/usr/bin/rpm"
    dnf_tool = "/usr/bin/dnf"
    # dnf takes no "--"; validated names and ./ paths never read as options.
    install_prefix = ("sudo", "dnf", "install")
    reinstall_prefix = ("sudo", "dnf", "reinstall")
    archive_install_prefix = ("sudo", "dnf", "install")
    remove_prefix = ("sudo", "dnf", "remove")
    verify_prefix = ("rpm", "-q")
    comparison_environment = {"PATH": "/usr/bin:/bin", "LC_ALL": "C"}

    def valid_name(self, name: str) -> bool:
        return RPM_NAME.fullmatch(name) is not None

    def valid_version(self, version: str) -> bool:
        return RPM_VERSION.fullmatch(version) is not None

    def archive_install_command(self, paths: Iterable[str]) -> str:
        paths = list(paths)
        if any(not path.startswith(("/", "./")) for path in paths):
            raise RequirementsError("dnf archive paths must be absolute or begin with ./")
        return shlex.join([*self.archive_install_prefix, *paths])

    def query(self, names: Sequence[str], key_order: bool) -> tuple[list[str], dict[str, str]]:
        return [self.query_tool, "-q", f"--queryformat=%{{NAME}}\t{RPM_EVR}\n", *names], self.comparison_environment

    def query_result(self, result: subprocess.CompletedProcess, names: Sequence[str], key_order: bool) -> dict[str, str]:
        # rpm prints "package NAME is not installed" on stdout for each absent
        # name and exits with the number of names it did not find, at most 254.
        absent = 0
        found: dict[str, str] = {}
        for line in result.stdout.splitlines():
            if line.startswith("package ") and line.endswith(" is not installed"):
                if line.removeprefix("package ").removesuffix(" is not installed") not in names:
                    raise RequirementsError(f"rpm reported an unrequested package absent: {line!r}")
                absent += 1
                continue
            fields = line.split("\t")
            if len(fields) != 2 or not self.valid_name(fields[0]) or not self.valid_version(fields[1]):
                raise RequirementsError(f"rpm returned an invalid installed-package line: {line!r}")
            name, version = fields
            # Multilib packages appear once per architecture at one version.
            if found.setdefault(name, version) != version:
                raise RequirementsError(f"rpm contradicted installed package {name!r}")
        if result.stderr or result.returncode != min(absent, 254):
            raise self.query_failure(result)
        return found

    def comparison(self, version: str, minimum: str) -> list[str]:
        # Both versions passed the rpm grammar, which admits no quote,
        # backslash or macro character, so they are safe inside the string.
        return [self.comparison_tool, "--eval", f'%{{lua:print(rpm.vercmp("{version}", "{minimum}"))}}']

    def comparison_result(self, result: subprocess.CompletedProcess) -> bool:
        ordering = result.stdout.strip()
        if result.returncode == 0 and not result.stderr and ordering in ("-1", "0", "1"):
            return ordering != "-1"
        raise RequirementsError(f"{self.comparison_tool} could not compare package versions")

    def repository_query(self, names: Sequence[str]) -> list[str]:
        return [self.dnf_tool, "--cacheonly", "--quiet", "repoquery", "--available", "--latest-limit=1",
                "--queryformat=%{name}\t%{evr}\n", *names]

    def repository_result(self, result: subprocess.CompletedProcess, names: Sequence[str]) -> dict[str, str]:
        # repoquery prints one row per offered package and architecture and
        # nothing for a name no configured repository offers.
        if result.returncode != 0:
            detail = (result.stderr or "").strip() or f"exit status {result.returncode}"
            raise RequirementsError(f"dnf could not say which packages this machine's repositories offer: {detail}")
        found: dict[str, str] = {}
        for line in result.stdout.splitlines():
            if not line.strip():
                continue
            name, separator, version = line.partition("\t")
            if not separator or not self.valid_name(name) or not self.valid_version(version):
                raise RequirementsError(f"dnf returned an unrecognized package row: {line!r}")
            if name in names and found.setdefault(name, version) != version:
                raise RequirementsError(f"dnf offered {name} at two different versions")
        return found

    def repository_refresh_advice(self) -> str:
        # Every query reads the system's metadata cache: root's dnf directly,
        # an account's through the fresh copy private_query's empty cache
        # takes of it. The account's own ~/.cache/libdnf5, which plain
        # `dnf makecache` fills, is never read.
        return "If this machine's package lists may be out of date, refresh them with sudo dnf makecache and try again."

    def installation_instructions(self, tier: str) -> list[str]:
        # Both sudo commands install every claim, development included.
        return ["Install everything at once with:", "  sudo make run-fast", "or by hand:"]

    @contextmanager
    def private_query(self, command: list[str]):
        """dnf run by an account logs to ~/.local/state/dnf5.log and copies
        repository metadata into ~/.cache/libdnf5, both outliving SeedDesk;
        setup's checks run there after dropping to the account. Those
        read-only queries use a private directory removed once they return.
        Root's dnf keeps its system log and cache."""
        if command[0] != self.dnf_tool or os.geteuid() == 0:
            yield command
            return
        with tempfile.TemporaryDirectory(prefix="seeddesk-dnf-") as private:
            yield [command[0], f"--setopt=logdir={private}", f"--setopt=cachedir={private}/cache", *command[1:]]

    def probe(self, command: list[str]) -> str:
        try:
            with self.private_query(command) as private:
                result = subprocess.run(private, capture_output=True, text=True, check=False,
                                        timeout=PROBE_TIMEOUT_SECONDS, env=self.comparison_environment, cwd="/")
        except (OSError, subprocess.TimeoutExpired) as error:
            raise RequirementsError(f"{command[0]} could not read package policy: {error}") from error
        if result.returncode != 0:
            raise RequirementsError(f"{command[0]} could not read package policy: {result.stderr.strip()}")
        return result.stdout

    def holds(self) -> list[str]:
        return dnf_holds(self.probe([self.dnf_tool, "--quiet", "versionlock", "list"]),
                         self.probe([self.dnf_tool, "--dump-main-config"]))

    def installed_rows(self, names: Sequence[str] = ()) -> dict[str, tuple[str, str]]:
        """Installed packages with dnf's recorded reasons: {name: (version, reason)}."""
        rows: dict[str, tuple[str, str]] = {}
        output = self.probe([self.dnf_tool, "--quiet", "repoquery", "--installed",
                             "--queryformat=%{name}\t%{evr}\t%{reason}\n", *names])
        for line in output.splitlines():
            if not line:
                continue
            fields = line.split("\t")
            if len(fields) != 3 or not self.valid_name(fields[0]) or not self.valid_version(fields[1]):
                raise RequirementsError(f"dnf returned an unrecognized installed package: {line!r}")
            name, version, reason = fields
            if rows.setdefault(name, (version, reason)) != (version, reason):
                rows[name] = (version, "Ambiguous")
        return rows

    def package_snapshot(self):
        # Multilib names whose architectures disagree are never automatic.
        return {name: (version, reason in ("Dependency", "Weak Dependency"))
                for name, (version, reason) in self.installed_rows().items()}

    def claim_version(self, format_version: str, digest: str) -> str:
        return format_version + "-archive2.sha256." + digest

    def valid_claim_version(self, version: str) -> bool:
        # rpm: version and release contain no hyphen; Fedora claims carry no epoch.
        return re.fullmatch(r"[A-Za-z0-9][A-Za-z0-9._+~^]*-[A-Za-z0-9][A-Za-z0-9._+~^]*", version) is not None

    def claim_metadata(self, claim: Claim) -> str:
        version, release = claim.version.split("-", 1)
        return (f"Name: {claim.name}\nVersion: {version}\nRelease: {release}\n"
                f"Architecture: {self.claim_architecture(claim)}\n"
                f"Summary: SeedDesk {claim.tier} host requirements\n"
                + "".join(f"Requires: {value}\n" for value in claim.dependencies))

    def claim_architecture(self, claim: Claim) -> str:
        return os.uname().machine if claim.native_root else "noarch"

    def claim_hooks(self, claim: Claim) -> str:
        return "".join(f"%{name}\n{text}" for name, text in self.scriptlets(claim).items())

    def scriptlets(self, claim: Claim) -> dict[str, str]:
        """Debian-style maintainer scripts as rpm scriptlets. %post runs on
        install and upgrade; %preun and %postun act only when the package is
        erased, never for the old version an upgrade replaces."""
        scripts = dict(claim.maintainer_scripts)
        fragments = dict(DNF_HOOKS.read(claim.native_root or Path(__file__).resolve().parents[2],
            **{name.upper(): scripts.get(name, "").removeprefix("#!/bin/sh\n")
               for name in ("postinst", "prerm", "postrm")}))
        return {native: fragments[native] for native, debian in (("post", "postinst"), ("preun", "prerm"), ("postun", "postrm"))
                if debian in scripts}

    def dependency(self, package: Package) -> str:
        suffix = f" >= {package.minimum_version}" if package.minimum_version else ""
        names = [name + suffix for name in (package.name, *package.alternatives)]
        # rpm's rich dependencies express alternatives directly.
        return names[0] if len(names) == 1 else "(" + " or ".join(names) + ")"

    def dependencies(self, packages: Sequence[Package]) -> tuple[str, ...]:
        return tuple(sorted({self.dependency(package) for package in packages}))

    def build_claim(self, claim: Claim, output: Path) -> Path:
        import host_rpm_package
        from host_dependency_packages import payload
        output.mkdir(parents=True, exist_ok=True)
        archive = output / (claim.name + self.native_package_format)
        # Claim only directories no Fedora package owns, as on Arch; shared
        # parents, including polkit's rules.d, keep their native owners. rpm
        # leaves a parent it created for a payload behind on erase unless a
        # package owns it; Fedora 44's wireplumber does not own its 0.5
        # drop-in directory.
        private_directories = {"usr/lib/seeddesk", "usr/share/seeddesk",
                               "usr/lib/systemd/system/seeddesk.service.d",
                               "usr/lib/systemd/system/sockets.target.d",
                               "usr/lib/systemd/system/sysinit.target.d",
                               "etc/wireplumber/wireplumber.conf.d"}
        directories = sorted({parent.as_posix() for path, _ in claim.files
                              for parent in Path(path).parents
                              if parent.as_posix() in private_directories
                              or parent.as_posix().startswith(("usr/lib/seeddesk/", "usr/share/seeddesk/"))
                              or re.fullmatch(r"usr/lib/systemd/system/user@[0-9]+\.service\.d", parent.as_posix())})
        version, release = claim.version.split("-", 1)
        scriptlets = self.scriptlets(claim)
        data = host_rpm_package.build(
            name=claim.name, version=version, release=release,
            architecture=self.claim_architecture(claim),
            summary=f"SeedDesk {claim.tier} host requirements",
            description="Holds dnf dependencies for this checkout's declared host requirements.",
            license="MIT", requires=claim.dependencies,
            files=[(path, payload(claim, path, content), claim.payload_mode(path)) for path, content in claim.files],
            directories=directories, post=scriptlets.get("post"), preun=scriptlets.get("preun"),
            postun=scriptlets.get("postun"),
            # An access list shows its mask as the file's group mode, so a granted file never has its
            # payload mode. Setup's own check compares the whole list (access_failures).
            changed_modes=[path for path, _, _ in claim.file_access])
        # Publish the finished package as one file.
        with atomic_file.replacing(archive, "wb") as stream:
            stream.write(data)
        archive.chmod(0o644)
        return archive

    def owner_query(self, path: str) -> list[str]:
        return [self.query_tool, "-qf", "--queryformat=%{NAME}\n", path]

    def owner_matches(self, output: str, name: str, path: str) -> bool:
        return output.strip() == name

    def matches_claim(self, installed: InstalledClaim, claim: Claim) -> bool:
        return installed.configured and (installed.version, sorted(installed.dependencies.split(", ")) if installed.dependencies else []) == (claim.version, sorted(claim.dependencies))

    def installed_requires(self, names: Sequence[str]) -> dict[str, str]:
        """Each installed claim's own Requires, without the rpmlib() features
        and scriptlet interpreter the archive format adds."""
        try:
            result = subprocess.run([self.query_tool, "-q", "--queryformat=%{NAME}[\t%{REQUIRENEVRS}]\n", *names],
                                    capture_output=True, text=True, check=False, timeout=PROBE_TIMEOUT_SECONDS,
                                    env=self.comparison_environment, cwd="/")
        except (OSError, subprocess.TimeoutExpired) as error:
            raise RequirementsError(f"rpm could not read SeedDesk's package claims: {error}") from error
        requires: dict[str, str] = {}
        absent = 0
        for line in result.stdout.splitlines():
            if line.startswith("package ") and line.endswith(" is not installed"):
                absent += 1
                continue
            name, *dependencies = line.split("\t")
            if name not in names or name in requires:
                raise RequirementsError("rpm returned unrecognized claim dependencies")
            requires[name] = ", ".join(sorted(dependency for dependency in dependencies
                                              if not dependency.startswith("rpmlib(") and dependency != "/bin/sh"))
        if result.stderr or result.returncode != min(absent, 254):
            raise RequirementsError("rpm could not read SeedDesk's package claims")
        return requires

    def installed_claims(self, names: Sequence[str]) -> dict[str, InstalledClaim]:
        from host_dependency_packages import InstalledClaim
        patterns = self.holds()
        rows = {name: version for name, (version, _) in self.installed_rows(names).items() if name in names}
        requires = self.installed_requires(list(rows)) if rows else {}
        return {name: InstalledClaim(version, requires.get(name, ""),
                                     any(fnmatch.fnmatchcase(name, pattern) for pattern in patterns))
                for name, version in rows.items()}

    def pulse_policy(self, present: dict[str, InstalledClaim], *, keep_pulseaudio: bool = False) -> bool:
        # pipewire-pulseaudio and pulseaudio conflict on Fedora; the claim's
        # rich dependency keeps whichever provider is installed.
        return False

    def claim_probe_names(self, names: Sequence[str], tier: str) -> list[str]:
        return list(names)

    def development_files(self, requirements: Requirements, pulse_drop_ins: bool) -> tuple[tuple[str, str], ...]:
        return ()

    def held_note(self, claim: Claim) -> str:
        return (f"{claim.name} is held and needs updating. Remove its dnf versionlock entry (sudo dnf versionlock delete {claim.name}) "
                "or its excludepkgs pattern in dnf's configuration, then run the dependency installer again.")

    def report_commands(self, names: Sequence[str]) -> tuple[tuple[str, list[str]], ...]:
        return (("claim packages", [self.query_tool, "-q", *names]),
                ("version locks", [self.dnf_tool, "versionlock", "list"]),
                ("main configuration", [self.dnf_tool, "--dump-main-config"]))

    def install_sequence(self, archives: Sequence[str]) -> tuple[tuple[str, ...], ...]:
        if not archives:
            return ()
        return ((self.dnf_tool, "install", "--assumeyes", *archives),)

    def install_directory(self, directory: Path, *, upgrade_completed: bool = False) -> None:
        from host_dependency_packages import CLAIMS
        archives = ["./" + name + self.native_package_format for name in CLAIMS.values()
                    if (directory / (name + self.native_package_format)).is_file()]
        if archives:
            print("Installing SeedDesk's dnf package claims…", flush=True)
        with package_transaction() as transaction:
            for command in self.install_sequence(archives):
                transaction.run(command, check=True, cwd=directory, env=self.comparison_environment)

    def bootstrap_native(self, names: Sequence[str]) -> bool:
        installed = self.versions(names)
        missing = [name for name in names if name not in installed]
        if missing:
            with package_transaction() as transaction:
                transaction.run([self.dnf_tool, "install", "--assumeyes", *missing], check=True,
                                env=self.comparison_environment, cwd="/")
                # dnf5 confirms reason changes too; without an answer it aborts.
                transaction.run([self.dnf_tool, "mark", "--assumeyes", "dependency", *missing], check=True,
                                env=self.comparison_environment, cwd="/")
        return False


# Registration belongs to backend implementations; shared consumers use only
# PackageBackend. A new implementation needs no shared dispatch branches.
BACKENDS = {name: implementation() for name, implementation in PackageBackend.implementations.items()}


def installed_packages(names: Sequence[str], minimum_versions: dict[str, str] | None = None,
                       *, backend: str = "dpkg") -> set[str]:
    probe = BACKENDS[backend]
    return probe.satisfied_packages(names, minimum_versions or {})



def minimum_versions(packages: Sequence[Package]) -> dict[str, str]:
    return {name: package.minimum_version for package in packages if package.minimum_version is not None
            for name in (package.name, *package.alternatives) if package.gap is None and package.not_applicable is None}


def missing(requirements: Requirements, tiers: Iterable[str],
            installed: Callable[[str], bool]) -> tuple[Package, ...]:
    return tuple(package for package in requirements.in_tiers(tiers) if not package.satisfied(installed))


def probe_missing(requirements: Requirements, tiers: Iterable[str]) -> tuple[Package, ...]:
    wanted = requirements.in_tiers(tiers)
    present = installed_packages([name for package in wanted if package.gap is None and package.not_applicable is None for name in (package.name, *package.alternatives)],
                                 minimum_versions(wanted), backend=requirements.backend)
    return missing(requirements, tiers, present.__contains__)


def unavailable(requirements: Requirements, tiers: Iterable[str], available: dict[str, str],
                at_least: Callable[[str, str], bool]) -> tuple[Package, ...]:
    """Needs the configured repositories cannot satisfy, given offered versions."""
    return tuple(package for package in requirements.in_tiers(tiers) if package.not_applicable is None and (
        package.gap is not None or not any(
            name in available and (package.minimum_version is None or at_least(available[name], package.minimum_version))
            for name in (package.name, *package.alternatives))))


def release_availability(requirements: Requirements, tiers: Iterable[str]) -> tuple[Package, ...]:
    """Ask this release's own repositories, read-only, for every needed package."""
    tiers = tuple(tiers)
    backend = BACKENDS[requirements.backend]
    names = [name for package in requirements.in_tiers(tiers) if package.gap is None and package.not_applicable is None
             for name in (package.name, *package.alternatives)]
    return unavailable(requirements, tiers, backend.available_versions(names), backend.version_at_least)


def release_notice(requirements: Requirements) -> str:
    return (f"SeedDesk has not been validated on this release ({requirements.profile_id}) yet. "
            "Every package it needs is available from this machine's package sources, so it continues. "
            "Acceptance gates, including the one make run runs, need a validated release; use make run-fast here.")


def describe_unavailable(requirements: Requirements, absent: Sequence[Package]) -> str:
    lines = [f"SeedDesk has not been validated on this release ({requirements.profile_id}) yet, "
             "and this machine's package sources do not offer everything it needs:"]
    for package in absent:
        if package.gap is not None:
            lines.append(f"  {package.need_id}: {package.gap}")
            continue
        names = " or ".join((package.name, *package.alternatives))
        minimum = f" (>= {package.minimum_version})" if package.minimum_version else ""
        lines.append(f"  {package.need_id}: {names}{minimum}, for {package.purpose}")
    lines.append(BACKENDS[requirements.backend].repository_refresh_advice())
    lines.append(f"If they are still missing, this release needs its own package names in {REQUIREMENTS_FILE}; "
                 "see docs/agents/reference/HOST_DISTRIBUTIONS.md.")
    return "\n".join(lines)



def rust_toolchain_problem(root: Path) -> str | None:
    """Why this account's rustup cannot run the Rust release the checkout at
    `root` pins, or None. rustup keeps toolchains per account, so this must
    run as the account that builds."""

    try:
        selector = rust_toolchain.select()
    except rust_toolchain.SelectorAbsent:
        return None  # rustup itself is a package, reported with the others.
    except rust_toolchain.SelectorUnavailable as error:
        return str(error)
    try:
        release = rust_toolchain.checkout_toolchain(root)
    except rust_toolchain.PinError as error:
        return str(error)
    try:
        completed = subprocess.run(
            selector.command("run", release, "rustc", "--version"), capture_output=True, text=True,
            timeout=PROBE_TIMEOUT_SECONDS, check=False, cwd="/",
            env={**os.environ, "RUSTUP_AUTO_INSTALL": "0"},
        )
    except (OSError, subprocess.TimeoutExpired) as error:
        return f"rustup could not be asked for Rust {release}: {error}"
    if completed.returncode != 0:
        return f"this account has not installed Rust {release}, the release SeedDesk pins"
    return None


def describe(missing_packages: Sequence[Package], toolchain: str | None, tier: str,
             backend: str = "dpkg") -> str:
    """What a person reads: what is missing and the commands that fix it."""

    lines: list[str] = []
    if missing_packages:
        grouped: dict[str, list[Package]] = {}
        for package in missing_packages:
            grouped.setdefault(package.name, []).append(package)
        lines.append(f"This machine is missing {len(grouped)} package(s) SeedDesk needs:")
        for name, packages in grouped.items():
            minimum = next((p.minimum_version for p in packages if p.minimum_version), None)
            reasons = dict.fromkeys(p.gap or p.purpose for p in packages)
            lines.append(f"  {name}" + (f" (>= {minimum})" if minimum else "") + ": " + "; ".join(reasons))
    if toolchain is not None:
        lines.append(f"Rust: {toolchain}.")
    lines.append("")
    lines.extend(BACKENDS[backend].installation_instructions(tier))
    if missing_packages:
        names = [package.name for package in missing_packages if package.gap is None]
        if names:
            lines.append(f"  {BACKENDS[backend].install_command(names)}")
    if toolchain is not None or any(package.name == "rustup" for package in missing_packages):
        lines.append("  ./scripts/cargo.sh install-toolchain    (as yourself, not with sudo)")
    return "\n".join(lines)


def check(root: Path, tier: str, *, toolchain: bool = True, os_release: Path = OS_RELEASE,
          release_notice_later: bool = False) -> int:
    requirements = load(root, os_release=os_release)
    if not requirements.validated:
        unoffered = release_availability(requirements, tiers_for(tier))
        if unoffered:
            print(describe_unavailable(requirements, unoffered), file=sys.stderr)
            return HOST_UNAVAILABLE_STATUS
        # A launch's controller preflight prints the same notice; say it once.
        if not release_notice_later:
            print(release_notice(requirements), file=sys.stderr)
    absent = probe_missing(requirements, tiers_for(tier))
    problem = rust_toolchain_problem(root) if toolchain else None
    if not absent and problem is None:
        return 0
    # This refusal ends the launch before its preflight could say it.
    if not requirements.validated and release_notice_later:
        print(release_notice(requirements), file=sys.stderr)
    print(describe(absent, problem, tier, requirements.backend), file=sys.stderr)
    return MISSING_STATUS



def main(argv: Sequence[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--root", type=Path, default=Path(__file__).resolve().parents[2])
    parser.add_argument("--os-release", type=Path, default=OS_RELEASE, help="host identity file (for diagnostics and fixtures)")
    commands = parser.add_subparsers(dest="command", required=True)
    check_parser = commands.add_parser("check", help="say what is missing and how to install it")
    check_parser.add_argument("--tier", choices=TIERS, required=True)
    check_parser.add_argument("--no-toolchain", action="store_true",
                              help="leave out the Rust toolchain, for a caller that is not the building account")
    check_parser.add_argument("--defer-release-notice", action="store_true",
                              help="omit the unvalidated-release notice, for a launch whose controller preflight prints it")
    arguments = parser.parse_args(argv)
    try:
        return check(arguments.root, arguments.tier, toolchain=not arguments.no_toolchain, os_release=arguments.os_release,
                     release_notice_later=arguments.defer_release_notice)
    except RequirementsError as error:
        print(f"Could not check this machine's packages: {error}", file=sys.stderr)
        return 1


if __name__ == "__main__":
    raise SystemExit(main())
