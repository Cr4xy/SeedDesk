"""RPM reader (96-byte lead, 8-byte-padded signature header, main header, payload) authenticating
all post-signature bytes via SHA256HEADER, RSAHEADER, and PAYLOADSHA256 without invoking rpm.
"""

from __future__ import annotations

from dataclasses import dataclass
from functools import cached_property
import hashlib
import os
import re
import stat
import struct

LEAD_BYTES = 96
LEAD_MAGIC = b"\xed\xab\xee\xdb"
HEADER_MAGIC = b"\x8e\xad\xe8\x01\x00\x00\x00\x00"
# rpm refuses headers above these bounds (lib/header_internal.h).
MAX_INDEX_ENTRIES = 0xFFFF
MAX_STORE_BYTES = 256 * 1024 * 1024
MAX_SIGNATURE_BYTES = 64 * 1024

NULL, CHAR, INT8, INT16, INT32, INT64, STRING, BIN, STRING_ARRAY, I18NSTRING = range(10)
INTEGERS = {CHAR: (1, "B"), INT8: (1, "B"), INT16: (2, "H"), INT32: (4, "I"), INT64: (8, "Q")}

SIG_RSAHEADER, SIG_SHA256HEADER = 268, 273
NAME, VERSION, RELEASE, EPOCH, SUMMARY, DESCRIPTION = 1000, 1001, 1002, 1003, 1004, 1005
BUILDTIME, SIZE, VENDOR, LICENSE, PACKAGER, GROUP, URL, ARCH = 1006, 1009, 1011, 1014, 1015, 1016, 1020, 1022
FILESIZES, FILEMODES, FILEFLAGS, SOURCERPM = 1028, 1030, 1037, 1044
PROVIDENAME, REQUIREFLAGS, REQUIRENAME, REQUIREVERSION = 1047, 1048, 1049, 1050
CONFLICTFLAGS, CONFLICTNAME, CONFLICTVERSION = 1053, 1054, 1055
BUILDHOST, OBSOLETENAME, PROVIDEFLAGS, PROVIDEVERSION, OBSOLETEFLAGS, OBSOLETEVERSION = 1007, 1090, 1112, 1113, 1114, 1115
DIRINDEXES, BASENAMES, DIRNAMES, PAYLOADSIZE = 1116, 1117, 1118, 1046
PAYLOADSHA256, PAYLOADSHA256ALGO = 5092, 5093
HASH_SHA256 = 8

# Dependency sense flags (include/rpm/rpmds.h).
SENSE_LESS, SENSE_GREATER, SENSE_EQUAL = 1 << 1, 1 << 2, 1 << 3
SENSE_RPMLIB = 1 << 24
FILE_GHOST = 1 << 6

NAME_PATTERN = re.compile(r"[A-Za-z0-9_][A-Za-z0-9._+-]{0,254}")
# rpmbuild restricts package versions further; relation versions only exclude these.
PART = re.compile(r"[^\s:\-]{1,255}")
ARCHITECTURES = ("x86_64", "noarch")
SHA256 = re.compile(r"[0-9a-f]{64}")
# rpm reads an empty epoch, as in "= :1.0-1" from an unset %{?epoch}, as 0.
EVR = re.compile(r"(?:([0-9]*):)?([^:\-\s]+)(?:-([^:\-\s]+))?")


class PackageError(ValueError):
    """An RPM or its metadata is malformed, unauthenticated or unexpected."""


def _alnum(character: str) -> bool:
    return character.isascii() and character.isalnum()


