"""Deterministic RPM v4 binary packages, assembled without rpmbuild.

SeedDesk's dnf claims are small metapackages with fixed root-owned payloads,
so the account assembles them the way the pacman claims are assembled: from
the package format itself, without probing the host or needing root. The
layout follows rpm's own writer (build/pack.cc, build/files.cc,
lib/signature.cc and lib/header.cc): a lead, a signature header with the
SHA-256 header digest rpm's digest-level verification requires, and an
immutable main header whose payload digests cover an xz-compressed cpio
"newc" archive. Fedora installs such a package at its default
%_pkgverify_level digest; nothing here signs it.
"""

from __future__ import annotations

import hashlib
import lzma
import re
import stat
import struct
from typing import Sequence

# Header entry types (include/rpm/rpmtag.h).
INT16, INT32, STRING, BIN, STRING_ARRAY, I18NSTRING = 3, 4, 6, 7, 8, 9
ALIGNMENT = {INT16: 2, INT32: 4}
HEADER_MAGIC = b"\x8e\xad\xe8\x01\x00\x00\x00\x00"
LEAD_MAGIC = b"\xed\xab\xee\xdb"
# Region tags and their trailer size.
HEADER_SIGNATURES, HEADER_IMMUTABLE, HEADER_I18NTABLE = 62, 63, 100
REGION_SIZE = 16
# Signature header tags.
SIG_SHA1, SIG_SHA256, SIG_SIZE, SIG_MD5, SIG_PAYLOADSIZE = 269, 273, 1000, 1004, 1007
# Main header tags.
TAGS = {
    "NAME": 1000, "VERSION": 1001, "RELEASE": 1002, "SUMMARY": 1004, "DESCRIPTION": 1005,
    "BUILDTIME": 1006, "SIZE": 1009, "LICENSE": 1014, "GROUP": 1016, "OS": 1021, "ARCH": 1022,
    "POSTIN": 1024, "PREUN": 1025, "POSTUN": 1026, "FILESIZES": 1028, "FILEMODES": 1030,
    "FILERDEVS": 1033, "FILEMTIMES": 1034, "FILEDIGESTS": 1035, "FILELINKTOS": 1036,
    "FILEFLAGS": 1037, "FILEUSERNAME": 1039, "FILEGROUPNAME": 1040, "SOURCERPM": 1044,
    "FILEVERIFYFLAGS": 1045, "PROVIDENAME": 1047, "REQUIREFLAGS": 1048, "REQUIRENAME": 1049,
    "REQUIREVERSION": 1050, "RPMVERSION": 1064, "POSTINPROG": 1086, "PREUNPROG": 1087,
    "POSTUNPROG": 1088, "FILEDEVICES": 1095, "FILEINODES": 1096, "FILELANGS": 1097,
    "PROVIDEFLAGS": 1112, "PROVIDEVERSION": 1113, "DIRINDEXES": 1116, "BASENAMES": 1117,
    "DIRNAMES": 1118, "PAYLOADFORMAT": 1124, "PAYLOADCOMPRESSOR": 1125, "PAYLOADFLAGS": 1126,
    "FILEDIGESTALGO": 5011, "ENCODING": 5062, "PAYLOADSHA256": 5092, "PAYLOADSHA256ALGO": 5093,
    "PAYLOADSHA256ALT": 5097,
}
# Dependency sense flags (include/rpm/rpmds.h).
SENSE_LESS, SENSE_GREATER, SENSE_EQUAL = 1 << 1, 1 << 2, 1 << 3
SENSE_INTERP, SENSE_SCRIPT_POST, SENSE_SCRIPT_PREUN, SENSE_SCRIPT_POSTUN = 1 << 8, 1 << 10, 1 << 11, 1 << 12
SENSE_RPMLIB = 1 << 24
OPERATORS = {"<": SENSE_LESS, "<=": SENSE_LESS | SENSE_EQUAL, "=": SENSE_EQUAL,
             ">=": SENSE_GREATER | SENSE_EQUAL, ">": SENSE_GREATER}
