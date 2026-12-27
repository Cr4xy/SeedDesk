"""Resolve a frozen, dependency-complete Arch guest before compiling anything.

Exact host versions come from digest-pinned databases (including a trusted
host sync database frozen at planning). The Archive's package tree serves
those exact immutable names. A single dated snapshot supplies packages the
host lacks. This is deliberately not a substitute implementation of ALPM's
transaction solver: ambiguous providers, conflicts and unsatisfied constraints
refuse the plan; pacman must still validate the complete guest transaction.
"""

from __future__ import annotations

from dataclasses import asdict, dataclass
import gzip
import io
import json
import os
from pathlib import Path
import re
import stat
import subprocess
import tarfile
from typing import Callable, Iterable

from diagnostic_inputs import filesystem_type
from host_pressure import dilated, timeout_report

from .recipe_data import NATIVE_LIBRARY_NEEDS
from .store import (DatabasePin, KeyringPin, MAX_DESC_BYTES, MAX_RECORDS, NAME,
                    PackageRecord, RepositoryDatabase, Resource, StoreError,
                    VERSION, archive_urls, canonical, check_date, digest,
                    authenticate_database, MAX_DATABASE_BYTES, parse_sections, scalar)

RELATION = re.compile(r"([A-Za-z0-9@_+][A-Za-z0-9@_.+\-]*)(?:(>=|<=|=|>|<)(.+))?")
SONAME = re.compile(r"[A-Za-z0-9_]+:[A-Za-z0-9_.+\-]+\.so(?:\.[A-Za-z0-9_.+\-]+)?")


class ResolutionError(StoreError):
    """No compatible exact guest can be planned for the captured host inputs."""


def pacman_compare(left: str, right: str, *, run: Callable = subprocess.run) -> int:
    """Use libalpm's public vercmp tool, including epoch and pkgrel semantics."""
    if any(VERSION.fullmatch(value) is None for value in (left, right)):
        raise ResolutionError("invalid pacman version to compare")
    try:
        result = run(["/usr/bin/vercmp", left, right], capture_output=True, text=True,
                     check=False, timeout=dilated(10), env={"PATH": "/usr/bin:/bin", "LC_ALL": "C"})
    except subprocess.TimeoutExpired as error:
        # Resolution runs outside any operation and vercmp has no other end: a stall budget, named when spent.
        raise ResolutionError("pacman's version comparator is unavailable: "
                              + timeout_report("vercmp", 10, dilated(10))) from error
    except OSError as error:
        raise ResolutionError("pacman's version comparator is unavailable") from error
    if result.returncode != 0 or re.fullmatch(r"-?[0-9]+", result.stdout.strip()) is None:
        raise ResolutionError("pacman's version comparator returned no ordering")
    value = int(result.stdout.strip())
    return (value > 0) - (value < 0)


def relation(value: str) -> tuple[str, str | None, str | None]:
    # ALPM soname v2 is an exact virtual name, with no version comparator.
    if SONAME.fullmatch(value):
        return value, None, None
    match = RELATION.fullmatch(value)
    if match is None or (match[3] is not None and VERSION.fullmatch(match[3]) is None):
        raise ResolutionError(f"unsupported pacman package relation {value!r}")
    return match[1], match[2], match[3]


def satisfies(actual: str | None, operation: str | None, required: str | None,
              compare: Callable[[str, str], int]) -> bool:
    if operation is None:
        return True
    if actual is None:
        return False
    order = compare(actual, required)
    return {"=": order == 0, ">": order > 0, "<": order < 0,
            ">=": order >= 0, "<=": order <= 0}[operation]


@dataclass(frozen=True)
class HostPackage:
    name: str
    version: str
    depends: tuple[str, ...] = ()
    provides: tuple[str, ...] = ()

    def __post_init__(self) -> None:
        if NAME.fullmatch(self.name) is None or VERSION.fullmatch(self.version) is None:
            raise ResolutionError("invalid installed package name or version")
        for value in (*self.depends, *self.provides):
            relation(value)


def provided(package: HostPackage | PackageRecord, dependency: str,
             compare: Callable[[str, str], int]) -> bool:
    name, operation, version = relation(dependency)
    if name == package.name and satisfies(package.version, operation, version, compare):
        return True
    for value in package.provides:
        supplied, _, supplied_version = relation(value)
        if supplied == name and satisfies(supplied_version, operation, version, compare):
            return True
    return False