def vercmp(left: str, right: str) -> int:
    """rpm's rpmvercmp (rpmio/rpmvercmp.cc), including `~` and `^`."""
    if left == right:
        return 0
    one, two, i, j = left, right, 0, 0
    while i < len(one) or j < len(two):
        while i < len(one) and not _alnum(one[i]) and one[i] not in "~^":
            i += 1
        while j < len(two) and not _alnum(two[j]) and two[j] not in "~^":
            j += 1
        a, b = one[i:i + 1], two[j:j + 1]
        if a == "~" or b == "~":
            if a != "~":
                return 1
            if b != "~":
                return -1
            i, j = i + 1, j + 1
            continue
        if a == "^" or b == "^":
            if not a:
                return -1
            if not b:
                return 1
            if a != "^":
                return 1
            if b != "^":
                return -1
            i, j = i + 1, j + 1
            continue
        if not (a and b):
            break
        start_one, start_two = i, j
        numeric = a.isdigit()
        test = (lambda c: c.isascii() and c.isdigit()) if numeric else (lambda c: c.isascii() and c.isalpha())
        while i < len(one) and test(one[i]):
            i += 1
        while j < len(two) and test(two[j]):
            j += 1
        first, second = one[start_one:i], two[start_two:j]
        if not second:
            return 1 if numeric else -1
        if numeric:
            first, second = first.lstrip("0"), second.lstrip("0")
            if len(first) != len(second):
                return 1 if len(first) > len(second) else -1
        if first != second:
            return 1 if first > second else -1
    if i >= len(one) and j >= len(two):
        return 0
    return -1 if i >= len(one) else 1


@dataclass(frozen=True)
class Evr:
    epoch: int
    version: str
    release: str | None = None

    def __post_init__(self) -> None:
        if (type(self.epoch) is not int or self.epoch < 0 or PART.fullmatch(self.version) is None
                or (self.release is not None and PART.fullmatch(self.release) is None)):
            raise PackageError("invalid rpm epoch, version or release")

    @classmethod
    def parse(cls, text: str) -> "Evr":
        match = EVR.fullmatch(text)
        if match is None:
            raise PackageError(f"invalid rpm version {text!r}")
        return cls(int(match[1] or 0), match[2], match[3])

    def __str__(self) -> str:
        return f"{self.epoch}:{self.version}" + (f"-{self.release}" if self.release is not None else "")


def compare_evr(left: Evr, right: Evr) -> int:
    """rpmEVRcmp: a missing release compares equal to any release."""
    if left.epoch != right.epoch:
        return 1 if left.epoch > right.epoch else -1
    order = vercmp(left.version, right.version)
    if order or left.release is None or right.release is None:
        return order
    return vercmp(left.release, right.release)


@dataclass(frozen=True)
class Dependency:
    name: str
    flags: int = 0
    version: str = ""

    def __post_init__(self) -> None:
        if not self.name or "\n" in self.name or "\0" in self.name or len(self.name) > 4096:
            raise PackageError("invalid rpm dependency name")
        if type(self.flags) is not int or self.flags < 0:
            raise PackageError("invalid rpm dependency flags")
        if self.version:
            Evr.parse(self.version)
        elif self.sense:
            raise PackageError("an rpm dependency comparison needs a version")

    @property
    def sense(self) -> int:
        return self.flags & (SENSE_LESS | SENSE_GREATER | SENSE_EQUAL)

    @cached_property
    def evr(self) -> Evr | None:
        return Evr.parse(self.version) if self.sense else None

    @property
    def rich(self) -> bool:
        return self.name.startswith("(")

    def __str__(self) -> str:
        operator = {SENSE_LESS: "<", SENSE_LESS | SENSE_EQUAL: "<=", SENSE_EQUAL: "=",
                    SENSE_GREATER | SENSE_EQUAL: ">=", SENSE_GREATER: ">"}.get(self.sense)
        return self.name if operator is None else f"{self.name} {operator} {self.version}"


