"""Fedora repository metadata: immutable release primary.sqlite is pinned by compressed and expanded
SHA-256 (from metalink repomd.xml), while moving updates is pinned at planning-input prep and plans
pin every chosen package. Curated guest repos are built in createrepo layout from
store-authenticated packages so dnf solves against nothing else.
"""

from __future__ import annotations

from dataclasses import dataclass
import gzip
import hashlib
from pathlib import Path
import re
import sqlite3
import stat
from xml.etree import ElementTree
from xml.sax.saxutils import escape, quoteattr

from . import rpm

ARCHITECTURES = rpm.ARCHITECTURES
FLAG_SENSES = {"EQ": rpm.SENSE_EQUAL, "LT": rpm.SENSE_LESS, "LE": rpm.SENSE_LESS | rpm.SENSE_EQUAL,
               "GT": rpm.SENSE_GREATER, "GE": rpm.SENSE_GREATER | rpm.SENSE_EQUAL}
SENSE_FLAGS = {value: key for key, value in FLAG_SENSES.items()}
# createrepo marks requirements needed by scriptlets as pre-requirements.
PREREQ = (1 << 6) | (1 << 9) | (1 << 10)
LOCATION = re.compile(r"Packages/[a-z0-9]/[A-Za-z0-9._+^~-]+\.rpm")
MAX_RECORDS = 200_000
MAX_REPOMD_BYTES = 1024 * 1024
# not downloaded: RPM repository metadata's XML namespace, a name.
REPO_NAMESPACE = "{http://linux.duke.edu/metadata/repo}"


@dataclass(frozen=True)
class MetadataPin:
    """One compressed repository file, by digest before and after expansion."""
    location: str
    sha256: str
    size: int
    open_sha256: str
    open_size: int

    def __post_init__(self) -> None:
        rpm.check_sha256(self.sha256)
        rpm.check_sha256(self.open_sha256)
        if re.fullmatch(r"repodata/[0-9a-f]{64}-primary\.sqlite\.zst", self.location) is None:
            raise rpm.PackageError("the pinned package index must be a primary sqlite database")
        if not 0 < self.size <= self.open_size <= 1024 * 1024 * 1024:
            raise rpm.PackageError("invalid pinned package index size")


def primary_database_pin(repomd: bytes) -> MetadataPin:
    if len(repomd) > MAX_REPOMD_BYTES or b"<!DOCTYPE" in repomd or b"<!ENTITY" in repomd:
        raise rpm.PackageError("the repository metadata index is oversized or declares entities")
    try:
        root = ElementTree.fromstring(repomd)
    except ElementTree.ParseError as error:
        raise rpm.PackageError("the repository metadata index is malformed") from error
    entries = [value for value in root.iter(REPO_NAMESPACE + "data") if value.get("type") == "primary_db"]
    if len(entries) != 1:
        raise rpm.PackageError("the repository metadata index names no single primary database")
    entry = entries[0]

    def text(tag: str, kind: str | None = None) -> str:
        values = entry.findall(REPO_NAMESPACE + tag)
        if len(values) != 1 or (kind is not None and values[0].get("type") != kind) or not values[0].text:
            raise rpm.PackageError(f"the repository's primary database has no single {tag}")
        return values[0].text.strip()

    location = entry.findall(REPO_NAMESPACE + "location")
    if len(location) != 1 or not location[0].get("href"):
        raise rpm.PackageError("the repository's primary database has no single location")
    try:
        sizes = int(text("size")), int(text("open-size"))
    except ValueError as error:
        raise rpm.PackageError("the repository's primary database has an invalid size") from error
    return MetadataPin(location[0].get("href"), text("checksum", "sha256"), sizes[0],
                       text("open-checksum", "sha256"), sizes[1])


@dataclass(frozen=True)
class RepositoryRecord:
    metadata: rpm.PackageMetadata
    location: str
    sha256: str
    size: int

    def __post_init__(self) -> None:
        rpm.check_sha256(self.sha256)
        if LOCATION.fullmatch(self.location) is None or Path(self.location).name != self.metadata.filename:
            raise rpm.PackageError(f"release package {self.metadata.name} has an unexpected location")
        if type(self.size) is not int or self.size <= 0:
            raise rpm.PackageError("invalid release package size")


def _relation(row) -> rpm.Dependency:
    name, flags, epoch, version, release = row
    if flags is None:
        return rpm.Dependency(name)
    if flags not in FLAG_SENSES or not version:
        raise rpm.PackageError(f"unsupported release dependency flags for {name}")
    text = f"{epoch or 0}:{version}" + (f"-{release}" if release else "")
    return rpm.Dependency(name, FLAG_SENSES[flags], text)


def verified_file(path: Path, sha256: str, size: int) -> bool:
    """Whether a local file is exactly the pinned bytes; reads at most size+1."""
    try:
        info = path.lstat()
        if not stat.S_ISREG(info.st_mode) or info.st_size != size:
            return False
        hasher = hashlib.sha256()
        with open(path, "rb") as source:
            while chunk := source.read(1024 * 1024):
                hasher.update(chunk)
        return hasher.hexdigest() == sha256
    except OSError:
        return False