def provider_names(requirements, needs: Iterable[str] = NATIVE_LIBRARY_NEEDS) -> tuple[str, ...]:
    """Resolve recipe declarations through the distribution layer's one table."""
    needs = tuple(needs)
    if not needs or len(needs) != len(set(needs)):
        raise ResolutionError("library provider needs must be nonempty and unique")
    if requirements.backend != "pacman":
        raise ResolutionError("this guest resolver needs pacman host requirements")
    names = []
    try:
        for need in needs:
            mapped = requirements.names_for_needs((need,))
            if not mapped:
                raise ResolutionError(f"declared library need {need} has no package provider")
            names.extend(mapped)
    except (ValueError, RuntimeError, AttributeError) as error:
        raise ResolutionError("a declared guest library need has no host package mapping") from error
    if not names or any(NAME.fullmatch(name) is None for name in names):
        raise ResolutionError("the declared guest library providers are invalid")
    return tuple(sorted(set(names)))


def _immutable_root_owner(owner: int, overflow: int, uid_map: str | None) -> bool:
    """Apply the root ownership rule inside an unprivileged user namespace."""
    if owner == 0:
        return True
    if owner != overflow or uid_map is None:
        return False
    for row in uid_map.splitlines():
        fields = row.split()
        try:
            inside, count = int(fields[0]), int(fields[2])
        except (IndexError, ValueError):
            continue
        if inside <= overflow < inside + count:
            return False
    return True


def _root_owner_context() -> tuple[int, str | None]:
    try:
        uid_map = Path("/proc/self/uid_map").read_text()
    except OSError:
        uid_map = None
    try:
        overflow = int(Path("/proc/sys/kernel/overflowuid").read_text().strip())
    except (OSError, ValueError):
        overflow = 65534
    return overflow, uid_map


TMPFS_MAGIC = 0x01021994


def _require_trusted_parents(database: Path, context: tuple[int, str | None], detail: str) -> None:
    """Refuse a database directory, or a folder above it, that another account could replace.

    SDScheduler's sandboxes mount the databases below folders they create
    themselves: these belong to the calling user and lie on the sandbox's own
    tmpfs. Only folders above the database may be such folders, and only
    inside a user namespace that leaves the host's root unmapped.
    """
    overflow, uid_map = context
    for parent in (database, *database.parents):
        # `/` is the sandbox's own root, not a host-owned metadata parent.
        if parent == Path("/"):
            continue
        info = parent.lstat()
        if not stat.S_ISDIR(info.st_mode) or info.st_mode & 0o022:
            raise ResolutionError(detail)
        if _immutable_root_owner(info.st_uid, overflow, uid_map):
            continue
        if (parent == database or info.st_uid != os.geteuid()
                or not _immutable_root_owner(overflow, overflow, uid_map)
                or filesystem_type(parent) != TMPFS_MAGIC):
            raise ResolutionError(detail)


def read_installed_database(root: Path, *, require_root_owner: bool = True) -> tuple[HostPackage, ...]:
    """Read pacman's installed runtime metadata, never package timestamps.

The production caller passes /var/lib/pacman/local. Fixture callers can supply
a scratch tree and explicitly replace the root-ownership check. No os-release
probe or build is needed. Planning and pre-use read this again.
"""
    if require_root_owner:
        overflow, uid_map = _root_owner_context()
        _require_trusted_parents(root, (overflow, uid_map), "the installed pacman database has an untrusted parent")
    result = []
    seen = set()
    for directory in sorted(root.iterdir()):
        if directory.name == "ALPM_DB_VERSION":
            continue
        metadata = directory.lstat()
        if (not stat.S_ISDIR(metadata.st_mode)
                or (require_root_owner and (not _immutable_root_owner(metadata.st_uid, overflow, uid_map)
                                            or metadata.st_mode & 0o022))):
            raise ResolutionError("the installed pacman database has an untrusted entry")
        path = directory / "desc"
        metadata = path.lstat()
        if (not stat.S_ISREG(metadata.st_mode) or metadata.st_size > MAX_DESC_BYTES
                or (require_root_owner and (not _immutable_root_owner(metadata.st_uid, overflow, uid_map)
                                            or metadata.st_mode & 0o022))):
            raise ResolutionError("the installed pacman desc is untrusted or excessive")
        fields = parse_sections(path.read_text(encoding="utf-8"))
        package = HostPackage(scalar(fields, "NAME"), scalar(fields, "VERSION"),
                              fields.get("DEPENDS", ()), fields.get("PROVIDES", ()))
        if package.name in seen or len(result) >= MAX_RECORDS:
            raise ResolutionError("duplicate or excessive installed pacman packages")
        seen.add(package.name)
        result.append(package)
    return tuple(sorted(result, key=lambda package: package.name))