def overlaps(require: Dependency, provide: Dependency) -> bool:
    """rpmdsCompare's range overlap for two relations of one name."""
    if require.name != provide.name:
        return False
    if not require.sense or not provide.sense:
        return True
    order = compare_evr(provide.evr, require.evr)
    a, b = provide.sense, require.sense
    if order < 0:
        return bool(a & SENSE_GREATER or b & SENSE_LESS)
    if order > 0:
        return bool(a & SENSE_LESS or b & SENSE_GREATER)
    return bool((a & SENSE_EQUAL and b & SENSE_EQUAL) or (a & SENSE_LESS and b & SENSE_LESS)
                or (a & SENSE_GREATER and b & SENSE_GREATER))


def primary_file(path: str) -> bool:
    """createrepo's primary file filter, which dnf's file dependencies use."""
    return path.startswith("/etc/") or "bin/" in path or path == "/usr/lib/sendmail"


@dataclass(frozen=True)
class PackageMetadata:
    name: str
    evr: Evr
    arch: str
    sourcerpm: str = ""
    vendor: str = ""
    provides: tuple[Dependency, ...] = ()
    requires: tuple[Dependency, ...] = ()
    conflicts: tuple[Dependency, ...] = ()
    obsoletes: tuple[Dependency, ...] = ()
    files: tuple[str, ...] = ()

    def __post_init__(self) -> None:
        if NAME_PATTERN.fullmatch(self.name) is None or self.evr.release is None:
            raise PackageError("invalid rpm package name or release")
        if self.arch not in ARCHITECTURES:
            raise PackageError(f"package {self.name} is not for the guest architecture: {self.arch}")
        if self.sourcerpm and not self.sourcerpm.endswith(".src.rpm"):
            raise PackageError("invalid rpm source package name")
        if any(not path.startswith("/") or "\n" in path for path in self.files):
            raise PackageError("invalid rpm file path")

    @property
    def nevra(self) -> str:
        return f"{self.name}-{self.evr}.{self.arch}"

    @property
    def filename(self) -> str:
        return f"{self.name}-{self.evr.version}-{self.evr.release}.{self.arch}.rpm"

    def source(self) -> tuple[str, str, str]:
        stem = self.sourcerpm[:-len(".src.rpm")]
        name, _, rest = stem.rpartition("-")
        name, _, version = name.rpartition("-")
        if not name or not version or not rest or NAME_PATTERN.fullmatch(name) is None:
            raise PackageError(f"package {self.name} has no parseable source package")
        return name, version, rest

    @cached_property
    def _provided(self) -> dict[str, tuple[Dependency, ...]]:
        result: dict[str, list[Dependency]] = {}
        for value in (Dependency(self.name, SENSE_EQUAL, str(self.evr)), *self.provides):
            result.setdefault(value.name, []).append(value)
        return {name: tuple(values) for name, values in result.items()}

    def self_provides(self) -> tuple[Dependency, ...]:
        return tuple(value for values in self._provided.values() for value in values)

    def provides_dependency(self, dependency: Dependency) -> bool:
        if dependency.name.startswith("/") and dependency.name in self.files:
            return True
        return any(overlaps(dependency, provided) for provided in self._provided.get(dependency.name, ()))

    def identity(self) -> dict:
        def relations(values):
            return [[value.name, value.flags, value.version] for value in values]
        return {"name": self.name, "evr": str(self.evr), "arch": self.arch, "sourcerpm": self.sourcerpm,
                "vendor": self.vendor, "provides": relations(self.provides), "requires": relations(self.requires),
                "conflicts": relations(self.conflicts), "obsoletes": relations(self.obsoletes),
                "files": list(self.files)}

    @classmethod
    def from_identity(cls, value: dict) -> "PackageMetadata":
        def relations(key):
            return tuple(Dependency(name, flags, version) for name, flags, version in value.get(key, ()))
        return cls(value["name"], Evr.parse(value["evr"]), value["arch"], value.get("sourcerpm", ""),
                   value.get("vendor", ""), relations("provides"), relations("requires"),
                   relations("conflicts"), relations("obsoletes"), tuple(value.get("files", ())))