HASH_SHA256 = 8
# File verification flags (include/rpm/rpmvf.h).
VERIFY_ALL = 0xFFFFFFFF
VERIFY_MODE = 1 << 6
DIRECTORY_SIZE = 0
SCRIPT_PROGRAM = "/bin/sh"
RPMLIB_FEATURES = (("CompressedFileNames", "3.0.4-1"), ("FileDigests", "4.6.0-1"),
                   ("PayloadFilesHavePrefix", "4.0-1"), ("PayloadIsXz", "5.2-1"))
RICH_FEATURE = ("RichDependencies", "4.12.0-1")
# Fixed compression keeps archives byte-for-byte reproducible.
XZ_PRESET = 6
XZ_CHECK = lzma.CHECK_CRC64

NAME = re.compile(r"[A-Za-z0-9_][A-Za-z0-9._+-]*\Z")
VERSION_PART = re.compile(r"[A-Za-z0-9][A-Za-z0-9._+~^]*\Z")
DEPENDENCY_VERSION = re.compile(r"(?:[0-9]+:)?[A-Za-z0-9][A-Za-z0-9._+~^]*(?:-[A-Za-z0-9][A-Za-z0-9._+~^]*)?\Z")
ARCHITECTURE = re.compile(r"[A-Za-z0-9_]+\Z")
PATH_PART = re.compile(r"[A-Za-z0-9@_+=:,.-]+\Z")
RICH_OPERATORS = {"and", "or", "if", "else", "with", "without", "unless"}
# rpm's %{_isa} suffix for the architectures SeedDesk builds on.
ISA = {"x86_64": "x86-64", "aarch64": "aarch-64"}


def _text(value: str, label: str, *, multiline: bool = False) -> str:
    if not isinstance(value, str) or not value or "\0" in value or (not multiline and "\n" in value):
        raise ValueError(f"invalid rpm {label}")
    try:
        value.encode("utf-8")
    except UnicodeError as error:
        raise ValueError(f"invalid rpm {label}") from error
    return value


def _path(value: str, label: str) -> str:
    if (not isinstance(value, str) or not value or value.startswith("/") or value.endswith("/")
            or any(part in ("", ".", "..") or PATH_PART.fullmatch(part) is None for part in value.split("/"))):
        raise ValueError(f"invalid rpm {label} path {value!r}")
    return value


def _rich(text: str) -> str:
    """Accept one parenthesized boolean dependency of names, optional
    version comparisons and nested expressions; return it single-spaced."""
    tokens = text.replace("(", " ( ").replace(")", " ) ").split()
    position = 0

    def take() -> str:
        nonlocal position
        if position == len(tokens):
            raise ValueError(f"invalid rich dependency {text!r}")
        position += 1
        return tokens[position - 1]

    def expression() -> str:
        if take() != "(":
            raise ValueError(f"invalid rich dependency {text!r}")
        parts = [term()]
        while tokens[position:position + 1] != [")"]:
            operator = take()
            if operator not in RICH_OPERATORS:
                raise ValueError(f"invalid rich dependency {text!r}")
            parts += [operator, term()]
        take()
        return "(" + " ".join(parts) + ")"

    def term() -> str:
        if tokens[position:position + 1] == ["("]:
            return expression()
        name = take()
        if NAME.fullmatch(name) is None:
            raise ValueError(f"invalid rich dependency {text!r}")
        if tokens[position:position + 1] and tokens[position] in OPERATORS:
            operator, version = take(), take()
            if DEPENDENCY_VERSION.fullmatch(version) is None:
                raise ValueError(f"invalid rich dependency {text!r}")
            return f"{name} {operator} {version}"
        return name

    result = expression()
    if position != len(tokens):
        raise ValueError(f"invalid rich dependency {text!r}")
    return result


def _dependency(text: str) -> tuple[str, int, str]:
    if not isinstance(text, str) or "\0" in text or "\n" in text:
        raise ValueError("invalid rpm dependency")
    text = text.strip()
    if text.startswith("("):
        # rpmbuild stores a rich dependency as the whole expression, without
        # sense flags or a version (build/parseReqs.cc).
        return _rich(text), 0, ""
    fields = text.split()
    if len(fields) == 1 and NAME.fullmatch(fields[0]):
        return fields[0], 0, ""
    if len(fields) == 3 and NAME.fullmatch(fields[0]) and fields[1] in OPERATORS \
            and DEPENDENCY_VERSION.fullmatch(fields[2]):
        return fields[0], OPERATORS[fields[1]], fields[2]
    raise ValueError(f"invalid rpm dependency {text!r}")


