"""
Prefer host's exact builds (pinned by rpmdb header digest) so guest matches host libraries; fall
back to updates (pinned by package digest, fetched from updates or Koji's signed copy since updates
keeps no dated snapshots) then release.
Conservative pre-closure only; dnf still validates the final transaction.
"""

from __future__ import annotations

from dataclasses import dataclass
import functools
from functools import cached_property
import hashlib
import json
from pathlib import Path
import stat
import subprocess
from typing import Callable, Iterable

from host_pressure import dilated, timeout_report

from . import rpm
from .repodata import ReleaseIndex

RPMDB = Path("/usr/lib/sysimage/rpm")
FEDORA_VENDOR = "Fedora Project"
# Installed kernels keep several versions; the guest keeps its image kernel.
INSTALL_ONLY = "installonlypkg(kernel)"
MAX_QUERY_BYTES = 512 * 1024 * 1024
FIELD = "\t"
QUERY_FORMAT = (
    "@\t%{NAME}\t%{EPOCHNUM}\t%{VERSION}\t%{RELEASE}\t%{ARCH}\t%{SOURCERPM}\t%{VENDOR}\t%{SHA256HEADER}\n"
    "[R\t%{REQUIRENAME}\t%{REQUIREFLAGS}\t%{REQUIREVERSION}\n]"
    "[P\t%{PROVIDENAME}\t%{PROVIDEFLAGS}\t%{PROVIDEVERSION}\n]"
    "[C\t%{CONFLICTNAME}\t%{CONFLICTFLAGS}\t%{CONFLICTVERSION}\n]"
    "[O\t%{OBSOLETENAME}\t%{OBSOLETEFLAGS}\t%{OBSOLETEVERSION}\n]"
    "[F\t%{FILENAMES}\n]"
)


class ResolutionError(rpm.PackageError):
    """No compatible exact guest can be planned for the captured host inputs."""