@dataclass(frozen=True)
class Header:
    entries: dict[int, tuple[int, object]]
    start: int
    end: int

    def value(self, tag: int, default=None):
        entry = self.entries.get(tag)
        return default if entry is None else entry[1]

    def string(self, tag: int, default: str | None = None) -> str:
        value = self.value(tag, default)
        if isinstance(value, list) and len(value) == 1 and isinstance(value[0], str):
            value = value[0]
        if not isinstance(value, str):
            raise PackageError(f"rpm header tag {tag} is not one string")
        return value

    def strings(self, tag: int) -> tuple[str, ...]:
        value = self.value(tag, [])
        if isinstance(value, str):
            value = [value]
        if not isinstance(value, list) or any(not isinstance(item, str) for item in value):
            raise PackageError(f"rpm header tag {tag} is not a string array")
        return tuple(value)

    def integers(self, tag: int) -> tuple[int, ...]:
        value = self.value(tag, [])
        if not isinstance(value, list) or any(type(item) is not int for item in value):
            raise PackageError(f"rpm header tag {tag} is not an integer array")
        return tuple(value)

    def binary(self, tag: int) -> bytes | None:
        value = self.value(tag)
        if value is not None and not isinstance(value, bytes):
            raise PackageError(f"rpm header tag {tag} is not binary")
        return value


def parse_header(data: bytes, offset: int = 0, *, magic: bool = True) -> Header:
    """One bounded header blob; a file header carries its magic, rpmdb's does not."""
    start = offset
    if magic:
        if data[offset:offset + 8] != HEADER_MAGIC:
            raise PackageError("an rpm header has no header magic")
        offset += 8
    if len(data) < offset + 8:
        raise PackageError("an rpm header is truncated")
    count, size = struct.unpack(">II", data[offset:offset + 8])
    if not 0 < count <= MAX_INDEX_ENTRIES or size > MAX_STORE_BYTES:
        raise PackageError("an rpm header exceeds its bounds")
    index = offset + 8
    store = index + 16 * count
    end = store + size
    if len(data) < end:
        raise PackageError("an rpm header is truncated")
    entries: dict[int, tuple[int, object]] = {}
    for position in range(count):
        tag, kind, where, items = struct.unpack(">IIiI", data[index + 16 * position:index + 16 * position + 16])
        if where < 0 or where > size or items == 0 or items > size + 1:
            raise PackageError("an rpm header entry is out of bounds")
        if kind in INTEGERS:
            width, code = INTEGERS[kind]
            if where % width or where + width * items > size:
                raise PackageError("an rpm header integer is out of bounds")
            value: object = list(struct.unpack(f">{items}{code}", data[store + where:store + where + width * items]))
        elif kind == BIN:
            if where + items > size:
                raise PackageError("an rpm header blob is out of bounds")
            value = data[store + where:store + where + items]
        elif kind in (STRING, STRING_ARRAY, I18NSTRING):
            if kind == STRING and items != 1:
                raise PackageError("an rpm header string has several values")
            strings, cursor = [], store + where
            for _ in range(items):
                terminator = data.find(b"\0", cursor, end)
                if terminator < 0:
                    raise PackageError("an rpm header string is unterminated")
                try:
                    strings.append(data[cursor:terminator].decode("utf-8"))
                except UnicodeError as error:
                    raise PackageError("an rpm header string is not UTF-8") from error
                cursor = terminator + 1
            value = strings[0] if kind == STRING else strings
        elif kind == NULL:
            continue
        else:
            raise PackageError("an rpm header entry has an unknown type")
        entries.setdefault(tag, (kind, value))
    return Header(entries, start, end)


def _relations(header: Header, names: int, flags: int, versions: int) -> tuple[Dependency, ...]:
    values = header.strings(names)
    senses = header.integers(flags) if values else ()
    texts = header.strings(versions) if values else ()
    if len(senses) != len(values) or len(texts) != len(values):
        raise PackageError("an rpm dependency list is inconsistent")
    return tuple(Dependency(name, sense, text) for name, sense, text in zip(values, senses, texts)
                 if not sense & SENSE_RPMLIB and not name.startswith("rpmlib("))