def freeze_sync_database(path: Path, repository: str, *, require_root_owner: bool = True) -> RepositoryDatabase:
    """Bind exact package records to trusted local pacman sync metadata.

The caller freezes this once at planning and retains its original bytes. This
does not bless a freshly downloaded unsigned DB: production paths and every
parent must already be root owned and unwritable to other users. Required
package signatures provide independent archive authentication.
"""
    if require_root_owner:
        overflow, uid_map = _root_owner_context()
        _require_trusted_parents(path.parent, (overflow, uid_map), "the pacman sync database has an untrusted parent")
    info = path.lstat()
    if (not stat.S_ISREG(info.st_mode)
            or (require_root_owner and (not _immutable_root_owner(info.st_uid, overflow, uid_map)
                                        or info.st_mode & 0o022))):
        raise ResolutionError("the pacman sync database is untrusted")
    with open(path, "rb") as source:
        data = source.read(MAX_DATABASE_BYTES + 1)
    return authenticate_database(data, DatabasePin(repository, digest(data)))


def capture_manifest(roots: Iterable[str], installed: Iterable[HostPackage], *,
                     compare: Callable[[str, str], int] = pacman_compare) -> tuple[HostPackage, ...]:
    """Only declared providers and their installed runtime dependency closure."""
    packages = tuple(installed)
    available = {package.name: package for package in packages}
    if len(available) != len(packages):
        raise ResolutionError("duplicate installed packages")
    pending = sorted(set(roots))
    if not pending:
        raise ResolutionError("no native-library providers were declared")
    selected = {}
    while pending:
        name = pending.pop(0)
        if name in selected:
            continue
        package = available.get(name)
        if package is None:
            raise ResolutionError(f"declared library provider {name} is not installed")
        selected[name] = package
        for dependency in package.depends:
            dep_name, _, _ = relation(dependency)
            direct = available.get(dep_name)
            choices = ([direct] if direct is not None and provided(direct, dependency, compare) else
                       [candidate for candidate in packages if provided(candidate, dependency, compare)])
            if len(choices) != 1:
                raise ResolutionError(f"installed dependency {dependency} has no unique provider")
            pending.append(choices[0].name)
    return tuple(selected[name] for name in sorted(selected))


@dataclass(frozen=True)
class ResolvedPackage:
    record: PackageRecord
    database: DatabasePin


def repository_bytes(packages: Iterable[ResolvedPackage]) -> bytes:
    """A deterministic, digest-pinned curated repo; package PGPSIGs survive."""
    output = io.BytesIO()
    with tarfile.open(fileobj=output, mode="w", format=tarfile.USTAR_FORMAT) as archive:  # atomic-write: exempt in-memory tar buffer, never a filesystem publication
        for package in sorted(packages, key=lambda value: value.record.name):
            record = package.record
            fields = {"FILENAME": (record.filename,), "NAME": (record.name,),
                      "VERSION": (record.version,), "ARCH": (record.architecture,),
                      "CSIZE": (str(record.size),), "SHA256SUM": (record.sha256,),
                      "DEPENDS": record.depends, "PROVIDES": record.provides, "CONFLICTS": record.conflicts}
            if record.signature:
                fields["PGPSIG"] = (record.signature,)
            fields.update(record.metadata)
            content = "".join(f"%{key}%\n" + "\n".join(values) + "\n\n"
                              for key, values in fields.items() if values).encode()
            # ALPM obtains the version from this entry name, not %VERSION%.
            member = tarfile.TarInfo(f"{record.name}-{record.version}/desc")
            member.mode, member.size, member.mtime = 0o644, len(content), 0
            archive.addfile(member, io.BytesIO(content))
    return gzip.compress(output.getvalue(), mtime=0)