class ReleaseIndex:

    def __init__(self, path: Path, pin: MetadataPin | None = None) -> None:
        if pin is not None and not verified_file(path, pin.open_sha256, pin.open_size):
            raise rpm.PackageError("the release package index disagrees with its pin")
        self.path = path
        self.database = sqlite3.connect(f"file:{path}?mode=ro&immutable=1", uri=True, check_same_thread=False)
        self._records: dict[int, RepositoryRecord] = {}

    def close(self) -> None:
        self.database.close()

    def _query(self, sql: str, parameters: tuple) -> list:
        try:
            rows = self.database.execute(sql, parameters).fetchmany(MAX_RECORDS + 1)
        except sqlite3.Error as error:
            raise rpm.PackageError("the release package index is malformed") from error
        if len(rows) > MAX_RECORDS:
            raise rpm.PackageError("a release package index query exceeds its bound")
        return rows

    def record(self, key: int) -> RepositoryRecord:
        if key in self._records:
            return self._records[key]
        rows = self._query("select name, arch, epoch, version, release, rpm_sourcerpm, rpm_vendor, location_href,"
                           " pkgId, size_package, checksum_type from packages where pkgKey = ?", (key,))
        if len(rows) != 1:
            raise rpm.PackageError("the release package index has a dangling package")
        name, arch, epoch, version, release, sourcerpm, vendor, location, sha256, size, kind = rows[0]
        if kind != "sha256":
            raise rpm.PackageError(f"release package {name} has no SHA-256 digest")
        relations = {}
        for table in ("provides", "requires", "conflicts", "obsoletes"):
            relations[table] = tuple(_relation(row) for row in self._query(
                f"select name, flags, epoch, version, release from {table} where pkgKey = ? order by rowid", (key,)))
        files = tuple(sorted(name for (name,) in self._query("select name from files where pkgKey = ?", (key,))))
        metadata = rpm.PackageMetadata(
            name, rpm.Evr(int(epoch or 0), version, release), arch, sourcerpm or "", vendor or "",
            relations["provides"], tuple(value for value in relations["requires"] if not value.name.startswith("rpmlib(")),
            relations["conflicts"], relations["obsoletes"], files)
        result = RepositoryRecord(metadata, location, sha256, size)
        self._records[key] = result
        return result

    def named(self, name: str) -> tuple[RepositoryRecord, ...]:
        return tuple(self.record(key) for (key,) in self._query(
            "select pkgKey from packages where name = ? and arch in ('x86_64', 'noarch') order by pkgKey", (name,)))

    def providing(self, name: str) -> tuple[RepositoryRecord, ...]:
        def owners(table: str) -> set[int]:
            return {key for (key,) in self._query(
                f"select p.pkgKey from {table} v join packages p on p.pkgKey = v.pkgKey"
                " where v.name = ? and p.arch in ('x86_64', 'noarch')", (name,))}
        keys = owners("provides") | (owners("files") if name.startswith("/") else set())
        return tuple(self.record(key) for key in sorted(keys))

    def exact(self, name: str, evr: rpm.Evr, arch: str) -> RepositoryRecord | None:
        matches = [record for record in self.named(name)
                   if record.metadata.arch == arch and rpm.compare_evr(record.metadata.evr, evr) == 0
                   and record.metadata.evr.epoch == evr.epoch]
        if len(matches) > 1:
            raise rpm.PackageError(f"the release package index lists {name} {evr} twice")
        return matches[0] if matches else None


def _entries(tag: str, relations, *, requires: bool = False) -> str:
    if not relations:
        return ""
    lines = []
    for value in relations:
        attributes = [f"name={quoteattr(value.name)}"]
        if value.sense:
            evr = rpm.Evr.parse(value.version)
            attributes += [f"flags={quoteattr(SENSE_FLAGS[value.sense])}", f'epoch="{evr.epoch}"',
                           f"ver={quoteattr(evr.version)}"]
            if evr.release is not None:
                attributes.append(f"rel={quoteattr(evr.release)}")
        if requires and value.flags & PREREQ:
            attributes.append('pre="1"')
        lines.append("<rpm:entry " + " ".join(attributes) + "/>")
    return f"<rpm:{tag}>" + "".join(lines) + f"</rpm:{tag}>"


def _relations(header: rpm.Header, names: int, flags: int, versions: int) -> tuple[rpm.Dependency, ...]:
    values = header.strings(names)
    senses = header.integers(flags) if values else ()
    texts = header.strings(versions) if values else ()
    return tuple(dict.fromkeys(rpm.Dependency(name, sense, text) for name, sense, text in zip(values, senses, texts)
                               if not name.startswith("rpmlib(")))