def header_metadata(header: Header) -> PackageMetadata:
    """Dependency metadata of a file or rpmdb header, primary-filtered files only."""
    epoch = header.integers(EPOCH) if EPOCH in header.entries else (0,)
    if len(epoch) != 1:
        raise PackageError("an rpm header has several epochs")
    names = header.strings(BASENAMES)
    files = ()
    if names:
        directories, indexes = header.strings(DIRNAMES), header.integers(DIRINDEXES)
        if len(indexes) != len(names) or any(not 0 <= value < len(directories) for value in indexes):
            raise PackageError("an rpm file list is inconsistent")
        files = tuple(sorted({directories[index] + name for index, name in zip(indexes, names)
                              if primary_file(directories[index] + name)}))
    return PackageMetadata(
        header.string(NAME), Evr(epoch[0], header.string(VERSION), header.string(RELEASE)),
        header.string(ARCH), header.string(SOURCERPM, ""), header.string(VENDOR, ""),
        _relations(header, PROVIDENAME, PROVIDEFLAGS, PROVIDEVERSION),
        _relations(header, REQUIRENAME, REQUIREFLAGS, REQUIREVERSION),
        _relations(header, CONFLICTNAME, CONFLICTFLAGS, CONFLICTVERSION),
        _relations(header, OBSOLETENAME, OBSOLETEFLAGS, OBSOLETEVERSION), files)


@dataclass(frozen=True)
class PackageFile:
    header: Header
    header_bytes: bytes
    header_sha256: str
    signature: bytes
    payload_sha256: str
    size: int
    sha256: str
    header_range: tuple[int, int]

    @property
    def metadata(self) -> PackageMetadata:
        return header_metadata(self.header)


def read_package(path) -> PackageFile:
    """Verify RPM structure and digests (caller checks signature); header and payload digests bind
    every byte after the signature header, while the lead carries no authenticated data.
    """
    with open(path, "rb") as source:
        info = os.fstat(source.fileno())
        if not stat.S_ISREG(info.st_mode):
            raise PackageError("an rpm is not a regular file")
        data = source.read()
    if data[:4] != LEAD_MAGIC or len(data) < LEAD_BYTES:
        raise PackageError("the file is not an rpm package")
    signature = parse_header(data, LEAD_BYTES)
    main_start = signature.end + (-signature.end % 8)
    main = parse_header(data, main_start)
    header_bytes = data[main.start:main.end]
    header_sha256 = hashlib.sha256(header_bytes).hexdigest()
    if signature.string(SIG_SHA256HEADER, "") != header_sha256:
        raise PackageError("the rpm header digest disagrees with its signature header")
    algorithm = main.integers(PAYLOADSHA256ALGO) if PAYLOADSHA256ALGO in main.entries else (HASH_SHA256,)
    declared = main.strings(PAYLOADSHA256)
    payload_sha256 = hashlib.sha256(data[main.end:]).hexdigest()
    if algorithm != (HASH_SHA256,) or declared[:1] != (payload_sha256,):
        raise PackageError("the rpm payload digest is absent or disagrees with its header")
    pgp = signature.binary(SIG_RSAHEADER)
    if not pgp or len(pgp) > MAX_SIGNATURE_BYTES:
        raise PackageError("the rpm has no OpenPGP header signature")
    return PackageFile(main, header_bytes, header_sha256, pgp, payload_sha256, len(data),
                       hashlib.sha256(data).hexdigest(), (main.start, main.end))


def check_sha256(value: str) -> str:
    if not isinstance(value, str) or SHA256.fullmatch(value) is None:
        raise PackageError("an rpm pin needs an exact SHA-256 digest")
    return value