class _Header:
    def __init__(self) -> None:
        self.entries: dict[int, tuple[int, int, bytes]] = {}

    def add(self, tag: int, kind: int, value) -> None:
        if tag in self.entries:
            raise ValueError(f"rpm header tag {tag} added twice")
        if kind == INT32:
            values = list(value) if isinstance(value, (list, tuple)) else [value]
            data, count = struct.pack(f">{len(values)}I", *values), len(values)
        elif kind == INT16:
            data, count = struct.pack(f">{len(value)}H", *value), len(value)
        elif kind in (STRING, I18NSTRING):
            data, count = value.encode() + b"\0", 1
        elif kind == STRING_ARRAY:
            data, count = b"".join(item.encode() + b"\0" for item in value), len(value)
        elif kind == BIN:
            data, count = bytes(value), len(value)
        else:
            raise ValueError("unsupported rpm header type")
        if count == 0:
            raise ValueError(f"rpm header tag {tag} has no values")
        self.entries[tag] = (kind, count, data)

    def blob(self, region: int) -> bytes:
        """Index and data with an immutable region covering every entry,
        laid out as rpm's own writer orders it: entries by tag, the region
        tag first and its trailer last."""
        index, data = [], bytearray()
        for tag in sorted(self.entries):
            kind, count, value = self.entries[tag]
            data.extend(b"\0" * (-len(data) % ALIGNMENT.get(kind, 1)))
            index.append(struct.pack(">4I", tag, kind, len(data), count))
            data.extend(value)
        entries = len(index) + 1
        trailer_offset = len(data)
        data.extend(struct.pack(">4i", region, BIN, -entries * 16, REGION_SIZE))
        index.insert(0, struct.pack(">4I", region, BIN, trailer_offset, REGION_SIZE))
        return HEADER_MAGIC + struct.pack(">2I", entries, len(data)) + b"".join(index) + bytes(data)


def _cpio_entry(name: str, mode: int, inode: int, data: bytes) -> bytes:
    path = name.encode() + b"\0"
    fields = (inode, mode, 0, 0, 1, 0, len(data), 0, 0, 0, 0, len(path), 0)
    header = b"070701" + b"".join(b"%08x" % field for field in fields) + path
    header += b"\0" * (-len(header) % 4)
    return header + data + b"\0" * (-len(data) % 4)