def digest(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


def canonical(value: object) -> bytes:
    return json.dumps(value, sort_keys=True, separators=(",", ":"), ensure_ascii=True).encode()


# Rich dependencies (rpm's boolean dependencies): a nested tuple tree.
RICH_OPERATORS = ("and", "or", "if", "else", "with", "without", "unless")
SENSES = {"<": rpm.SENSE_LESS, "<=": rpm.SENSE_LESS | rpm.SENSE_EQUAL, "=": rpm.SENSE_EQUAL,
          ">=": rpm.SENSE_GREATER | rpm.SENSE_EQUAL, ">": rpm.SENSE_GREATER}


def rich_tokens(text: str) -> list[str]:
    """Split a boolean dependency; names keep balanced parentheses, as in `foo(x86-64)`."""
    tokens, position = [], 0
    while position < len(text):
        character = text[position]
        if character.isspace():
            position += 1
        elif character in "()":
            tokens.append(character)
            position += 1
        else:
            end, depth = position, 0
            while end < len(text) and not (depth == 0 and (text[end].isspace() or text[end] == ")")):
                depth += {"(": 1, ")": -1}.get(text[end], 0)
                end += 1
            tokens.append(text[position:end])
            position = end
    return tokens


def parse_rich(text: str):
    tokens = rich_tokens(text)
    position = 0

    def take() -> str:
        nonlocal position
        if position >= len(tokens):
            raise ResolutionError(f"unsupported rich dependency {text!r}")
        position += 1
        return tokens[position - 1]

    def term():
        if tokens[position:position + 1] == ["("]:
            return expression()
        name = take()
        if name in RICH_OPERATORS or name == ")":
            raise ResolutionError(f"unsupported rich dependency {text!r}")
        if tokens[position:position + 1] and tokens[position] in SENSES:
            operator = take()
            return rpm.Dependency(name, SENSES[operator], take())
        return rpm.Dependency(name)

    def expression():
        if take() != "(":
            raise ResolutionError(f"unsupported rich dependency {text!r}")
        first = term()
        if tokens[position:position + 1] == [")"]:
            take()
            return first
        operator = take()
        if operator in ("if", "unless"):
            condition = term()
            otherwise = None
            if tokens[position:position + 1] == ["else"]:
                take()
                otherwise = term()
            if take() != ")":
                raise ResolutionError(f"unsupported rich dependency {text!r}")
            return (operator, first, condition, otherwise)
        if operator not in ("and", "or", "with", "without"):
            raise ResolutionError(f"unsupported rich dependency {text!r}")
        parts = [first, term()]
        while tokens[position:position + 1] == [operator]:
            take()
            parts.append(term())
        if take() != ")" or (operator == "without" and len(parts) != 2):
            raise ResolutionError(f"unsupported rich dependency {text!r}")
        return (operator, *parts)

    result = expression()
    if position != len(tokens):
        raise ResolutionError(f"unsupported rich dependency {text!r}")
    return result


def rich_atoms(expression) -> list[rpm.Dependency]:
    if isinstance(expression, rpm.Dependency):
        return [expression]
    return [atom for part in expression[1:] if part is not None for atom in rich_atoms(part)]


def rich_satisfied(expression, satisfied: Callable[[rpm.Dependency], bool]) -> bool:
    if isinstance(expression, rpm.Dependency):
        return satisfied(expression)
    operator, parts = expression[0], expression[1:]
    if operator in ("and", "with"):
        return all(rich_satisfied(part, satisfied) for part in parts)
    if operator == "or":
        return any(rich_satisfied(part, satisfied) for part in parts)
    if operator == "without":
        return rich_satisfied(parts[0], satisfied) and not rich_satisfied(parts[1], satisfied)
    first, condition, otherwise = parts
    holds = rich_satisfied(condition, satisfied)
    if operator == "unless":
        holds = not holds
    if holds:
        return rich_satisfied(first, satisfied)
    return otherwise is None or rich_satisfied(otherwise, satisfied)


def rich_needs(expression, satisfied, providable) -> list[rpm.Dependency]:
    if rich_satisfied(expression, satisfied):
        return []
    if isinstance(expression, rpm.Dependency):
        return [expression]
    operator, parts = expression[0], expression[1:]
    if operator in ("and", "with"):
        return [atom for part in parts for atom in rich_needs(part, satisfied, providable)]
    if operator == "or":
        for part in parts:
            needs = rich_needs(part, satisfied, providable)
            if all(providable(atom) for atom in needs):
                return needs
        raise ResolutionError("no alternative of a rich dependency has a compatible provider")
    if operator == "without":
        return rich_needs(parts[0], satisfied, providable)
    first, condition, otherwise = parts
    holds = rich_satisfied(condition, satisfied)
    if operator == "unless":
        holds = not holds
    if holds:
        return rich_needs(first, satisfied, providable)
    return [] if otherwise is None else rich_needs(otherwise, satisfied, providable)


@dataclass(frozen=True)
class HostPackage:
    metadata: rpm.PackageMetadata
    header_sha256: str

    def __post_init__(self) -> None:
        rpm.check_sha256(self.header_sha256)

    def identity(self) -> dict:
        value = self.metadata
        return {"name": value.name, "evr": str(value.evr), "arch": value.arch, "header_sha256": self.header_sha256}


@dataclass(frozen=True)
class InstalledDatabase:
    """The host's installed guest-architecture packages, from protected rpmdb."""
    packages: tuple[HostPackage, ...]
    # Owners of required paths outside createrepo's primary file subset.
    file_owners: tuple[tuple[str, tuple[str, ...]], ...] = ()

    @cached_property
    def _by_name(self) -> dict[str, tuple[HostPackage, ...]]:
        result: dict[str, list[HostPackage]] = {}
        for value in self.packages:
            result.setdefault(value.metadata.name, []).append(value)
        return {name: tuple(values) for name, values in result.items()}

    @cached_property
    def _by_provide(self) -> dict[str, tuple[HostPackage, ...]]:
        result: dict[str, list[HostPackage]] = {}
        for value in self.packages:
            for name in dict.fromkeys((*(item.name for item in value.metadata.self_provides()), *value.metadata.files)):
                result.setdefault(name, []).append(value)
        for path, names in self.file_owners:
            for name in names:
                result.setdefault(path, []).extend(self._by_name.get(name, ()))
        # Deduplicate by identity: hashing whole metadata trees is costly.
        return {name: tuple({id(value): value for value in values}.values()) for name, values in result.items()}

    def versions(self, name: str) -> tuple[HostPackage, ...]:
        return self._by_name.get(name, ())

    def unique(self, name: str) -> HostPackage | None:
        values = self.versions(name)
        return values[0] if len(values) == 1 else None

    def providers(self, dependency: rpm.Dependency) -> tuple[HostPackage, ...]:
        values = self._by_provide.get(dependency.name, ())
        if dependency.name.startswith("/"):
            return values
        return tuple(value for value in values if value.metadata.provides_dependency(dependency))


def parse_installed(text: str) -> InstalledDatabase:
    records: list[dict] = []
    for line in text.split("\n"):
        if not line:
            continue
        fields = line.split(FIELD)
        if fields[0] == "@":
            if len(fields) != 9:
                raise ResolutionError("the installed rpm database returned a malformed package line")
            records.append({"fields": fields[1:], "R": [], "P": [], "C": [], "O": [], "F": []})
        elif fields[0] in ("R", "P", "C", "O") and records and len(fields) == 4:
            if not fields[2].isdecimal():
                raise ResolutionError("the installed rpm database returned malformed dependency flags")
            records[-1][fields[0]].append((fields[1], int(fields[2]), fields[3]))
        elif fields[0] == "F" and records and len(fields) == 2:
            records[-1]["F"].append(fields[1])
        else:
            raise ResolutionError("the installed rpm database returned an unexpected line")
    required_paths = {name for record in records for name, _, _ in record["R"] if name.startswith("/")}
    packages, owners = [], {}
    for record in records:
        name, epoch, version, release, arch, sourcerpm, vendor, header = record["fields"]
        if name == "gpg-pubkey" or arch not in rpm.ARCHITECTURES:
            continue
        if not epoch.isdecimal() or header == "(none)":
            raise ResolutionError(f"installed package {name} has no epoch or header digest")

        def relations(kind):
            return tuple(rpm.Dependency(value, flags, text) for value, flags, text in record[kind]
                         if not flags & rpm.SENSE_RPMLIB and not value.startswith("rpmlib("))
        files = tuple(sorted({path for path in record["F"] if rpm.primary_file(path)}))
        for path in record["F"]:
            if path in required_paths:
                owners.setdefault(path, set()).add(name)
        metadata = rpm.PackageMetadata(
            name, rpm.Evr(int(epoch), version, release), arch, "" if sourcerpm == "(none)" else sourcerpm,
            "" if vendor == "(none)" else vendor, relations("P"), relations("R"), relations("C"), relations("O"), files)
        packages.append(HostPackage(metadata, header))
    packages.sort(key=lambda value: (value.metadata.name, value.metadata.arch, str(value.metadata.evr)))
    return InstalledDatabase(tuple(packages), tuple(sorted((path, tuple(sorted(names))) for path, names in owners.items())))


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


def read_installed(root: Path = RPMDB, *, run: Callable = subprocess.run,
                   require_root_owner: bool = True) -> InstalledDatabase:
    """Query the protected host rpmdb; never package timestamps or the network."""
    if require_root_owner:
        overflow, uid_map = _root_owner_context()
        for parent in (root, *root.parents):
            # `/` itself is not judged: a host's is root's, while an unprivileged sandbox's is its own empty
            # root owned by the invoking user. Every component below `/` must be immutable root-owned.
            if parent == Path("/"):
                continue
            info = parent.lstat()
            if (not stat.S_ISDIR(info.st_mode)
                    or not _immutable_root_owner(info.st_uid, overflow, uid_map)
                    or info.st_mode & 0o022):
                raise ResolutionError("the installed rpm database has an untrusted parent")
        for entry in root.iterdir():
            info = entry.lstat()
            if not _immutable_root_owner(info.st_uid, overflow, uid_map) or info.st_mode & 0o022:
                raise ResolutionError("the installed rpm database has an untrusted entry")
    try:
        result = run(["/usr/bin/rpm", "--dbpath", str(root), "-qa", "--queryformat", QUERY_FORMAT],
                     capture_output=True, check=False, timeout=dilated(300), cwd="/",
                     env={"PATH": "/usr/bin:/bin", "LC_ALL": "C"})
    except subprocess.TimeoutExpired as error:
        # Resolution runs outside any operation and rpm has no other end: a stall budget, named when spent.
        raise ResolutionError("the installed rpm database could not be queried: "
                              + timeout_report("rpm -qa", 300, dilated(300))) from error
    except OSError as error:
        raise ResolutionError("the installed rpm database could not be queried") from error
    if result.returncode != 0 or result.stderr or len(result.stdout) > MAX_QUERY_BYTES:
        raise ResolutionError("the installed rpm database query failed")
    try:
        return parse_installed(result.stdout.decode("utf-8"))
    except UnicodeError as error:
        raise ResolutionError("the installed rpm database returned non-UTF-8 metadata") from error


def capture_manifest(roots: Iterable[str], installed: InstalledDatabase) -> tuple[HostPackage, ...]:
    """Declared providers and every installed provider of their requirements,
    except one of mutually exclusive alternatives."""
    pending = sorted(set(roots))
    if not pending:
        raise ResolutionError("no native-library providers were declared")
    selected: dict[str, HostPackage] = {}
    while pending:
        name = pending.pop(0)
        if name in selected:
            continue
        versions = installed.versions(name)
        if not versions:
            raise ResolutionError(f"declared library provider {name} is not installed")
        if len(versions) != 1:
            raise ResolutionError(f"installed package {name} has several versions; no exact guest version exists")
        selected[name] = versions[0]
        for dependency in versions[0].metadata.requires:
            atoms = rich_atoms(parse_rich(dependency.name)) if dependency.rich else [dependency]
            found = False
            for atom in atoms:
                providers = installed.providers(atom)
                found = found or bool(providers)
                # Skip providers conflicting with what they provide (e.g., Fedora variant
                # identities): they are mutually exclusive host choices, so the guest keeps its own.
                pending.extend(value.metadata.name for value in providers
                               if not any(conflict.name == atom.name for conflict in value.metadata.conflicts))
            if not found and not dependency.rich:
                raise ResolutionError(f"installed dependency {dependency} of {name} has no installed provider")
    return tuple(selected[name] for name in sorted(selected))


@dataclass(frozen=True)
class KeyPin:
    """The one OpenPGP key every guest package must be signed with."""
    fingerprint: str
    sha256: str

    @property
    def short_id(self) -> str:
        return self.fingerprint[-8:].lower()


@dataclass(frozen=True)
class Candidate:
    """One guest package: its metadata and every pin that authenticates it."""
    metadata: rpm.PackageMetadata
    header_sha256: str | None = None
    sha256: str | None = None
    size: int | None = None
    location: str | None = None
    # The repository tree `location` is relative to.
    tree: str = "release"

    def __post_init__(self) -> None:
        if self.header_sha256 is None and self.sha256 is None:
            raise ResolutionError(f"guest package {self.metadata.name} has no authenticated pin")
        if self.tree not in ("release", "updates"):
            raise ResolutionError(f"guest package {self.metadata.name} names an unknown repository")

    @property
    def host(self) -> bool:
        return self.header_sha256 is not None

    def identity(self) -> dict:
        value = {"nevra": self.metadata.nevra, "header_sha256": self.header_sha256,
                 "sha256": self.sha256, "size": self.size, "location": self.location}
        if self.tree != "release":
            value["tree"] = self.tree
        return value


@dataclass(frozen=True)
class Origins:
    release: str
    # Where Fedora keeps each tree's files once it empties the tree after the
    # release's end of life; tried right after the tree itself.
    release_archive: str
    updates: str
    updates_archive: str
    koji: str
    # Fedora builds OpenH264 but only Cisco distributes it; Koji refuses the
    # download, and Fedora's codecs tree redirects to Cisco's copy, which
    # carries the same Fedora header signature.
    codecs: str

    def urls(self, candidate: Candidate, key: KeyPin) -> tuple[str, ...]:
        value = candidate.metadata
        urls = []
        if candidate.location is not None:
            trees = (self.updates, self.updates_archive) if candidate.tree == 'updates' \
                else (self.release, self.release_archive)
            urls.extend(f"{tree}/{candidate.location}" for tree in trees)
        if candidate.host:
            urls.extend(f"{tree}/Packages/{value.name[0].lower()}/{value.filename}"
                        for tree in (self.updates, self.updates_archive))
        source, version, release = value.source()
        urls.append(f"{self.koji}/{source}/{version}/{release}/data/signed/{key.short_id}/{value.arch}/{value.filename}")
        if candidate.host:
            urls.append(f"{self.codecs}/Packages/{value.name[0].lower()}/{value.filename}")
        return tuple(dict.fromkeys(urls))


@dataclass(frozen=True)
class Resolution:
    host: tuple[HostPackage, ...]
    packages: tuple[Candidate, ...]
    # Every guest package's name and exact NEVRA once the transaction ran,
    # including the base image's packages that keep their image builds.
    final: tuple[tuple[str, str], ...]
    release_index_sha256: str
    key: KeyPin
    recipe_identity_bytes: bytes
    # Base image packages the transaction swaps out for an exclusive
    # alternative the plan installs.
    removed: tuple[str, ...] = ()
    # Further top-level image identity, such as the native printing
    # producer the image provisions, as canonical JSON of an object.
    image_additions_bytes: bytes = b"{}"

    def identity_document(self) -> dict:
        document = {"schema": 1, "resolver": "exact-host-with-release-closure-v1",
                    "host_libraries": [value.identity() for value in self.host],
                    "packages": [value.identity() for value in self.packages],
                    "final": [list(value) for value in self.final],
                    "release_index_sha256": self.release_index_sha256,
                    "key": {"fingerprint": self.key.fingerprint, "sha256": self.key.sha256},
                    "recipe": json.loads(self.recipe_identity_bytes)}
        if self.removed:
            document["removed"] = list(self.removed)
        return document

    def image_identity_document(self) -> dict:
        document = self.identity_document()
        additions = json.loads(self.image_additions_bytes)
        if set(additions) & set(document):
            raise ResolutionError("image identity additions would replace the package plan")
        return {**document, **additions}

    @property
    def vm_image(self) -> str:
        return digest(canonical(self.image_identity_document()))

    def expected(self) -> dict[str, str]:
        return dict(self.final)

    def header_pins(self) -> dict[str, str]:
        return {value.metadata.name: value.header_sha256 for value in self.packages if value.header_sha256}

    def require_same_host(self, manifest: Iterable[HostPackage]) -> None:
        if self.host != tuple(sorted(manifest, key=lambda value: value.metadata.name)):
            raise ResolutionError("host library packages changed after guest planning; resolve a new image")


class Universe:
    """The packages a guest may receive, preferring the host's exact builds."""

    def __init__(self, installed: InstalledDatabase, release: ReleaseIndex,
                 updates: ReleaseIndex | None = None) -> None:
        self.installed, self.release, self.updates = installed, release, updates
        self._candidates: dict[str, Candidate | None] = {}

    def host_eligible(self, name: str) -> HostPackage | None:
        value = self.installed.unique(name)
        if value is None or value.metadata.vendor != FEDORA_VENDOR:
            return None
        if any(provided.name == INSTALL_ONLY for provided in value.metadata.provides):
            return None
        return value

    def candidate(self, name: str) -> Candidate | None:
        if name in self._candidates:
            return self._candidates[name]
        result = None
        host = self.host_eligible(name)
        if host is not None:
            value = host.metadata
            record = self.release.exact(value.name, value.evr, value.arch)
            result = Candidate(value, host.header_sha256, *((record.sha256, record.size, record.location)
                                                             if record is not None else (None, None, None)))
        else:
            record = self._updated(name)
            tree = "updates"
            if record is None:
                records = self.release.named(name)
                if len(records) > 1:
                    records = tuple(value for value in records if value.metadata.arch == "x86_64")
                if len(records) > 1:
                    raise ResolutionError(f"the release repository offers {name} ambiguously")
                record, tree = (records[0] if records else None), "release"
            if record is not None:
                result = Candidate(record.metadata, None, record.sha256, record.size, record.location, tree)
        self._candidates[name] = result
        return result

    def _updated(self, name: str):
        """Updates repo's newest build of a package the host lacks; install-only builds (kernel and
        modules) never replace the image's boot kernel.
        """
        if self.updates is None:
            return None
        records = [value for value in self.updates.named(name)
                   if not any(provided.name.startswith("installonlypkg(") for provided in value.metadata.provides)]
        if len({value.metadata.arch for value in records}) > 1:
            records = [value for value in records if value.metadata.arch == "x86_64"]
        if not records:
            return None
        newest = max(records, key=functools.cmp_to_key(lambda a, b: rpm.compare_evr(a.metadata.evr, b.metadata.evr)))
        if sum(rpm.compare_evr(value.metadata.evr, newest.metadata.evr) == 0 for value in records) > 1:
            raise ResolutionError(f"the updates repository offers {name} {newest.metadata.evr} ambiguously")
        return newest

    def provider_names(self, dependency: rpm.Dependency) -> list[str]:
        # Every package provides its own name, listed or not.
        names = {value.metadata.name for value in self.installed.providers(dependency)}
        if not dependency.name.startswith("/"):
            names.add(dependency.name)
        names.update(value.metadata.name for value in self.release.providing(dependency.name))
        if self.updates is not None:
            names.update(value.metadata.name for value in self.updates.providing(dependency.name))
        return sorted(names)


def source_name(sourcerpm: str) -> str:
    return sourcerpm[:-len(".src.rpm")].rsplit("-", 2)[0] if sourcerpm.endswith(".src.rpm") else ""


def resolve(*, installed: InstalledDatabase, host: Iterable[HostPackage], release: ReleaseIndex,
            release_index_sha256: str, bootstrap: Iterable[tuple[str, str, str]], guest_packages: Iterable[str],
            key: KeyPin, recipe_identity: dict, updates: ReleaseIndex | None = None,
            exact_sources: dict[str, str] | None = None, image_additions: dict | None = None) -> Resolution:
    """Resolve exact host builds with release fallback; `exact_sources` pins source packages so all
    guest binaries come from one exact SRPM and newer builds refuse rather than replace it.
    """
    host = tuple(sorted(host, key=lambda value: value.metadata.name))
    closure = {value.metadata.name: value for value in host}
    if not host or len(closure) != len(host):
        raise ResolutionError("the host library manifest is empty or duplicated")
    universe = Universe(installed, release, updates)
    image: dict[str, rpm.PackageMetadata] = {}
    for name, evr, arch in sorted(set(bootstrap)):
        if name in image:
            raise ResolutionError(f"the base image manifest lists {name} twice")
        record = release.exact(name, rpm.Evr.parse(evr), arch)
        if record is None:
            raise ResolutionError(f"base image package {name} {evr} is absent from the pinned release index")
        image[name] = record.metadata
    selected: dict[str, Candidate] = {}
    index: dict[str, set[str]] = {}

    def present(name: str) -> rpm.PackageMetadata | None:
        return selected[name].metadata if name in selected else image.get(name)

    def add_index(metadata: rpm.PackageMetadata, sign: int) -> None:
        for key_name in (*(value.name for value in metadata.self_provides()), *metadata.files):
            owners = index.setdefault(key_name, set())
            (owners.add if sign > 0 else owners.discard)(metadata.name)

    for metadata in image.values():
        add_index(metadata, 1)

    def satisfied(dependency: rpm.Dependency) -> bool:
        # Only createrepo's primary file subset is indexed, as in dnf's own
        # default metadata; dnf validates any other path in the transaction.
        if dependency.name.startswith("/") and not rpm.primary_file(dependency.name):
            return True
        return any(present(name) is not None and present(name).provides_dependency(dependency)
                   for name in index.get(dependency.name, ()))

    def provider(dependency: rpm.Dependency, owner: str) -> str:
        choices = []
        for name in universe.provider_names(dependency):
            candidate = universe.candidate(name)
            if candidate is not None and candidate.metadata.provides_dependency(dependency):
                choices.append(candidate)
        # Prefer recipe-requested alternatives, then the base image's choice (e.g., Cloud's
        # fedora-release-identity-cloud over Workstation's), then the host's; otherwise stay
        # ambiguous.
        requested_choices = [value for value in choices if value.metadata.name in requested]
        imaged = [value for value in choices if value.metadata.name in image]
        hosted = [value for value in choices if value.host]
        choices = requested_choices or imaged or hosted or choices
        if len(choices) != 1:
            raise ResolutionError(f"guest dependency {dependency} of {owner} has no unique compatible provider"
                                  + (": " + ", ".join(value.metadata.name for value in choices) if choices else ""))
        return choices[0].metadata.name

    def providable(dependency: rpm.Dependency) -> bool:
        try:
            provider(dependency, "an alternative")
            return True
        except ResolutionError:
            return False

    requested = set(closure) | set(guest_packages)
    removed: set[str] = set()
    pending = sorted(requested)
    for name, metadata in image.items():
        candidate = universe.candidate(name)
        if candidate is not None and rpm.compare_evr(candidate.metadata.evr, metadata.evr) > 0:
            pending.append(name)

    def select(name: str) -> None:
        candidate = universe.candidate(name)
        if candidate is None:
            raise ResolutionError(f"required guest package {name} has no authenticated record")
        if name in closure:
            exact = closure[name].metadata
            if candidate.header_sha256 != closure[name].header_sha256:
                raise ResolutionError(f"exact host package {name} {exact.evr} cannot be served from Fedora")
        if name in image:
            order = rpm.compare_evr(candidate.metadata.evr, image[name].evr)
            if order < 0 and name in closure:
                raise ResolutionError(f"guest package {name} {candidate.metadata.evr} would downgrade "
                                      f"base image {image[name].evr}")
            if order <= 0:
                return
            add_index(image[name], -1)
        selected[name] = candidate
        add_index(candidate.metadata, 1)

    while True:
        while pending:
            name = pending.pop(0)
            if name in selected:
                continue
            select(name)
        changed = False
        for name in sorted({*image, *selected}):
            metadata = present(name)
            for dependency in metadata.requires:
                try:
                    if dependency.rich:
                        needs = rich_needs(parse_rich(dependency.name), satisfied, providable)
                    else:
                        needs = [] if satisfied(dependency) else [dependency]
                except ResolutionError as error:
                    raise ResolutionError(f"guest dependency {dependency.name} of {name}: {error}") from error
                for need in needs:
                    choice = provider(need, name)
                    # The chosen candidate provides the need, so a present
                    # package of that name is a different, unusable build.
                    if choice in selected or (choice in image and rpm.compare_evr(
                            universe.candidate(choice).metadata.evr, image[choice].evr) <= 0):
                        raise ResolutionError(f"guest dependency {need} of {name} is unsatisfied by {choice}")
                    pending.append(choice)
                    changed = True
        # Exclusive alternatives (e.g., host's libcurl-minimal vs Cloud's libcurl) swap out the
        # image package for the needed selected build; plan-requested packages are never swapped
        # out.
        def exclusive(first: rpm.PackageMetadata, second: rpm.PackageMetadata) -> bool:
            return any(second.provides_dependency(conflict)
                       and any(provided.name == conflict.name for provided in first.self_provides())
                       for conflict in first.conflicts)

        for name in sorted(set(image) - requested):
            metadata = present(name)
            if any(other != name and (exclusive(metadata, selected[other].metadata)
                                      or exclusive(selected[other].metadata, metadata))
                   for other in sorted(set(selected) - {name})):
                add_index(metadata, -1)
                image.pop(name)
                selected.pop(name, None)
                removed.add(name)
                changed = True
        if not changed and not pending:
            break
    final = {name: present(name) for name in sorted({*image, *selected})}
    for name, metadata in final.items():
        exact = (exact_sources or {}).get(source_name(metadata.sourcerpm))
        if exact is not None and metadata.sourcerpm != exact:
            raise ResolutionError(f"guest package {name} {metadata.evr} is built from {metadata.sourcerpm}, "
                                  f"not {exact}, which the guest rebuilds; review that source before using it")
    for name, metadata in final.items():
        for conflict in metadata.conflicts:
            for other in sorted(index.get(conflict.name, ())):
                if other != name and final[other].provides_dependency(conflict):
                    raise ResolutionError(f"guest package {name} conflicts with {other} ({conflict})")
    for name in selected:
        for obsolete in final[name].obsoletes:
            other = final.get(obsolete.name)
            if (other is not None and obsolete.name != name
                    and rpm.overlaps(obsolete, rpm.Dependency(other.name, rpm.SENSE_EQUAL, str(other.evr)))):
                raise ResolutionError(f"guest package {name} would replace {obsolete.name}")
    return Resolution(host, tuple(selected[name] for name in sorted(selected)),
                      tuple((name, metadata.nevra) for name, metadata in final.items()),
                      release_index_sha256, key, canonical(recipe_identity), tuple(sorted(removed)),
                      canonical(image_additions or {}))