def primary_package(package: rpm.PackageFile, location: str) -> str:
    header, metadata = package.header, package.metadata
    names, modes, flags = header.strings(rpm.BASENAMES), header.integers(rpm.FILEMODES), header.integers(rpm.FILEFLAGS)
    directories, indexes = header.strings(rpm.DIRNAMES), header.integers(rpm.DIRINDEXES)
    files = []
    for position, name in enumerate(names):
        path = directories[indexes[position]] + name
        if not rpm.primary_file(path):
            continue
        kind = ""
        if position < len(flags) and flags[position] & rpm.FILE_GHOST:
            kind = ' type="ghost"'
        elif position < len(modes) and stat.S_ISDIR(modes[position]):
            kind = ' type="dir"'
        files.append(f"<file{kind}>{escape(path)}</file>")

    def text(tag: int) -> str:
        value = header.value(tag, "")
        if isinstance(value, list):
            value = value[0] if value else ""
        return escape(value if isinstance(value, str) else "")

    def number(tag: int) -> int:
        value = header.value(tag, [0])
        return value[0] if isinstance(value, list) and value and type(value[0]) is int else 0

    evr = metadata.evr
    return ("<package type=\"rpm\">"
            f"<name>{escape(metadata.name)}</name><arch>{metadata.arch}</arch>"
            f"<version epoch=\"{evr.epoch}\" ver={quoteattr(evr.version)} rel={quoteattr(evr.release)}/>"
            f"<checksum type=\"sha256\" pkgid=\"YES\">{package.sha256}</checksum>"
            f"<summary>{text(rpm.SUMMARY)}</summary><description>{text(rpm.DESCRIPTION)}</description>"
            f"<packager>{text(rpm.PACKAGER)}</packager><url>{text(rpm.URL)}</url>"
            f"<time file=\"0\" build=\"{number(rpm.BUILDTIME)}\"/>"
            f"<size package=\"{package.size}\" installed=\"{number(rpm.SIZE)}\" archive=\"{number(rpm.PAYLOADSIZE)}\"/>"
            f"<location href={quoteattr(location)}/>"
            "<format>"
            f"<rpm:license>{text(rpm.LICENSE)}</rpm:license><rpm:vendor>{text(rpm.VENDOR)}</rpm:vendor>"
            f"<rpm:group>{text(rpm.GROUP)}</rpm:group><rpm:buildhost>{text(rpm.BUILDHOST)}</rpm:buildhost>"
            f"<rpm:sourcerpm>{escape(metadata.sourcerpm)}</rpm:sourcerpm>"
            f"<rpm:header-range start=\"{package.header_range[0]}\" end=\"{package.header_range[1]}\"/>"
            + _entries("provides", _relations(header, rpm.PROVIDENAME, rpm.PROVIDEFLAGS, rpm.PROVIDEVERSION))
            + _entries("requires", _relations(header, rpm.REQUIRENAME, rpm.REQUIREFLAGS, rpm.REQUIREVERSION), requires=True)
            + _entries("conflicts", _relations(header, rpm.CONFLICTNAME, rpm.CONFLICTFLAGS, rpm.CONFLICTVERSION))
            + _entries("obsoletes", _relations(header, rpm.OBSOLETENAME, rpm.OBSOLETEFLAGS, rpm.OBSOLETEVERSION))
            + "".join(files) + "</format></package>\n")


def curated_repository(packages: list[tuple[rpm.PackageFile, str]]) -> dict[str, bytes]:
    """repomd.xml and its primary for exactly these packages, byte-reproducibly."""
    ordered = sorted(packages, key=lambda value: (value[0].metadata.name, value[0].metadata.arch))
    body = "".join(primary_package(package, location) for package, location in ordered)
    # not downloaded: RPM repository metadata's XML namespaces, names.
    primary = ('<?xml version="1.0" encoding="UTF-8"?>\n'
               '<metadata xmlns="http://linux.duke.edu/metadata/common" '
               f'xmlns:rpm="http://linux.duke.edu/metadata/rpm" packages="{len(ordered)}">\n'
               + body + "</metadata>\n").encode()
    compressed = gzip.compress(primary, mtime=0)
    digest = hashlib.sha256(compressed).hexdigest()
    name = f"repodata/{digest}-primary.xml.gz"
    # not downloaded: RPM repository metadata's XML namespaces, names.
    repomd = ('<?xml version="1.0" encoding="UTF-8"?>\n'
              '<repomd xmlns="http://linux.duke.edu/metadata/repo" xmlns:rpm="http://linux.duke.edu/metadata/rpm">\n'
              "<revision>0</revision>\n"
              '<data type="primary">'
              f'<checksum type="sha256">{digest}</checksum>'
              f'<open-checksum type="sha256">{hashlib.sha256(primary).hexdigest()}</open-checksum>'
              f'<location href="{name}"/><timestamp>0</timestamp>'
              f"<size>{len(compressed)}</size><open-size>{len(primary)}</open-size></data>\n"
              "</repomd>\n").encode()
    return {"repodata/repomd.xml": repomd, name: compressed}