@dataclass(frozen=True)
class Resolution:
    date: str
    host: tuple[HostPackage, ...]
    packages: tuple[ResolvedPackage, ...]
    databases: tuple[DatabasePin, ...]
    keyring: KeyringPin
    recipe_identity_bytes: bytes
    bootstrap: tuple[HostPackage, ...]

    def identity_document(self) -> dict:
        return {"schema": 1, "resolver": "exact-host-with-snapshot-closure-v1", "snapshot": self.date,
                "host_libraries": [asdict(value) for value in self.host],
                "packages": [{"record": value.record.identity(), "database": asdict(value.database)}
                             for value in self.packages],
                "databases": [asdict(value) for value in self.databases], "keyring": asdict(self.keyring),
                "resolved_database_sha256": digest(repository_bytes(self.packages)),
                "bootstrap_packages": [asdict(value) for value in self.bootstrap],
                "recipe": json.loads(self.recipe_identity_bytes)}

    def image_identity_document(self) -> dict:
        # Source DB pins retain provenance in the plan, but unrelated records
        # in a refreshed host sync DB cannot change what this guest receives.
        document = self.identity_document()
        document.pop("databases")
        document.pop("snapshot")
        document["packages"] = [value.record.identity() for value in self.packages]
        return document

    @property
    def vm_image(self) -> str:
        return digest(canonical(self.image_identity_document()))

    def require_same_host(self, manifest: tuple[HostPackage, ...]) -> None:
        if self.host != tuple(sorted(manifest, key=lambda value: value.name)):
            raise ResolutionError("host library packages changed after guest planning; resolve a new image")

    def resources(self, origin: str) -> tuple[Resource, ...]:
        prefix = f"/arch/{self.vm_image}/seeddesk"
        return tuple(Resource(f"{prefix}/{value.record.filename}",
                              archive_urls(value.record, origin, value.database.date, value.database.repository),
                              value.record.sha256, value.record.size, package=value.record)
                     for value in self.packages)

    def database_resource(self) -> Resource:
        data = repository_bytes(self.packages)
        return Resource(f"/arch/{self.vm_image}/seeddesk/seeddesk.db", (), digest(data), len(data))


def resolve(host: Iterable[HostPackage], snapshot: Iterable[RepositoryDatabase], *,
            exact: Iterable[RepositoryDatabase] = (), guest_packages: Iterable[str],
            bootstrap: Iterable[HostPackage], keyring: KeyringPin, recipe_identity: dict,
            compare: Callable[[str, str], int] = pacman_compare) -> Resolution:
    """Exact installed versions, dated fallback, all constraints or a refusal.

Repository ordering is declared input. Package build/install dates are unused.
No clock or automatic newest-date selection can churn an otherwise equal plan.
"""
    host = tuple(sorted(host, key=lambda value: value.name))
    snapshot, exact = tuple(snapshot), tuple(exact)
    bootstrap = tuple(sorted(bootstrap, key=lambda value: value.name))
    if len({value.name for value in bootstrap}) != len(bootstrap):
        raise ResolutionError("the bootstrap package manifest is duplicated")
    if not host or len({value.name for value in host}) != len(host):
        raise ResolutionError("the host library manifest is empty or duplicated")
    dates = {database.pin.date for database in snapshot}
    if len(dates) != 1 or None in dates:
        raise ResolutionError("fallback repositories need one coherent Archive date")
    date = dates.pop()
    check_date(date)
    if len({database.pin.repository for database in snapshot}) != len(snapshot):
        raise ResolutionError("duplicate fallback repositories")
    host_map = {value.name: value for value in host}
    floor = {value.name: value.version for value in bootstrap}
    fallback = {}
    catalog: dict[tuple[str, str], ResolvedPackage] = {}
    for database in (*snapshot, *exact):
        for record in database.records:
            candidate = ResolvedPackage(record, database.pin)
            identifier = (record.name, record.version)
            previous = catalog.get(identifier)
            if previous is not None and previous.record != record:
                raise ResolutionError(f"conflicting authenticated records for {record.name} {record.version}")
            catalog.setdefault(identifier, candidate)
            if database in snapshot:
                fallback.setdefault(record.name, candidate)
    available = dict(fallback)
    for name, installed in host_map.items():
        package = catalog.get((name, installed.version))
        if package is None:
            raise ResolutionError(f"exact host package {name} {installed.version} is absent from the frozen databases")
        # Required sonames come from installed provider metadata, not from a
        # post-build ELF inspection. The guest verifies actual sonames at seal.
        for value in installed.provides:
            if ".so" in relation(value)[0] and not provided(package.record, value, compare):
                raise ResolutionError(f"exact guest package {name} is missing host soname {value}")
        available[name] = package
    selected = _closure(available, sorted(set((*host_map, *guest_packages, *floor))),
                        (set(host_map), set(floor)), floor, compare)
    databases = tuple(dict.fromkeys(database.pin for database in (*snapshot, *exact)))
    return Resolution(date, host, selected, databases, keyring, canonical(recipe_identity), bootstrap)