def build(*, name: str, version: str, release: str, architecture: str, summary: str,
          description: str, license: str, requires: Sequence[str],
          files: Sequence[tuple[str, bytes, int]], directories: Sequence[str],
          post: str | None = None, preun: str | None = None, postun: str | None = None,
          changed_modes: Sequence[str] = ()) -> bytes:
    """Assemble one root-owned binary package; the result depends only on the arguments.

    `changed_modes` names the payload files whose mode %post changes on purpose, as rpmbuild's
    %verify(not mode) does: `rpm -V` then still checks everything else about them.
    """
    if NAME.fullmatch(name or "") is None:
        raise ValueError(f"invalid rpm package name {name!r}")
    if VERSION_PART.fullmatch(version or "") is None or VERSION_PART.fullmatch(release or "") is None:
        raise ValueError("invalid rpm version or release")
    if ARCHITECTURE.fullmatch(architecture or "") is None:
        raise ValueError(f"invalid rpm architecture {architecture!r}")
    summary = _text(summary, "summary")
    description = _text(description, "description", multiline=True)
    license = _text(license, "license")
    scripts = {}
    for tag, text in (("POSTIN", post), ("PREUN", preun), ("POSTUN", postun)):
        if text is not None:
            scripts[tag] = _text(text, "scriptlet", multiline=True)

    entries: dict[str, tuple[int, bytes]] = {}
    for path in directories:
        if _path(path, "directory") in entries:
            raise ValueError(f"rpm payload names {path!r} twice")
        entries[path] = (stat.S_IFDIR | 0o755, b"")
    for item in files:
        if not isinstance(item, tuple) or len(item) != 3:
            raise ValueError("invalid rpm payload file")
        path, content, mode = item
        if _path(path, "file") in entries:
            raise ValueError(f"rpm payload names {path!r} twice")
        if not isinstance(content, bytes) or type(mode) is not int or mode & ~0o7777 or mode & 0o7000:
            raise ValueError(f"invalid rpm payload file {path!r}")
        entries[path] = (stat.S_IFREG | mode, content)
    for path in changed_modes:
        if path not in entries or not stat.S_ISREG(entries[path][0]):
            raise ValueError(f"rpm payload has no file {path!r} whose mode could change")

    # rpmbuild orders the file list by path and numbers inodes from one.
    paths = sorted(entries)
    archive = bytearray()
    dirnames: list[str] = []
    dirindexes, basenames = [], []
    for inode, path in enumerate(paths, start=1):
        mode, content = entries[path]
        archive += _cpio_entry("./" + path, mode, inode, content)
        directory, _, base = ("/" + path).rpartition("/")
        directory += "/"
        if directory not in dirnames:
            dirnames.append(directory)
        dirindexes.append(dirnames.index(directory))
        basenames.append(base)
    trailer = "TRAILER!!!".encode() + b"\0"
    archive += (b"070701" + b"".join(b"%08x" % field for field in (0, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0, len(trailer), 0))
                + trailer)
    archive += b"\0" * (-len(archive) % 4)
    archive = bytes(archive)
    payload = lzma.compress(archive, format=lzma.FORMAT_XZ, check=XZ_CHECK, preset=XZ_PRESET)

    dependencies: dict[tuple[str, int, str], None] = {}
    rich = False
    for text in requires:
        dependency = _dependency(text)
        rich = rich or dependency[0].startswith("(")
        dependencies[dependency] = None
    for tag, flag in (("POSTIN", SENSE_SCRIPT_POST), ("PREUN", SENSE_SCRIPT_PREUN), ("POSTUN", SENSE_SCRIPT_POSTUN)):
        if tag in scripts:
            dependencies[(SCRIPT_PROGRAM, SENSE_INTERP | flag, "")] = None
    for feature, minimum in (*RPMLIB_FEATURES, *((RICH_FEATURE,) if rich else ())):
        dependencies[(f"rpmlib({feature})", SENSE_RPMLIB | SENSE_LESS | SENSE_EQUAL, minimum)] = None
    ordered = sorted(dependencies, key=lambda dependency: (dependency[0], dependency[2], dependency[1]))
    evr = f"{version}-{release}"
    provides = [name] + ([f"{name}({ISA[architecture]})"] if architecture in ISA else [])

    header = _Header()
    header.add(HEADER_I18NTABLE, STRING_ARRAY, ["C"])
    header.add(TAGS["NAME"], STRING, name)
    header.add(TAGS["VERSION"], STRING, version)
    header.add(TAGS["RELEASE"], STRING, release)
    header.add(TAGS["SUMMARY"], I18NSTRING, summary)
    header.add(TAGS["DESCRIPTION"], I18NSTRING, description)
    header.add(TAGS["BUILDTIME"], INT32, 0)
    header.add(TAGS["SIZE"], INT32, sum(len(content) for mode, content in entries.values() if stat.S_ISREG(mode)))
    header.add(TAGS["LICENSE"], STRING, license)
    header.add(TAGS["GROUP"], I18NSTRING, "Unspecified")
    header.add(TAGS["OS"], STRING, "linux")
    header.add(TAGS["ARCH"], STRING, architecture)
    for tag, text in scripts.items():
        header.add(TAGS[tag], STRING, text)
        header.add(TAGS[tag + "PROG"], STRING, SCRIPT_PROGRAM)
    header.add(TAGS["SOURCERPM"], STRING, f"{name}-{evr}.src.rpm")
    header.add(TAGS["PROVIDENAME"], STRING_ARRAY, provides)
    header.add(TAGS["PROVIDEFLAGS"], INT32, [SENSE_EQUAL] * len(provides))
    header.add(TAGS["PROVIDEVERSION"], STRING_ARRAY, [evr] * len(provides))
    header.add(TAGS["REQUIRENAME"], STRING_ARRAY, [dependency[0] for dependency in ordered])
    header.add(TAGS["REQUIREFLAGS"], INT32, [dependency[1] for dependency in ordered])
    header.add(TAGS["REQUIREVERSION"], STRING_ARRAY, [dependency[2] for dependency in ordered])
    header.add(TAGS["RPMVERSION"], STRING, "4.18.2")
    if paths:
        modes = [entries[path][0] for path in paths]
        regular = [stat.S_ISREG(mode) for mode in modes]
        header.add(TAGS["FILESIZES"], INT32,
                   [len(entries[path][1]) if is_file else DIRECTORY_SIZE for path, is_file in zip(paths, regular)])
        header.add(TAGS["FILEMODES"], INT16, modes)
        header.add(TAGS["FILERDEVS"], INT16, [0] * len(paths))
        header.add(TAGS["FILEMTIMES"], INT32, [0] * len(paths))
        header.add(TAGS["FILEDIGESTS"], STRING_ARRAY,
                   [hashlib.sha256(entries[path][1]).hexdigest() if is_file else "" for path, is_file in zip(paths, regular)])
        header.add(TAGS["FILELINKTOS"], STRING_ARRAY, [""] * len(paths))
        header.add(TAGS["FILEFLAGS"], INT32, [0] * len(paths))
        header.add(TAGS["FILEUSERNAME"], STRING_ARRAY, ["root"] * len(paths))
        header.add(TAGS["FILEGROUPNAME"], STRING_ARRAY, ["root"] * len(paths))
        header.add(TAGS["FILEVERIFYFLAGS"], INT32,
                   [VERIFY_ALL & ~VERIFY_MODE if path in changed_modes else VERIFY_ALL for path in paths])
        header.add(TAGS["FILEDEVICES"], INT32, [1] * len(paths))
        header.add(TAGS["FILEINODES"], INT32, list(range(1, len(paths) + 1)))
        header.add(TAGS["FILELANGS"], STRING_ARRAY, [""] * len(paths))
        header.add(TAGS["DIRINDEXES"], INT32, dirindexes)
        header.add(TAGS["BASENAMES"], STRING_ARRAY, basenames)
        header.add(TAGS["DIRNAMES"], STRING_ARRAY, dirnames)
        header.add(TAGS["FILEDIGESTALGO"], INT32, HASH_SHA256)
    header.add(TAGS["PAYLOADFORMAT"], STRING, "cpio")
    header.add(TAGS["PAYLOADCOMPRESSOR"], STRING, "xz")
    header.add(TAGS["PAYLOADFLAGS"], STRING, str(XZ_PRESET))
    header.add(TAGS["ENCODING"], STRING, "utf-8")
    header.add(TAGS["PAYLOADSHA256"], STRING_ARRAY, [hashlib.sha256(payload).hexdigest()])
    header.add(TAGS["PAYLOADSHA256ALGO"], INT32, HASH_SHA256)
    header.add(TAGS["PAYLOADSHA256ALT"], STRING_ARRAY, [hashlib.sha256(archive).hexdigest()])
    main = header.blob(HEADER_IMMUTABLE)

    signature = _Header()
    signature.add(SIG_SHA1, STRING, hashlib.sha1(main).hexdigest())
    signature.add(SIG_SHA256, STRING, hashlib.sha256(main).hexdigest())
    signature.add(SIG_SIZE, INT32, len(main) + len(payload))
    signature.add(SIG_MD5, BIN, hashlib.md5(main + payload).digest())
    signature.add(SIG_PAYLOADSIZE, INT32, len(archive))
    signed = signature.blob(HEADER_SIGNATURES)
    signed += b"\0" * (-len(signed) % 8)

    nevr = f"{name}-{evr}".encode()[:65]
    lead = LEAD_MAGIC + struct.pack(">BBhh", 3, 0, 0, 0) + nevr.ljust(66, b"\0") + struct.pack(">hh", 0, 5) + b"\0" * 16
    return lead + signed + main + payload