def resolve_base(snapshot: Iterable[RepositoryDatabase], *, packages: Iterable[str], keyring: KeyringPin,
                 recipe_identity: dict, compare: Callable[[str, str], int] = pacman_compare) -> Resolution:
    """The closure of `packages` in one dated snapshot alone: a base system no host chooses.

The base disk is installed from this closure, so its contents follow from the
pinned databases and names only, and every machine installs the same versions.
A virtual dependency takes the provider `packages` names; any other choice
between providers, a missing record or a conflict refuses, as in `resolve`.
"""
    snapshot = tuple(snapshot)
    packages = tuple(dict.fromkeys(packages))
    if not packages:
        raise ResolutionError("the base system names no packages")
    dates = {database.pin.date for database in snapshot}
    if len(dates) != 1 or None in dates:
        raise ResolutionError("the base system needs one coherent Archive date")
    date = dates.pop()
    check_date(date)
    if len({database.pin.repository for database in snapshot}) != len(snapshot):
        raise ResolutionError("duplicate base repositories")
    available: dict[str, ResolvedPackage] = {}
    for database in snapshot:
        for record in database.records:
            available.setdefault(record.name, ResolvedPackage(record, database.pin))
    selected = _closure(available, sorted(packages), (set(packages),), {}, compare)
    return Resolution(date, (), selected, tuple(database.pin for database in snapshot),
                      keyring, canonical(recipe_identity), ())


def installed_floor(base: Resolution) -> tuple[HostPackage, ...]:
    """What a disk installed from `base` holds: the later transaction's
    bootstrap, which it keeps, never downgrades, and lets settle providers."""
    return tuple(HostPackage(value.record.name, value.record.version, value.record.depends, value.record.provides)
                 for value in base.packages)


def _closure(available: dict[str, ResolvedPackage], pending: list[str], preferred: tuple[set[str], ...],
             floor: dict[str, str], compare: Callable[[str, str], int]) -> tuple[ResolvedPackage, ...]:
    """Every package `pending` needs, choosing among providers by the first
    `preferred` set that names any, refusing ambiguity, downgrades and conflicts."""
    selected: dict[str, ResolvedPackage] = {}
    while pending:
        name = pending.pop(0)
        if name in selected:
            continue
        package = available.get(name)
        if package is None:
            raise ResolutionError(f"required guest package {name} has no authenticated record")
        if name in floor and compare(package.record.version, floor[name]) < 0:
            raise ResolutionError(f"guest package {name} {package.record.version} would downgrade bootstrap {floor[name]}")
        selected[name] = package
        for dependency in package.record.depends:
            dep_name, _, _ = relation(dependency)
            direct = available.get(dep_name)
            if direct is not None:
                choices = [direct] if provided(direct.record, dependency, compare) else []
            else:
                choices = [value for value in available.values() if provided(value.record, dependency, compare)]
                for names in preferred:
                    named = [value for value in choices if value.record.name in names]
                    if named:
                        choices = named
                        break
            if len(choices) != 1:
                raise ResolutionError(f"guest dependency {dependency} has no unique compatible provider")
            pending.append(choices[0].record.name)
    for package in selected.values():
        for conflict in package.record.conflicts:
            if any(other.record.name != package.record.name and provided(other.record, conflict, compare)
                   for other in selected.values()):
                raise ResolutionError(f"guest package {package.record.name} conflicts with {conflict}")
    return tuple(selected[name] for name in sorted(selected))
