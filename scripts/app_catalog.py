#!/usr/bin/env python3
"""Validate, build, and compile SeedDesk's repository-native app catalog."""

from __future__ import annotations

import argparse
import base64
from collections.abc import Mapping
from dataclasses import dataclass, replace
import errno
import fcntl
import json
import os
from pathlib import Path
import re
import secrets
import shutil
import stat
import subprocess
import sys
import tomllib
import unicodedata
import zlib


_SCRIPTS_DIRECTORY = Path(__file__).resolve().parent
if str(_SCRIPTS_DIRECTORY) not in sys.path:
    sys.path.insert(0, str(_SCRIPTS_DIRECTORY))
from app_location import (  # noqa: E402
    APPS_DIRECTORY,
    AppRoots,
    build_identity_root,
    host_repositories,
)
from app_test_plan import (  # noqa: E402
    ApplicationGraph,
    PlanError,
    load_application_graph,
)
from bounded_scheduler import (  # noqa: E402
    ScheduledTask,
    ScheduledTaskFailed,
    SchedulerError,
    SchedulerInterrupted,
    confined,
    run_tasks,
    run_bounded_probe,
)
from dependency_security_attempt import (  # noqa: E402
    ATTEMPT_REQUIRED_ENVIRONMENT,
    AttemptError,
    descriptor_clear_of_the_locator,
    inherited_attempt_descriptors,
)
from third_party_notices import check_app_directory as check_app_notices_directory  # noqa: E402
import app_standin  # noqa: E402
import app_workloads  # noqa: E402
import build_identity  # noqa: E402
from license_policy import LicensePolicyError, validate_license_policy  # noqa: E402
from rust_formatting import (  # noqa: E402
    FormattingError,
    FormattingUnit,
    run_units,
)
from wayland_protocol_policy import (  # noqa: E402
    WaylandProtocolVersionError,
    validate_wayland_protocol_versions,
)
import atomic_file


# One identifier rule for which directories below `apps/` are applications,
# for the whole repository. The catalog states it here, and
# `src/repository_apps.rs` compiles the same rule in for the compositor and
# the controller, which validate registry IDs while a session is running and
# cannot start an interpreter to ask.
MAX_APP_ID_BYTES = 48
# SeedDesk's own two replaceable processes report frame stalls under these, on
# the wire every catalog application reports on too.
RESERVED_APP_IDS = frozenset({"desktop", "mutator"})
_APP_ID = re.compile(r"[a-z0-9]+(?:-[a-z0-9]+)*\Z")


def valid_repository_app_id(identifier: str) -> bool:
    """Whether `identifier` may name one repository-native application.

    At most 48 bytes of lower-case ASCII letters and digits, in words separated
    by single hyphens, and neither of the two names SeedDesk's own desktop
    generation and Mutator report frame stalls under. The pattern admits ASCII
    alone, so a matching identifier's length is its byte count.
    """

    return (
        identifier not in RESERVED_APP_IDS
        and len(identifier) <= MAX_APP_ID_BYTES
        and _APP_ID.fullmatch(identifier) is not None
    )


CATALOG_SCHEMA = 1
# The two goals every app's own Makefile has to answer. `build` supplies a
# payload when the app is not under test; `test-all` is the app's authoritative
# gate and must both prove the app and produce that same payload.
BUILD_GOAL = "build"
TEST_ALL_GOAL = "test-all"
MAX_APPS = 48
MAX_MANIFEST_BYTES = 64 * 1024
MAX_TITLE_BYTES = 120
MAX_DESCRIPTION_BYTES = 4 * 1024
MAX_KEYWORDS = 16
MAX_KEYWORD_BYTES = 64
# Exact interface-language tags; kept in agreement with the runtime catalog
# and the locale preference chooser by the catalog harness tests.
APP_LANGUAGE_TAGS = ("en", "de", "fr", "es", "pt_BR", "it", "nl", "pl", "ru", "uk", "tr", "zh_CN", "ko", "ja")
# What one app may declare it opens: MIME types such as `image/png`, a whole
# kind such as `audio/*`, or a structured-syntax family such as
# `application/*+json`; and file-name extensions without their dot.
MAX_OPEN_TYPES = 32
# Named places inside an app the desktop may open it at; each section is the
# name the app's activation service is shown with.
MAX_PLACE_SECTION_BYTES = 64
_PLACE_SECTION = re.compile(rf"[a-z0-9-]{{1,{MAX_PLACE_SECTION_BYTES}}}\Z")
MAX_OPEN_EXTENSIONS = 16
_OPEN_TYPE = re.compile(
    r"[a-z0-9][a-z0-9!#$&^_.+-]{0,62}/(?:\*|\*\+[a-z0-9][a-z0-9!#$&^_.-]{0,30}|[a-z0-9][a-z0-9!#$&^_.+-]{0,126})\Z"
)
_OPEN_EXTENSION = re.compile(r"[a-z0-9]{1,16}\Z")
# Closed `[capabilities]` bounds; kept in agreement with `seeddesk-core` and
# `seeddesk-asset-repositories` by the catalog harness tests.
MAX_CAPABILITY_NETWORK_DOMAINS = 32
MAX_CAPABILITY_NETWORK_DOMAIN_BYTES = 253
MAX_CAPABILITY_HID_DEVICES = 16
MAX_CAPABILITY_APP_IPC = 8
MAX_CAPABILITY_APP_IPC_BYTES = 48
_CAPABILITY_KEYS = frozenset({
    "network",
    "midi",
    "recording",
    "inspect_desktop",
    "control_desktop",
    "tray",
    "hid",
    "mutator_attention",
    "keyring",
    "app_ipc",
    "host_access",
})
_CAPABILITY_DOMAIN_LABEL = re.compile(r"[a-z0-9](?:[a-z0-9-]{0,61}[a-z0-9])?\Z")
_CAPABILITY_IPV4_HEX_LABEL = re.compile(r"0x[0-9a-f]+\Z")
MAX_ICON_BYTES = 2 * 1024 * 1024
MAX_CATALOG_ICON_BYTES = 4 * 1024 * 1024
# Both bounds are sanity checks against a runaway file, not size budgets: the
# person replaced the 128 MiB per-app and 320 MiB total limits with them
# because every new built-in app (each carries the shared toolkit) kept
# pushing the total over a fixed budget. The Mutator separately draws
# attention to large valid payloads while their exact revision is actionable.
MAX_APP_ARTIFACT_BYTES = 16 * 1024 * 1024 * 1024
MAX_APP_ARTIFACTS_BYTES = 16 * 1024 * 1024 * 1024
MIN_WIDTH = 240
MAX_WIDTH = 3840
MIN_HEIGHT = 160
MAX_HEIGHT = 2160
PNG_SIGNATURE = b"\x89PNG\r\n\x1a\n"
# What the shell's own PNG reader accepts, kept here so an icon it could not
# draw is refused while the build is still running rather than when the
# generation is activated. `MAX_ICON_EDGE` is `MAX_IMAGE_EDGE` in
# `src/icon.rs`.
MAX_ICON_EDGE = 1024
PNG_CHANNELS = {0: 1, 2: 3, 3: 1, 4: 2, 6: 4}
PNG_DEPTHS = {
    0: {1, 2, 4, 8, 16},
    2: {8, 16},
    3: {1, 2, 4, 8},
    4: {8, 16},
    6: {8, 16},
}
BINARY_NAME = re.compile(r"[A-Za-z0-9][A-Za-z0-9._-]{0,63}\Z")
MANIFEST_KEYS = {
    "schema",
    "id",
    "title",
    "description",
    "keywords",
    "binary",
    "width",
    "height",
    "icon",
    "background",
    "open_path",
    "command_argv",
    "xwayland",
    "type_ahead",
    "noninteractive",
    "unlisted",
    "opens",
    "locales",
    "places",
    "capabilities",
}
# The manifest keys an app may leave out. Everything else is required, so a
# manifest that forgets one is a mistake caught here rather than a catalog
# entry with a hole in it.
OPTIONAL_MANIFEST_KEYS = {
    "icon",
    "background",
    "open_path",
    "command_argv",
    "xwayland",
    "type_ahead",
    "noninteractive",
    "unlisted",
    "opens",
    "locales",
    "places",
    "capabilities",
}
CATALOG_SCHEMA_VERSION = 12
CATALOG_BINARY = "seeddesk-app-catalog"
RELEASE_APP_PREFIX = "seeddesk-app-"
BUNDLE_APP_PREFIX = "app-"
# An app-only gate emits its changed-app delta in a location no complete or
# diagnostic build writes, so a later `make vm-build` cannot replace the
# accepted input to direct preview activation.
PREVIEW_CATALOG_TARGET = "seeddesk-app-preview-catalog"
# Below it, one catalog per build the changed apps come from, `<build>.json`,
# each naming its build and exactly that build's apps: SeedDesk's own apps
# build under SeedDesk's commit and an asset repository's under its own, and one
# preview of apps of several builds holds each app to its own build's
# catalog (`seeddeskctl activate-app-builds`).
PREVIEW_BUILD_CATALOGS = "builds"
# A `make vm-build` of an app-only range writes its own changed-app delta, for
# the broker to compose a diagnostic VM bundle over the chat's copied
# canonical runtime, in a location of its own for the same reason.
LAB_CATALOG_TARGET = "seeddesk-app-lab-catalog"
# The stand-in a focused VM diagnostic stages for an application its selected
# case did not declare, and where it is compiled from and to: `app_standin`,
# which every VM run also uses for the applications its cases do not declare.
FOCUSED_VM_STANDIN_SOURCE = app_standin.SOURCE
FOCUSED_VM_STANDIN_TARGET = app_standin.TARGET
FOCUSED_VM_STANDIN_BINARY = app_standin.BINARY
# A coordinated catalog check formats an app immediately before invoking its
# literal `make test-all`.  The app's nested Cargo wrapper consumes this pipe
# receipt instead of running the Makefile's `cargo fmt --all` a second time.
# It is deliberately an inherited one-shot descriptor rather than a caller-set
# environment switch or a durable stamp: only this process can issue it, and it
# is issued only after both shared and app-owned formatting have succeeded.
APP_FORMAT_RECEIPT_VERSION = "seeddesk-app-format-v1"
APP_SHARED_TEST_RECEIPT_VERSION = "seeddesk-app-shared-tests-release-v2"
MAX_CARGO_PACKAGES_PER_TREE = 128
MAX_APP_GATE_JOBS = 4
MAX_APP_CARGO_JOBS = 64
SHARED_APP_TARGET = "seeddesk-app-shared-target"
BUILD_ID_ARGUMENT = "--seeddesk-build-id"
BUILD_ID_PROBE_TIMEOUT_SECONDS = 30.0
MAX_BUILD_ID_BYTES = 256
CARGO_PACKAGE_NAME = re.compile(r"[A-Za-z0-9][A-Za-z0-9_.-]{0,127}\Z")
SHA256 = re.compile(r"[0-9a-f]{64}\Z")
SHARED_TEST_DECISION_COALESCED = "coalesced"
SHARED_TEST_DECISION_PER_APP = "per_app"
SHARED_TEST_SKIP_SINGLE_CONSUMER = "single_consumer"
SHARED_TEST_SKIP_DIFFERENT_IDENTITY = "different_resolved_identity"
SHARED_TEST_SKIP_IDENTITY_UNAVAILABLE = "identity_resolution_unavailable"
SHARED_TEST_SKIP_INCOMPLETE_GRAPHS = "incomplete_application_graphs"
SHARED_TEST_SKIP_INVALID_IDENTITY = "invalid_resolved_identity"
SHARED_TEST_SKIP_SOURCE_CONFLICT = "source_identity_conflict"
SHARED_TEST_SKIP_NO_SHARED_TESTS = "no_shared_package_tests"
MEMFD_REQUIRED_SEALS = (
    getattr(fcntl, "F_SEAL_SEAL", 0x0001)
    | getattr(fcntl, "F_SEAL_SHRINK", 0x0002)
    | getattr(fcntl, "F_SEAL_GROW", 0x0004)
    | getattr(fcntl, "F_SEAL_WRITE", 0x0008)
)


class CatalogError(RuntimeError):
    """A repository app does not satisfy the catalog contract."""


@dataclass(frozen=True)
class App:
    identifier: str
    title: str
    description: str
    keywords: tuple[str, ...]
    locales: dict[str, dict[str, object]]
    binary: str
    width: int
    height: int
    icon: str | None
    background: bool
    open_path: bool
    command_argv: bool
    xwayland: bool
    type_ahead: bool
    noninteractive: bool
    unlisted: bool
    open_types: tuple[str, ...]
    open_extensions: tuple[str, ...]
    directory: Path
    cargo_manifest: Path
    places: tuple[dict[str, object], ...] = ()
    capabilities: dict[str, object] | None = None


@dataclass(frozen=True)
class CargoPackage:
    name: str
    manifest: Path


@dataclass(frozen=True)
class SharedTestCoalescingGroup:
    """One exact shared-package identity and its selected full-gate consumers."""

    package: str
    fingerprint: str
    manifest: Path
    consumers: tuple[str, ...]
    decision: str
    skip_reason: str | None = None


@dataclass(frozen=True)
class SharedTestCoalescingPlan:
    """Optional execution sharing which cannot alter an application contract."""

    selected_applications: tuple[str, ...]
    resolved_application_count: int
    groups: tuple[SharedTestCoalescingGroup, ...]
    global_skip_reason: str | None = None
    global_skip_detail: str | None = None

    @property
    def coalesced_groups(self) -> tuple[SharedTestCoalescingGroup, ...]:
        return tuple(
            group
            for group in self.groups
            if group.decision == SHARED_TEST_DECISION_COALESCED
        )

    @property
    def proven_shared_tests(self) -> dict[str, tuple[str, ...]]:
        proven: dict[str, list[str]] = {
            identifier: [] for identifier in self.selected_applications
        }
        for group in self.coalesced_groups:
            for identifier in group.consumers:
                proven[identifier].append(group.package)
        return {
            identifier: tuple(sorted(set(packages)))
            for identifier, packages in proven.items()
        }


def _metadata(path: Path, label: str) -> os.stat_result:
    try:
        metadata = path.lstat()
    except OSError as error:
        raise CatalogError(f"cannot inspect {label} {path}: {error}") from error
    if stat.S_ISLNK(metadata.st_mode):
        raise CatalogError(f"{label} {path} must not be a symbolic link")
    return metadata


def _regular_bytes(path: Path, limit: int, label: str) -> bytes:
    metadata = _metadata(path, label)
    if not stat.S_ISREG(metadata.st_mode):
        raise CatalogError(f"{label} {path} must be a regular file")
    if metadata.st_size > limit:
        raise CatalogError(f"{label} {path} exceeds its {limit}-byte limit")
    try:
        return path.read_bytes()
    except OSError as error:
        raise CatalogError(f"cannot read {label} {path}: {error}") from error


def _toml(path: Path, limit: int, label: str) -> dict[str, object]:
    raw = _regular_bytes(path, limit, label)
    try:
        decoded = raw.decode("utf-8")
    except UnicodeDecodeError as error:
        raise CatalogError(f"{label} {path} is not UTF-8") from error
    try:
        value = tomllib.loads(decoded)
    except tomllib.TOMLDecodeError as error:
        raise CatalogError(f"cannot parse {label} {path}: {error}") from error
    if not isinstance(value, dict):
        raise CatalogError(f"{label} {path} is not a TOML table")
    return value


def _text(value: object, field: str, maximum: int) -> str:
    if not isinstance(value, str):
        raise CatalogError(f"app field {field!r} must be text")
    if value != value.strip() or not value:
        raise CatalogError(f"app field {field!r} must be non-empty and have no outer whitespace")
    if any(ord(character) < 0x20 or ord(character) == 0x7F for character in value):
        raise CatalogError(f"app field {field!r} must be one printable line")
    if len(value.encode("utf-8")) > maximum:
        raise CatalogError(f"app field {field!r} exceeds its {maximum}-byte limit")
    return value


def _integer(value: object, field: str, minimum: int, maximum: int) -> int:
    if isinstance(value, bool) or not isinstance(value, int):
        raise CatalogError(f"app field {field!r} must be an integer")
    if not minimum <= value <= maximum:
        raise CatalogError(
            f"app field {field!r} must be between {minimum} and {maximum}"
        )
    return value


# The names the desktop's own programs carry in Start, which no app takes in
# any language, ignoring letter case: `seeddesk-core`'s `OWN_PROGRAM_TITLES`.
OWN_PROGRAM_TITLES = ("Terminal", "Mutator")

# Default-ignorable code points (Unicode's Default_Ignorable_Code_Point), which
# Python's `unicodedata` does not name; most are format characters as well.
DEFAULT_IGNORABLE = (
    (0x00AD, 0x00AD), (0x034F, 0x034F), (0x061C, 0x061C), (0x115F, 0x1160),
    (0x17B4, 0x17B5), (0x180B, 0x180F), (0x200B, 0x200F), (0x202A, 0x202E),
    (0x2060, 0x206F), (0x3164, 0x3164), (0xFE00, 0xFE0F), (0xFEFF, 0xFEFF),
    (0xFFA0, 0xFFA0), (0xFFF0, 0xFFF8), (0x1BCA0, 0x1BCA3), (0x1D173, 0x1D17A),
    (0xE0000, 0xE0FFF),
)


def invisible(character: str) -> bool:
    """Whether a title may not hold `character`: it draws nothing, or changes
    how the text around it reads, so a title holding it could pass for another
    app's. Format characters, line and paragraph separators, every space but
    U+0020 and the default-ignorable code points, bidirectional controls among
    them. SeedDesk's Rust readers keep the same set as a range table, which
    `tests/vm/test_app_catalog.py` holds to this function."""

    category = unicodedata.category(character)
    code = ord(character)
    return (
        category in ("Cf", "Zl", "Zp")
        or (category == "Zs" and code != 0x20)
        or any(low <= code <= high for low, high in DEFAULT_IGNORABLE)
    )


def _title(value: object, field: str, maximum: int, *, printable: bool = True) -> str:
    result = _printable(value, field, maximum) if printable else _text(value, field, maximum)
    if any(invisible(character) for character in result):
        raise CatalogError(
            f"app field {field!r} holds an invisible character or one that changes the direction of the text"
        )
    return result


def _printable(value: object, field: str, maximum: int) -> str:
    result = _text(value, field, maximum)
    if any(0x80 <= ord(character) <= 0x9F for character in result):
        raise CatalogError(f"app field {field!r} must be one printable line")
    return result


def _place_keywords(value: object, field: str) -> list[str]:
    if not isinstance(value, list) or len(value) > MAX_KEYWORDS:
        raise CatalogError(f"app field {field!r} must be an array of at most {MAX_KEYWORDS} strings")
    keywords = [
        _printable(keyword, f"{field}[{index}]", MAX_KEYWORD_BYTES)
        for index, keyword in enumerate(value)
    ]
    if len({keyword.lower() for keyword in keywords}) != len(keywords):
        raise CatalogError(f"app field {field!r} repeats a search keyword")
    return keywords


def _places(value: object) -> tuple[dict[str, object], ...]:
    """The named places an app declares, in the catalog's own shape."""
    if not isinstance(value, list):
        raise CatalogError("app field 'places' must be an array of tables")
    places: list[dict[str, object]] = []
    sections: set[str] = set()
    for index, fields in enumerate(value):
        label = f"places[{index}]"
        if not isinstance(fields, dict) or set(fields) - {"section", "title", "keywords", "locales"}:
            raise CatalogError(f"app field {label!r} admits only section, title, keywords and locales")
        section = fields.get("section")
        if not isinstance(section, str) or not _PLACE_SECTION.match(section):
            raise CatalogError(f"app field '{label}.section' must be 1 to {MAX_PLACE_SECTION_BYTES} of a-z, 0-9 and -")
        if section in sections:
            raise CatalogError(f"app repeats the place {section!r}")
        sections.add(section)
        place: dict[str, object] = {
            "section": section,
            "title": _title(fields.get("title"), f"{label}.title", MAX_TITLE_BYTES),
        }
        keywords = _place_keywords(fields.get("keywords", []), f"{label}.keywords")
        if keywords:
            place["keywords"] = keywords
        raw_locales = fields.get("locales", {})
        if not isinstance(raw_locales, dict):
            raise CatalogError(f"app field '{label}.locales' must be a language-keyed table")
        locales: dict[str, dict[str, object]] = {}
        for language, localized in sorted(raw_locales.items()):
            if language not in APP_LANGUAGE_TAGS:
                raise CatalogError(f"app place locale {language!r} is not a supported interface language tag")
            if not isinstance(localized, dict) or set(localized) - {"title", "keywords"}:
                raise CatalogError(f"app place locale {language!r} admits only title and keywords")
            entry: dict[str, object] = {}
            if "title" in localized:
                entry["title"] = _title(
                    localized["title"], f"{label}.locales.{language}.title", MAX_TITLE_BYTES
                )
            aliases = _place_keywords(
                localized.get("keywords", []), f"{label}.locales.{language}.keywords"
            )
            if aliases:
                entry["keywords"] = aliases
            locales[language] = entry
        if locales:
            place["locales"] = locales
        places.append(place)
    return tuple(places)


def _locales(value: object) -> dict[str, dict[str, object]]:
    if not isinstance(value, dict):
        raise CatalogError("app field 'locales' must be a language-keyed table")
    result: dict[str, dict[str, object]] = {}

    def text(value: object, field: str, maximum: int) -> str:
        result = _text(value, field, maximum)
        if any(0x80 <= ord(character) <= 0x9F for character in result):
            raise CatalogError(f"app field {field!r} must be one printable line")
        return result

    for language, fields in sorted(value.items()):
        if language not in APP_LANGUAGE_TAGS:
            raise CatalogError(f"app locale {language!r} is not a supported interface language tag")
        if not isinstance(fields, dict) or set(fields) - {"title", "description", "keywords"}:
            raise CatalogError(f"app locale {language!r} admits only title, description and keywords")
        localized: dict[str, object] = {}
        for name, maximum in (("title", MAX_TITLE_BYTES), ("description", MAX_DESCRIPTION_BYTES)):
            if name in fields:
                field = f"locales.{language}.{name}"
                localized[name] = _title(fields[name], field, maximum) if name == "title" else text(fields[name], field, maximum)
        if "keywords" in fields:
            keywords = fields["keywords"]
            if not isinstance(keywords, list) or len(keywords) > MAX_KEYWORDS:
                raise CatalogError(f"app locale {language!r} keywords must be an array of at most {MAX_KEYWORDS} strings")
            aliases = [
                text(keyword, f"locales.{language}.keywords[{index}]", MAX_KEYWORD_BYTES)
                for index, keyword in enumerate(keywords)
            ]
            if len({keyword.lower() for keyword in aliases}) != len(aliases):
                raise CatalogError(f"app locale {language!r} repeats a search keyword")
            if aliases:
                localized["keywords"] = aliases
        result[language] = localized
    return result


def _png_header(identifier: str, data: bytes) -> tuple[int, int, int, int]:
    """The width, height, depth, and colour type an icon states, checked."""
    if len(data) != 13:
        raise CatalogError(f"app {identifier!r} icon has a {len(data)}-byte header chunk")
    width = int.from_bytes(data[0:4], "big")
    height = int.from_bytes(data[4:8], "big")
    depth, colour_type, compression, filtering, interlace = data[8:13]
    if not 0 < width <= MAX_ICON_EDGE or not 0 < height <= MAX_ICON_EDGE:
        raise CatalogError(
            f"app {identifier!r} icon is {width}x{height}, outside the sizes the shell draws"
        )
    if compression != 0 or filtering != 0:
        raise CatalogError(
            f"app {identifier!r} icon names a compression or filter method that does not exist"
        )
    if interlace != 0:
        raise CatalogError(f"app {identifier!r} icon is interlaced, which the shell does not read")
    if depth not in PNG_DEPTHS.get(colour_type, set()):
        raise CatalogError(
            f"app {identifier!r} icon is a {depth}-bit colour type {colour_type} the shell cannot read"
        )
    return width, height, depth, colour_type


def _decodable_icon(identifier: str, data: bytes) -> None:
    """Refuse an icon the shell would fail to decode.

    A PNG signature says only that a file means to be an image. The desktop
    decodes every catalog icon before it takes a generation, so an icon that
    cannot be decoded rejects the whole generation at activation — far too late
    to be told about it. This walks the same chunks that reader walks and fails
    here instead.
    """
    if not data.startswith(PNG_SIGNATURE):
        raise CatalogError(f"app {identifier!r} icon is not a PNG file")
    position = len(PNG_SIGNATURE)
    header: tuple[int, int, int, int] | None = None
    palette = 0
    compressed = bytearray()
    while position + 8 <= len(data):
        length = int.from_bytes(data[position : position + 4], "big")
        kind = data[position + 4 : position + 8]
        start = position + 8
        end = start + length
        if end + 4 > len(data):
            raise CatalogError(f"app {identifier!r} icon has a chunk reaching past its end")
        chunk = data[start:end]
        stated = int.from_bytes(data[end : end + 4], "big")
        if zlib.crc32(kind + chunk) != stated:
            raise CatalogError(
                f"app {identifier!r} icon has a corrupt {kind.decode('ascii', 'replace')} chunk"
            )
        if kind == b"IHDR":
            header = _png_header(identifier, chunk)
        elif kind == b"PLTE":
            palette = len(chunk) // 3
        elif kind == b"IDAT":
            compressed += chunk
        elif kind == b"IEND":
            break
        position = end + 4
    if header is None:
        raise CatalogError(f"app {identifier!r} icon carries no header chunk")
    if not compressed:
        raise CatalogError(f"app {identifier!r} icon carries no image data")
    width, height, depth, colour_type = header
    if colour_type == 3 and palette == 0:
        raise CatalogError(f"app {identifier!r} icon is paletted and carries no palette")
    row_bytes = (width * PNG_CHANNELS[colour_type] * depth + 7) // 8
    expected = (row_bytes + 1) * height
    try:
        inflater = zlib.decompressobj()
        raw = inflater.decompress(bytes(compressed), max_length=expected + 1)
    except zlib.error as error:
        raise CatalogError(f"app {identifier!r} icon image data does not decompress: {error}") from error
    if len(raw) != expected:
        raise CatalogError(
            f"app {identifier!r} icon holds {len(raw)} bytes of image, not the {expected} its size states"
        )
    if not inflater.eof:
        raise CatalogError(f"app {identifier!r} icon image data does not reach the end of its compressed stream")
    for row in range(height):
        method = raw[row * (row_bytes + 1)]
        if method > 4:
            raise CatalogError(f"app {identifier!r} icon row {row} names filter {method}")


def _declared_cargo_binaries(cargo: dict[str, object]) -> set[str]:
    declared: set[str] = set()
    package = cargo.get("package")
    if isinstance(package, dict) and isinstance(package.get("name"), str):
        declared.add(package["name"])
    binaries = cargo.get("bin", [])
    if isinstance(binaries, list):
        for binary in binaries:
            if isinstance(binary, dict) and isinstance(binary.get("name"), str):
                declared.add(binary["name"])
    return declared


def _parse_app(directory: Path) -> App:
    identifier = directory.name
    if identifier in RESERVED_APP_IDS:
        raise CatalogError(
            f"app directory {directory} takes the name SeedDesk's own {identifier} reports"
            " its frames under; choose another identifier"
        )
    if not valid_repository_app_id(identifier):
        raise CatalogError(
            f"app directory {directory} must be at most 48 bytes of lower-case ASCII"
            " words separated by single hyphens"
        )
    if f"{RELEASE_APP_PREFIX}{identifier}" == CATALOG_BINARY:
        raise CatalogError(
            f"app identifier {identifier!r} collides with SeedDesk's catalog artifact"
        )

    # Cargo may otherwise follow a source or asset symlink out of the app
    # directory. An accepted app is a complete repository input, so every
    # entry below it must be an ordinary directory or regular file in place.
    # Its own `target` is the one exception: that is where the app's Makefile
    # writes when it is run by hand, and build output is not a repository
    # input — the gate points every app's Cargo output somewhere else entirely.
    build_output_only = False
    for walked, directories, files in os.walk(directory, followlinks=False):
        if Path(walked) == directory:
            build_output_only = not files and directories == ["target"]
            if "target" in directories:
                directories.remove("target")
        for name in [*directories, *files]:
            entry = Path(walked) / name
            metadata = _metadata(entry, "app tree entry")
            if not (stat.S_ISDIR(metadata.st_mode) or stat.S_ISREG(metadata.st_mode)):
                raise CatalogError(
                    f"app tree entry {entry} must be a regular file or real directory"
                )

    # Removing an app deletes every file below it that the repository tracks,
    # but Git leaves the directory itself standing whenever a hand-run `target`
    # is still in it. That residue is ignored, so `git status` reads clean and
    # a gate — which validates a worktree of tracked content — never sees it;
    # only a checkout that once built the app by hand still holds the
    # directory, and it fails here. Say so, rather than reporting a manifest
    # nobody is meant to write.
    if build_output_only:
        raise CatalogError(
            f"app directory {directory} holds nothing but build output from its"
            " own Makefile, which is what a removed app leaves behind in a"
            " checkout that once built it by hand; delete the directory"
        )

    manifest_path = directory / "seeddesk-app.toml"
    manifest = _toml(manifest_path, MAX_MANIFEST_BYTES, "SeedDesk app manifest")
    unexpected = set(manifest) - MANIFEST_KEYS
    missing = (MANIFEST_KEYS - OPTIONAL_MANIFEST_KEYS) - set(manifest)
    if unexpected:
        raise CatalogError(
            f"app {identifier!r} manifest contains unknown fields {sorted(unexpected)!r}"
        )
    if missing:
        raise CatalogError(
            f"app {identifier!r} manifest omits required fields {sorted(missing)!r}"
        )
    if manifest["schema"] != CATALOG_SCHEMA or isinstance(manifest["schema"], bool):
        raise CatalogError(
            f"app {identifier!r} manifest schema must be exactly {CATALOG_SCHEMA}"
        )
    stated_id = _text(manifest["id"], "id", 48)
    if stated_id != identifier:
        raise CatalogError(
            f"app manifest id {stated_id!r} must equal its directory name {identifier!r}"
        )
    title = _title(manifest["title"], "title", MAX_TITLE_BYTES, printable=False)
    description = _text(
        manifest["description"], "description", MAX_DESCRIPTION_BYTES
    )
    binary = _text(manifest["binary"], "binary", 64)
    if not BINARY_NAME.fullmatch(binary) or binary in {".", ".."}:
        raise CatalogError(f"app {identifier!r} binary name {binary!r} is invalid")
    width = _integer(manifest["width"], "width", MIN_WIDTH, MAX_WIDTH)
    height = _integer(manifest["height"], "height", MIN_HEIGHT, MAX_HEIGHT)

    raw_keywords = manifest["keywords"]
    if not isinstance(raw_keywords, list) or len(raw_keywords) > MAX_KEYWORDS:
        raise CatalogError(
            f"app {identifier!r} keywords must be an array of at most {MAX_KEYWORDS} strings"
        )
    keywords = tuple(
        _text(keyword, f"keywords[{index}]", MAX_KEYWORD_BYTES)
        for index, keyword in enumerate(raw_keywords)
    )
    if len({keyword.casefold() for keyword in keywords}) != len(keywords):
        raise CatalogError(f"app {identifier!r} repeats a search keyword")
    locales = _locales(manifest.get("locales", {}))
    places = _places(manifest.get("places", []))
    for shown in (title, *(localized["title"] for localized in locales.values() if "title" in localized)):
        if shown.casefold() in {own.casefold() for own in OWN_PROGRAM_TITLES}:
            raise CatalogError(
                f"app {identifier!r} takes the title {shown!r}, the name of one of the desktop's own programs"
            )

    background = manifest.get("background", False)
    if not isinstance(background, bool):
        raise CatalogError(
            f"app {identifier!r} field 'background' must be true or false"
        )
    open_path = manifest.get("open_path", False)
    if not isinstance(open_path, bool):
        raise CatalogError(
            f"app {identifier!r} field 'open_path' must be true or false"
        )
    command_argv = manifest.get("command_argv", False)
    if not isinstance(command_argv, bool):
        raise CatalogError(
            f"app {identifier!r} field 'command_argv' must be true or false"
        )
    xwayland = manifest.get("xwayland", False)
    if not isinstance(xwayland, bool):
        raise CatalogError(
            f"app {identifier!r} field 'xwayland' must be true or false"
        )
    # Typing kept for a window that does not exist yet is delivered to the
    # first window the launch opens, so only the app itself can say that its
    # first window is where typing belongs.
    type_ahead = manifest.get("type_ahead", False)
    if not isinstance(type_ahead, bool):
        raise CatalogError(
            f"app {identifier!r} field 'type_ahead' must be true or false"
        )
    # An app with no window still declares a size and an icon, because the
    # entry is a catalog record rather than a window; what it may not do is
    # also claim the capabilities only a window has.
    noninteractive = manifest.get("noninteractive", False)
    if not isinstance(noninteractive, bool):
        raise CatalogError(
            f"app {identifier!r} field 'noninteractive' must be true or false"
        )
    if noninteractive and (open_path or command_argv or xwayland or type_ahead):
        raise CatalogError(
            f"app {identifier!r} opens no window, so it declares no window capability"
        )

    # An app nobody is offered: still in the catalog and still started by its
    # name, but in no menu, search or open-with list. It is for programs
    # SeedDesk's own checks start, never for something a person opens.
    unlisted = manifest.get("unlisted", False)
    if not isinstance(unlisted, bool):
        raise CatalogError(
            f"app {identifier!r} field 'unlisted' must be true or false"
        )
    open_types, open_extensions = _opens(identifier, manifest.get("opens"), open_path)
    capabilities = _capabilities(identifier, manifest.get("capabilities"))

    icon_value = manifest.get("icon")
    icon = None
    if icon_value is not None:
        icon = _text(icon_value, "icon", 128)
        if Path(icon).name != icon or icon in {".", ".."} or not icon.endswith(".png"):
            raise CatalogError(
                f"app {identifier!r} icon must be one PNG filename inside its app directory"
            )
        icon_bytes = _regular_bytes(directory / icon, MAX_ICON_BYTES, "app icon")
        _decodable_icon(identifier, icon_bytes)

    # An app is built and tested by its own Makefile, so that Makefile is as
    # required as the manifest: without it there is nothing this repository
    # could ask the app to do.
    makefile = directory / "Makefile"
    if not os.path.lexists(makefile):
        raise CatalogError(
            f"app {identifier!r} must carry its own Makefile at {makefile}"
        )
    if not stat.S_ISREG(_metadata(makefile, "app Makefile").st_mode):
        raise CatalogError(
            f"app {identifier!r} must carry its own Makefile at {makefile}"
        )
    cargo_manifest = directory / "Cargo.toml"
    cargo = _toml(cargo_manifest, MAX_MANIFEST_BYTES, "app Cargo manifest")
    _own_cargo_workspace(identifier, directory, cargo)
    _regular_bytes(directory / "Cargo.lock", MAX_ICON_BYTES, "app Cargo lockfile")
    if binary not in _declared_cargo_binaries(cargo):
        raise CatalogError(
            f"app {identifier!r} binary {binary!r} is not declared by its Cargo.toml"
        )
    return App(
        identifier=identifier,
        title=title,
        description=description,
        keywords=keywords,
        locales=locales,
        places=places,
        binary=binary,
        width=width,
        height=height,
        icon=icon,
        background=background,
        open_path=open_path,
        command_argv=command_argv,
        xwayland=xwayland,
        type_ahead=type_ahead,
        noninteractive=noninteractive,
        unlisted=unlisted,
        open_types=open_types,
        open_extensions=open_extensions,
        directory=directory,
        cargo_manifest=cargo_manifest,
        capabilities=capabilities,
    )


def _own_cargo_workspace(identifier: str, directory: Path, cargo: dict) -> None:
    """Refuse an app that is not its own Cargo workspace.

    Cargo looks for a workspace in the folders above a package, and a
    workspace can change how all of its members build. Each app is built on its
    own, from its own folder, so its `Cargo.toml` declares its own `[workspace]`,
    names no other with `package.workspace`, and the folder holding the apps
    has no `Cargo.toml` or `Cargo.lock` of its own.
    """

    package = cargo.get("package")
    if not isinstance(cargo.get("workspace"), dict) or (isinstance(package, dict) and "workspace" in package):
        raise CatalogError(
            f"app {identifier!r} must be its own Cargo workspace: its Cargo.toml declares"
            " [workspace] and sets no package.workspace"
        )
    for name in ("Cargo.toml", "Cargo.lock"):
        if os.path.lexists(directory.parent / name):
            raise CatalogError(
                f"app {identifier!r} lies beside {directory.parent / name}; each app is its own"
                " Cargo workspace, so the folder holding the apps has no Cargo.toml or Cargo.lock"
            )


def _apps_directory(root: Path) -> Path | None:
    apps_directory = root.resolve() / APPS_DIRECTORY
    try:
        metadata = apps_directory.lstat()
    except FileNotFoundError:
        return None
    except OSError as error:
        raise CatalogError(f"cannot inspect app catalog {apps_directory}: {error}") from error
    if stat.S_ISLNK(metadata.st_mode) or not stat.S_ISDIR(metadata.st_mode):
        raise CatalogError(f"app catalog {apps_directory} must be a real directory")
    return apps_directory


def _opens(identifier: str, value: object, open_path: bool) -> tuple[tuple[str, ...], tuple[str, ...]]:
    """The file kinds an app declares it opens, validated.

    This is how the desktop knows which app a file opens with when nobody has
    chosen one: an app states it about itself, so the desktop names no app.
    """

    if value is None:
        return (), ()
    if not isinstance(value, dict) or not set(value) <= {"types", "extensions"}:
        raise CatalogError(
            f"app {identifier!r} field 'opens' must be a table of 'types' and 'extensions'"
        )
    if not open_path:
        raise CatalogError(
            f"app {identifier!r} declares files it opens, so it must accept one with open_path = true"
        )
    declared: list[tuple[str, ...]] = []
    for key, limit, pattern in (
        ("types", MAX_OPEN_TYPES, _OPEN_TYPE),
        ("extensions", MAX_OPEN_EXTENSIONS, _OPEN_EXTENSION),
    ):
        entries = value.get(key, [])
        if (
            not isinstance(entries, list)
            or len(entries) > limit
            or not all(isinstance(entry, str) and pattern.fullmatch(entry) for entry in entries)
        ):
            raise CatalogError(
                f"app {identifier!r} opens.{key} must be at most {limit} lower-case "
                + ("MIME types" if key == "types" else "extensions without their dot")
            )
        if len(set(entries)) != len(entries):
            raise CatalogError(f"app {identifier!r} repeats an entry of opens.{key}")
        declared.append(tuple(entries))
    if not any(declared):
        raise CatalogError(f"app {identifier!r} declares an empty 'opens' table")
    return declared[0], declared[1]


def valid_capability_network_domain(domain: str) -> bool:
    """Whether `domain` is a valid lowercase ASCII DNS hostname for `[capabilities.network]`."""

    if not domain or len(domain) > MAX_CAPABILITY_NETWORK_DOMAIN_BYTES or not domain.isascii():
        return False
    labels = domain.split(".")
    if len(labels) < 2:
        return False
    if not all(_CAPABILITY_DOMAIN_LABEL.fullmatch(label) is not None for label in labels):
        return False
    if labels[-1].isdigit():
        return False
    if all(label.isdigit() or _CAPABILITY_IPV4_HEX_LABEL.fullmatch(label) is not None for label in labels):
        return False
    return True


def valid_capability_app_ipc(channel: str) -> bool:
    """Whether `channel` is a valid lowercase ASCII identifier for `[capabilities.app_ipc]`."""

    return (
        bool(channel)
        and len(channel) <= MAX_CAPABILITY_APP_IPC_BYTES
        and _APP_ID.fullmatch(channel) is not None
    )


def _capabilities(identifier: str, value: object) -> dict[str, object] | None:
    """Validate the closed `[capabilities]` manifest table.

    Returns `None` when all capabilities equal the minimal offline
    defaults (so the catalog omits `"capabilities"`), and otherwise returns the
    canonical schema-12 JSON dict.
    """

    if value is None:
        return None
    if not isinstance(value, dict):
        raise CatalogError(f"app {identifier!r} field 'capabilities' must be a table")
    unexpected = set(value) - _CAPABILITY_KEYS
    if unexpected:
        raise CatalogError(
            f"app {identifier!r} capabilities contains unknown fields {sorted(unexpected)!r}"
        )

    raw_network = value.get("network", "none")
    if isinstance(raw_network, str):
        if raw_network == "none":
            network: dict[str, object] = {"mode": "none"}
        elif raw_network == "internet":
            network = {"mode": "internet"}
        else:
            raise CatalogError(
                f"app {identifier!r} field 'capabilities.network' must be 'none', 'internet', or a table with 'domains'"
            )
    elif isinstance(raw_network, dict):
        if set(raw_network) != {"domains"}:
            raise CatalogError(
                f"app {identifier!r} field 'capabilities.network' table admits only 'domains'"
            )
        raw_domains = raw_network["domains"]
        if not isinstance(raw_domains, list) or not (1 <= len(raw_domains) <= MAX_CAPABILITY_NETWORK_DOMAINS):
            raise CatalogError(
                f"app {identifier!r} field 'capabilities.network.domains' must be an array of 1 to "
                f"{MAX_CAPABILITY_NETWORK_DOMAINS} hostnames"
            )
        seen_domains: set[str] = set()
        for index, domain in enumerate(raw_domains):
            if not isinstance(domain, str) or not valid_capability_network_domain(domain):
                raise CatalogError(
                    f"app {identifier!r} field 'capabilities.network.domains[{index}]' must be a valid "
                    "lowercase ASCII DNS hostname"
                )
            if domain in seen_domains:
                raise CatalogError(
                    f"app {identifier!r} repeats capabilities.network domain {domain!r}"
                )
            seen_domains.add(domain)
        network = {"mode": "domains", "domains": sorted(seen_domains)}
    else:
        raise CatalogError(
            f"app {identifier!r} field 'capabilities.network' must be 'none', 'internet', or a table with 'domains'"
        )

    flags: dict[str, bool] = {}
    for key in ("midi", "recording", "inspect_desktop", "control_desktop", "tray", "mutator_attention", "keyring", "host_access"):
        raw_flag = value.get(key, False)
        if not isinstance(raw_flag, bool):
            raise CatalogError(
                f"app {identifier!r} field 'capabilities.{key}' must be true or false"
            )
        flags[key] = raw_flag

    raw_hid = value.get("hid", [])
    if not isinstance(raw_hid, list) or len(raw_hid) > MAX_CAPABILITY_HID_DEVICES:
        raise CatalogError(
            f"app {identifier!r} field 'capabilities.hid' must be an array of at most "
            f"{MAX_CAPABILITY_HID_DEVICES} tables"
        )
    seen_hid: set[tuple[int, int]] = set()
    for index, device in enumerate(raw_hid):
        if not isinstance(device, dict) or set(device) != {"vendor", "product"}:
            raise CatalogError(
                f"app {identifier!r} field 'capabilities.hid[{index}]' admits only integer 'vendor' and 'product'"
            )
        vendor = _integer(device["vendor"], f"capabilities.hid[{index}].vendor", 1, 0xFFFF)
        product = _integer(device["product"], f"capabilities.hid[{index}].product", 1, 0xFFFF)
        pair = (vendor, product)
        if pair in seen_hid:
            raise CatalogError(
                f"app {identifier!r} repeats capabilities.hid device {vendor:#06x}:{product:#06x}"
            )
        seen_hid.add(pair)
    hid = [{"vendor": vendor, "product": product} for vendor, product in sorted(seen_hid)]

    raw_ipc = value.get("app_ipc", [])
    if not isinstance(raw_ipc, list) or len(raw_ipc) > MAX_CAPABILITY_APP_IPC:
        raise CatalogError(
            f"app {identifier!r} field 'capabilities.app_ipc' must be an array of at most "
            f"{MAX_CAPABILITY_APP_IPC} identifiers"
        )
    seen_ipc: set[str] = set()
    for index, channel in enumerate(raw_ipc):
        if not isinstance(channel, str) or not valid_capability_app_ipc(channel):
            raise CatalogError(
                f"app {identifier!r} field 'capabilities.app_ipc[{index}]' must be a valid lowercase "
                f"ASCII identifier of at most {MAX_CAPABILITY_APP_IPC_BYTES} bytes"
            )
        if channel in seen_ipc:
            raise CatalogError(
                f"app {identifier!r} repeats capabilities.app_ipc entry {channel!r}"
            )
        seen_ipc.add(channel)
    app_ipc = sorted(seen_ipc)

    if (
        network == {"mode": "none"}
        and not flags["midi"]
        and not flags["recording"]
        and not flags["inspect_desktop"]
        and not flags["control_desktop"]
        and not flags["tray"]
        and not hid
        and not flags["mutator_attention"]
        and not flags["keyring"]
        and not app_ipc
        and not flags["host_access"]
    ):
        return None
    result: dict[str, object] = {
        "network": network,
        "midi": flags["midi"],
        "mutator_attention": flags["mutator_attention"],
        "keyring": flags["keyring"],
        "host_access": flags["host_access"],
    }
    # Written only when declared, as the broker writes it.
    for flag in ("recording", "inspect_desktop", "control_desktop", "tray"):
        if flags[flag]:
            result[flag] = True
    if hid:
        result["hid"] = hid
    if app_ipc:
        result["app_ipc"] = app_ipc
    return result


def read_app(directory: Path) -> App:
    """The one app in `directory`, its catalog entry checked on its own: its
    manifest and the icon it names, the binary its Cargo manifest declares,
    its Makefile and lockfile, and a tree of regular files. What only a
    comparison with other apps can find is `effective_apps`'."""

    return _parse_app(directory)


def _refuse_shared(apps: tuple[App, ...], layer: str) -> None:
    """No two apps of one layer claim the same identity or file kind."""

    identifiers: dict[str, App] = {}
    for app in apps:
        if app.identifier in identifiers:
            raise CatalogError(f"two {layer}apps take the identity {app.identifier!r}")
        identifiers[app.identifier] = app
    # Which app a file opens with by default is the one that claims its kind,
    # so a kind two apps claim would leave the answer to catalog order.
    for kind, claims in (
        ("file type", [(entry, app.identifier) for app in apps for entry in app.open_types]),
        ("extension", [(entry, app.identifier) for app in apps for entry in app.open_extensions]),
    ):
        owners: dict[str, str] = {}
        for entry, identifier in claims:
            if entry in owners:
                raise CatalogError(
                    f"{layer}apps {owners[entry]!r} and {identifier!r} both declare that they open the "
                    f"{kind} {entry!r}"
                )
            owners[entry] = identifier


def _refuse_shared_titles(apps: tuple[App, ...]) -> None:
    titles: dict[str, str] = {}
    for app in apps:
        title = app.title.casefold()
        if title in titles:
            raise CatalogError(
                f"apps {titles[title]!r} and {app.identifier!r} share the title {app.title!r}; app titles "
                "must be unique ignoring letter case"
            )
        titles[title] = app.identifier
    # Validate the effective labels after identity shadowing, including a
    # canonical fallback where one app has no title for this language.
    for language in APP_LANGUAGE_TAGS:
        titles = {}
        for app in apps:
            title = app.locales.get(language, {}).get("title", app.title)
            folded = title.lower()
            if folded in titles:
                raise CatalogError(
                    f"apps {titles[folded]!r} and {app.identifier!r} share the {language!r} "
                    f"display title {title!r}; app titles must be unique ignoring letter case"
                )
            titles[folded] = app.identifier


def effective_apps(built_in: tuple[App, ...], user: tuple[App, ...] = ()) -> tuple[App, ...]:
    """Every app a person is offered, from both layers, compared with each other.

    SeedDesk's own apps are built in; the apps of the asset repositories a
    person configured are the user layer. Within one layer no two apps take
    the same identity or open the same file type or extension. A user app
    wins over a built-in one: a user app with a built-in app's identity takes
    its place, so an app moved out of SeedDesk takes over from its built-in
    predecessor, and a file type or extension a user app claims is no longer
    a built-in app's to open by default. Titles stay unique ignoring letter
    case across every app offered, so a user app that shares a built-in app's
    title without taking its identity is refused: the person could not tell
    the two apart. The answer is in catalog order.
    """

    _refuse_shared(built_in, "built-in ")
    _refuse_shared(user, "user ")
    replaced = {app.identifier for app in user}
    types = {entry for app in user for entry in app.open_types}
    extensions = {entry for app in user for entry in app.open_extensions}
    remaining = tuple(
        replace(
            app,
            open_types=tuple(entry for entry in app.open_types if entry not in types),
            open_extensions=tuple(entry for entry in app.open_extensions if entry not in extensions),
        )
        for app in built_in
        if app.identifier not in replaced
    )
    apps = (*remaining, *user)
    _refuse_shared_titles(apps)
    return tuple(sorted(apps, key=lambda app: (app.title.casefold(), app.identifier)))


def compare_with_user_apps(root: Path, built_in: tuple[App, ...], user: tuple[App, ...]) -> tuple[App, ...]:
    """`effective_apps`, and the performance workloads those apps declare
    compared with each other and with SeedDesk's own: one identifier names
    one workload (`scripts/performance.py`). The root `app-catalog` job runs
    this over every app its gate sees."""

    apps = effective_apps(built_in, user)
    # Imported here: only this comparison reads workloads, and every other
    # use of the catalog (each build among them) never needs the harness.
    import performance

    try:
        owners = {case["id"]: "SeedDesk" for case in performance.seeddesk_workloads(root)["cases"]}
        for app in apps:
            for identifier in app_workloads.declared_identifiers(app.directory):
                if identifier in owners:
                    raise CatalogError(
                        f"app {app.identifier!r} declares the performance workload {identifier!r}, which "
                        f"{'SeedDesk itself' if owners[identifier] == 'SeedDesk' else repr(owners[identifier])} "
                        "declares too; give it an identifier of its own"
                    )
                owners[identifier] = app.identifier
    except (OSError, ValueError, KeyError) as error:
        raise CatalogError(f"the performance workloads could not be compared: {error}") from error
    return apps


def _finalize_apps(apps: tuple[App, ...]) -> tuple[App, ...]:
    """SeedDesk's own catalog, compared with itself and held to the bounds of
    the catalog every generation compiles in."""

    if len(apps) > MAX_APPS:
        raise CatalogError(f"app catalog contains more than {MAX_APPS} apps")
    apps = effective_apps(apps)
    icon_bytes = sum(
        _metadata(app.directory / app.icon, "app icon").st_size
        for app in apps
        if app.icon is not None
    )
    if icon_bytes > MAX_CATALOG_ICON_BYTES:
        raise CatalogError(
            f"app icons total {icon_bytes} bytes, exceeding the {MAX_CATALOG_ICON_BYTES}-byte catalog limit"
        )
    return apps


def load_built_in_apps(root: Path) -> tuple[App, ...]:
    """SeedDesk's own apps, every one below `apps/`."""

    return _load_built_in(root, frozenset())


def load_catalog(root: Path) -> tuple[App, ...]:
    """SeedDesk's own apps, less any an app of an asset repository the host
    names takes the place of (`scripts/app_location.py`): what SeedDesk's own
    build is made of. Without the host input, every one of them."""

    repositories = host_repositories()
    shadowed = AppRoots(root, repositories).shadowed() if repositories else frozenset()
    return _load_built_in(root, shadowed)


def load_repository_apps(root: Path) -> tuple[App, ...]:
    """The apps of every asset repository the host names: the user layer, which
    SeedDesk's own build never contains. None without the host input."""

    repositories = host_repositories()
    if not repositories:
        return ()
    roots = AppRoots(root, repositories)
    apps = tuple(_parse_app(location.directory) for _identifier, location in sorted(roots.from_repositories.items()))
    _refuse_shared(apps, "user ")
    return apps


def load_every_app(root: Path) -> tuple[App, ...]:
    """Every app this process sees, SeedDesk's own and the named repositories',
    each identifier once, in the order of its identifier: what a tool that
    keeps every app's sources (formatting, lockfiles) reaches."""

    return tuple(sorted((*load_catalog(root), *load_repository_apps(root)), key=lambda app: app.identifier))


def app_build_id(root: Path, app: App) -> str:
    """The build identity `app`'s payload carries: the revision of the
    repository its directory is checked out in, `-dirty` if edited."""

    return _repository_build_id(build_identity_root(root, app.directory))


def _load_built_in(root: Path, shadowed: frozenset[str]) -> tuple[App, ...]:
    apps_directory = _apps_directory(root)
    if apps_directory is None:
        return ()
    directories: list[Path] = []
    try:
        entries = sorted(apps_directory.iterdir(), key=lambda path: path.name)
    except OSError as error:
        raise CatalogError(f"cannot list app catalog {apps_directory}: {error}") from error
    for entry in entries:
        entry_metadata = _metadata(entry, "app catalog entry")
        if stat.S_ISDIR(entry_metadata.st_mode) and entry.name not in shadowed:
            directories.append(entry)
    if len(directories) > MAX_APPS:
        raise CatalogError(f"app catalog contains more than {MAX_APPS} apps")
    return _finalize_apps(tuple(_parse_app(directory) for directory in directories))


def load_changed_apps(root: Path, identifiers: set[str]) -> tuple[App, ...]:
    """Load only existing apps explicitly selected by the Git path scope: an
    asset repository's when the host names one that offers it, SeedDesk's own
    otherwise."""

    repositories = host_repositories()
    roots = AppRoots(root, repositories) if repositories else None
    apps_directory = _apps_directory(root)
    if apps_directory is None and roots is None:
        return ()
    apps: list[App] = []
    for identifier in sorted(identifiers):
        location = roots.from_repositories.get(identifier) if roots is not None else None
        if location is not None:
            directory = location.directory
        elif apps_directory is None:
            continue
        else:
            directory = apps_directory / identifier
        try:
            metadata = directory.lstat()
        except FileNotFoundError:
            continue
        except OSError as error:
            raise CatalogError(f"cannot inspect changed app {directory}: {error}") from error
        if stat.S_ISLNK(metadata.st_mode) or not stat.S_ISDIR(metadata.st_mode):
            raise CatalogError(f"changed app {directory} must be a real directory")
        apps.append(_parse_app(directory))
    return _finalize_apps(tuple(apps))


def _cargo_packages_below(directory: Path, label: str) -> tuple[CargoPackage, ...]:
    """Discover every source package owned by one bounded repository tree.

    Cargo's `fmt --all` deliberately follows local path dependencies, which is
    exactly the repeated work a catalog-wide app gate must avoid.  Package
    ownership here is structural instead: a package belongs to an application
    when its manifest is below that application's directory, and it is shared
    application code when its manifest is below `crates/apps/`.  This also
    discovers workspace members added below either tree without maintaining a
    second package list.
    """

    try:
        tree_metadata = directory.lstat()
    except FileNotFoundError:
        return ()
    except OSError as error:
        raise CatalogError(f"cannot inspect {label} {directory}: {error}") from error
    if stat.S_ISLNK(tree_metadata.st_mode) or not stat.S_ISDIR(tree_metadata.st_mode):
        raise CatalogError(f"{label} {directory} must be a real directory")

    packages: list[CargoPackage] = []
    for walked, directories, files in os.walk(directory, followlinks=False):
        # Cargo output is not repository source and can itself contain copied
        # manifests.  App target directories are already the one accepted
        # exception to the catalog's in-tree source walk.
        directories[:] = [name for name in directories if name != "target"]
        for name in directories:
            child = Path(walked) / name
            metadata = _metadata(child, f"{label} directory")
            if not stat.S_ISDIR(metadata.st_mode):
                raise CatalogError(f"{label} directory {child} must be a real directory")
        if "Cargo.toml" not in files:
            continue
        manifest = Path(walked) / "Cargo.toml"
        document = _toml(manifest, MAX_MANIFEST_BYTES, f"{label} Cargo manifest")
        package = document.get("package")
        if package is None:
            # A virtual workspace owns no crate itself.  Its members are found
            # by the same structural walk and formatted individually below.
            continue
        if not isinstance(package, dict):
            raise CatalogError(f"{label} Cargo manifest {manifest} has an invalid package table")
        name = package.get("name")
        if not isinstance(name, str) or not name or name != name.strip():
            raise CatalogError(
                f"{label} Cargo manifest {manifest} has no valid package name"
            )
        packages.append(CargoPackage(name=name, manifest=manifest.resolve()))
        if len(packages) > MAX_CARGO_PACKAGES_PER_TREE:
            raise CatalogError(
                f"{label} contains more than {MAX_CARGO_PACKAGES_PER_TREE} Cargo packages"
            )
    return tuple(sorted(packages, key=lambda package: os.fspath(package.manifest)))


def shared_app_packages(root: Path) -> tuple[CargoPackage, ...]:
    """Every shared application package, derived from `crates/apps/` itself."""

    return _cargo_packages_below(root.resolve() / "crates" / "apps", "shared app crate tree")


def app_owned_packages(app: App) -> tuple[CargoPackage, ...]:
    """Every package below an app, including additional workspace members."""

    packages = _cargo_packages_below(app.directory, f"app {app.identifier!r}")
    if not packages:
        raise CatalogError(f"app {app.identifier!r} owns no Cargo package")
    names = [package.name for package in packages]
    if len(names) != len(set(names)):
        raise CatalogError(
            f"app {app.identifier!r} has duplicate Cargo package names below its directory"
        )
    return packages


def app_target_directory(target_directory: Path, app: App) -> Path:
    return target_directory / "seeddesk-app-targets" / app.identifier


def shared_app_target_directory(target_directory: Path) -> Path:
    """The target namespace shared checks own, separate from root Cargo."""

    return target_directory / SHARED_APP_TARGET


def app_artifact(target_directory: Path, app: App) -> Path:
    return app_target_directory(target_directory, app) / "release" / app.binary


def _run_cargo_format(
    wrapper: Path,
    target_directory: Path,
    manifest: Path,
    package_names: tuple[str, ...],
    label: str,
) -> None:
    """Check exactly the named packages through SeedDesk's trusted Cargo.

    `scripts/rust_formatting.py` owns the command so that the gate's check and
    the root `make fmt` which writes what it checks cannot drift apart: they
    differ only by the trailing `-- --check` this one asks for.
    """

    unit = FormattingUnit(
        label=label,
        manifest=manifest,
        packages=tuple(package_names),
        target_directory=target_directory,
    )
    try:
        run_units((unit,), wrapper, check=True)
    except FormattingError as error:
        raise CatalogError(str(error)) from error


def format_shared_app_packages(
    root: Path, target_directory: Path, wrapper: Path
) -> tuple[CargoPackage, ...]:
    """Format each structurally discovered shared app crate exactly once."""

    packages = shared_app_packages(root)
    for package in packages:
        # Shared crates may each root an independent workspace.  Naming one
        # manifest and no `--all` formats that package, never another shared
        # crate or the root `seeddesk-ui` package it may depend on.
        _run_cargo_format(
            wrapper,
            shared_app_target_directory(target_directory),
            package.manifest,
            (),
            f"shared app crate {package.name!r}",
        )
    return packages


def format_app_owned_packages(
    target_directory: Path, wrapper: Path, app: App
) -> tuple[CargoPackage, ...]:
    """Format all and only the packages owned by one application workspace."""

    packages = app_owned_packages(app)
    _run_cargo_format(
        wrapper,
        app_target_directory(target_directory, app),
        app.cargo_manifest,
        tuple(package.name for package in packages),
        f"app {app.identifier!r}",
    )
    return packages


def _run_make(
    root: Path,
    wrapper: Path,
    target_directory: Path,
    app: App,
    goal: str,
    *,
    format_receipt: bool = False,
    cargo_jobs: int | None = None,
    proven_shared_tests: tuple[str, ...] = (),
) -> None:
    """Run one goal of one app's own Makefile through the trusted wrapper,
    once the app's notices hold, checked by its directory wherever it lies
    against the shared app crates of SeedDesk's checkout at `root`."""
    try:
        check_app_notices_directory(root, app.directory)
    except (OSError, ValueError, KeyError, TypeError) as error:
        raise CatalogError(f"app {app.identifier!r} third-party notices: {error}") from error
    command = [
        str(wrapper),
    ]
    if cargo_jobs is not None:
        if not 1 <= cargo_jobs <= MAX_APP_CARGO_JOBS:
            raise CatalogError(
                f"app Cargo worker budget must be between 1 and {MAX_APP_CARGO_JOBS}"
            )
        command.extend(("--app-cargo-jobs", str(cargo_jobs)))
    command.extend([
        "--app-directory",
        str(app.directory),
        "--target-dir",
        str(app_target_directory(target_directory, app)),
        goal,
    ])
    read_descriptor: int | None = None
    write_descriptor: int | None = None
    shared_descriptor: int | None = None
    try:
        required_value = os.environ.get(ATTEMPT_REQUIRED_ENVIRONMENT)
        if required_value not in {None, "1"}:
            raise CatalogError(
                "the dependency-security attempt requirement is malformed"
            )
        pass_fds = inherited_attempt_descriptors(required=required_value == "1")
        if format_receipt:
            read_descriptor, write_descriptor = os.pipe()
            receipt = (
                f"{APP_FORMAT_RECEIPT_VERSION}\t{app.cargo_manifest.resolve()}\n".encode(
                    "utf-8"
                )
            )
            with os.fdopen(write_descriptor, "wb") as stream:
                write_descriptor = None
                stream.write(receipt)
            read_descriptor = descriptor_clear_of_the_locator(read_descriptor)
            command[1:1] = ["--app-format-receipt-fd", str(read_descriptor)]
            pass_fds += (read_descriptor,)
        if proven_shared_tests:
            if goal != TEST_ALL_GOAL:
                raise CatalogError(
                    "shared-test receipts belong only to an authoritative app gate"
                )
            packages = tuple(sorted(set(proven_shared_tests)))
            if any(CARGO_PACKAGE_NAME.fullmatch(package) is None for package in packages):
                raise CatalogError(
                    f"app {app.identifier!r} has an invalid proven shared package"
                )
            if not hasattr(os, "memfd_create"):
                raise CatalogError("the kernel has no sealed shared-test receipt support")
            shared_descriptor = os.memfd_create(
                "seeddesk-app-shared-tests",
                getattr(os, "MFD_CLOEXEC", 0x0001)
                | getattr(os, "MFD_ALLOW_SEALING", 0x0002),
            )
            payload = "\n".join(
                (
                    APP_SHARED_TEST_RECEIPT_VERSION,
                    os.fspath(app.cargo_manifest.resolve()),
                    *packages,
                    "",
                )
            ).encode("utf-8")
            if os.write(shared_descriptor, payload) != len(payload):
                raise CatalogError("the shared-test receipt was written incompletely")
            os.fchmod(shared_descriptor, 0o400)
            fcntl.fcntl(shared_descriptor, fcntl.F_ADD_SEALS, MEMFD_REQUIRED_SEALS)
            shared_descriptor = descriptor_clear_of_the_locator(shared_descriptor)
            command[1:1] = [
                "--app-shared-test-receipt-fd",
                str(shared_descriptor),
            ]
            pass_fds += (shared_descriptor,)
        subprocess.run(command, cwd=app.directory, check=True, pass_fds=pass_fds)
    except AttemptError as error:
        raise CatalogError(
            f"the dependency-security attempt is unavailable: {error}"
        ) from error
    except subprocess.CalledProcessError as error:
        raise CatalogError(
            f"app {app.identifier!r} make {goal} failed with status {error.returncode}"
        ) from error
    finally:
        if read_descriptor is not None:
            os.close(read_descriptor)
        if write_descriptor is not None:
            os.close(write_descriptor)
        if shared_descriptor is not None:
            os.close(shared_descriptor)


def focused_vm_selection(
    apps: tuple[App, ...], requested: tuple[str, ...]
) -> tuple[App, ...]:
    """Which apps a focused VM diagnostic compiles, given a case's declaration.

    The caller supplies the union its selected case's whole
    fixture-prerequisite closure declared. Two things are added to it here,
    because both are properties of the manifests rather than of any one case:
    every app that declares a background half, which the session starts by
    itself before any case has done anything, and nothing else. An identifier
    naming no directory below `apps/` is a mistake in the declaration and is
    refused rather than quietly dropped.
    """
    known = {app.identifier: app for app in apps}
    unknown = sorted(set(requested) - known.keys())
    if unknown:
        raise CatalogError(
            "the focused VM case selection names "
            f"{unknown!r}, which no directory below apps/ carries"
        )
    selected = set(requested)
    selected.update(app.identifier for app in apps if app.background)
    return tuple(app for app in apps if app.identifier in selected)


def build_focused_vm_standin(root: Path, target_directory: Path, build_id: str) -> Path:
    """Compile the payload staged for an app the focused selection left out."""
    try:
        return app_standin.build_standin(root, target_directory, build_id)
    except app_standin.StandinError as error:
        raise CatalogError(str(error)) from error


def reuse_stored_payload(root: Path, app: App, *, focused: bool = False) -> bool:
    """Whether the runtime component store supplied `app`'s payload, stamped
    with this build's identity (`scripts/runtime_components.py reuse`); it says
    which either way."""
    import runtime_components

    job = f"{runtime_components.APP_JOB_PREFIX}{app.identifier}"
    try:
        if focused:
            key = runtime_components.reuse_for_focused(root, job, os.environ)
        else:
            key = runtime_components.reuse(root, job, os.environ, public_build=True)
    except (runtime_components.NotReused, runtime_components.ComponentError, OSError) as error:
        print(f"{job} builds here: {error}.", flush=True)
        return False
    print(f"{job} took its payload from the runtime component store, kept there by a gate "
          f"for its key at HEAD, {key[:12]}.", flush=True)
    return True


def _use_focused_component_reuse() -> bool:
    """Whether `--reuse-components` is running inside a focused diagnostic with
    read-only store/key hints rather than an ordinary complete public build."""
    import runtime_components

    return bool(
        os.environ.get(runtime_components.GIVEN_KEYS_ENVIRONMENT)
        or (os.environ.get("SEEDDESK_COMPONENT_STORE_READ_ONLY")
            and not os.environ.get("SEEDDESK_COMPONENT_STORE"))
    )


def build_apps(
    root: Path,
    target_directory: Path,
    wrapper: Path,
    focused_vm_applications: tuple[str, ...] | None = None,
    *,
    reuse_components: bool = False,
) -> tuple[App, ...]:
    """Build and stage every app.

    `focused_vm_applications` narrows the compilation, and only the
    compilation, to what one selected VM diagnostic case declared. The catalog
    this returns still describes every app, and every app still receives a
    staged payload, because the guest's Start menu list is itself a
    measurement and the broker refuses a bundle whose artifacts and catalog
    disagree. `None` is the ordinary complete build, which is what every
    runtime build runs.

    `reuse_components` first asks the runtime component store for each app's
    payload at this commit's job key and compiles only the apps it does not
    keep: `scripts/canonical-runtime.sh` passes it for a clean checkout
    building as its own commit, and `scripts/build-vm-runtime.sh` passes it
    inside a focused VM diagnostic when a component store is mounted.
    """
    import job_trace

    apps = load_catalog(root)
    focused_reuse = focused_vm_applications is not None or _use_focused_component_reuse()
    if focused_vm_applications is None:
        for app in apps:
            if reuse_components and reuse_stored_payload(root, app, focused=focused_reuse):
                continue
            with job_trace.span(f"app build: {app.identifier}", kind="build"):
                _run_make(root, wrapper, target_directory, app, BUILD_GOAL)
        validate_artifacts(target_directory, apps)
        stage_artifacts(target_directory, apps, replace_all=True)
        validate_staged_artifacts(target_directory, apps)
        return apps

    built = focused_vm_selection(apps, focused_vm_applications)
    for app in built:
        if reuse_components and reuse_stored_payload(root, app, focused=True):
            continue
        with job_trace.span(f"app build: {app.identifier}", kind="build"):
            _run_make(root, wrapper, target_directory, app, BUILD_GOAL)
    validate_artifacts(target_directory, built)
    standin = build_focused_vm_standin(
        root, target_directory, _repository_build_id(root)
    )
    identifiers = {app.identifier for app in built}
    print(
        "Focused VM case applications: "
        + (", ".join(sorted(identifiers)) or "none")
        + f"; the other {len(apps) - len(built)} carry a stand-in payload "
        "that refuses to run."
    )
    stage_artifacts(
        target_directory,
        apps,
        replace_all=True,
        sources={
            app.identifier: (
                app_artifact(target_directory, app)
                if app.identifier in identifiers
                else standin
            )
            for app in apps
        },
    )
    validate_staged_artifacts(target_directory, apps)
    return apps


def gate_one_app(
    root: Path,
    target_directory: Path,
    wrapper: Path,
    app: App,
    *,
    cargo_jobs: int | None = None,
    proven_shared_tests: tuple[str, ...] = (),
) -> None:
    """Run one app's complete gate in its private target namespace."""

    format_app_owned_packages(target_directory, wrapper, app)
    _run_make(
        root,
        wrapper,
        target_directory,
        app,
        TEST_ALL_GOAL,
        format_receipt=True,
        cargo_jobs=cargo_jobs,
        proven_shared_tests=proven_shared_tests,
    )


def _app_gate_task(
    root: Path,
    target_directory: Path,
    wrapper: Path,
    app: App,
    *,
    cargo_jobs: int | None = None,
    proven_shared_tests: tuple[str, ...] = (),
) -> ScheduledTask:
    command = (
        "/usr/bin/python3",
        os.fspath(Path(__file__).resolve()),
        "gate-one",
        "--root",
        os.fspath(root),
        "--target-directory",
        os.fspath(target_directory),
        "--wrapper",
        os.fspath(wrapper),
        "--app-id",
        app.identifier,
    )
    if cargo_jobs is not None:
        command += ("--app-cargo-jobs", str(cargo_jobs))
    for package in proven_shared_tests:
        command += ("--proven-shared-test", package)
    required_value = os.environ.get(ATTEMPT_REQUIRED_ENVIRONMENT)
    if required_value not in {None, "1"}:
        raise CatalogError("the dependency-security attempt requirement is malformed")
    try:
        pass_fds = inherited_attempt_descriptors(required=required_value == "1")
    except AttemptError as error:
        raise CatalogError(
            f"the dependency-security attempt is unavailable: {error}"
        ) from error
    return ScheduledTask(
        name=f"app {app.identifier}",
        command=command,
        pass_fds=pass_fds,
    )


def _dependency_attempt_required() -> bool:
    required_value = os.environ.get(ATTEMPT_REQUIRED_ENVIRONMENT)
    if required_value not in {None, "1"}:
        raise CatalogError("the dependency-security attempt requirement is malformed")
    return required_value == "1"


def _app_dependency_receipt_task(root: Path, app: App) -> ScheduledTask:
    """Prepare one exact app receipt without granting Cargo any skip token."""

    if not _dependency_attempt_required():
        raise CatalogError(
            "an application dependency receipt requires the live gate attempt"
        )
    try:
        pass_fds = inherited_attempt_descriptors(required=True)
    except AttemptError as error:
        raise CatalogError(
            f"the dependency-security attempt is unavailable: {error}"
        ) from error
    command = (
        "/usr/bin/python3",
        "-I",
        os.fspath(_SCRIPTS_DIRECTORY / "dependency_security_attempt.py"),
        "check",
        "--root",
        os.fspath(root),
        "--manifest",
        os.fspath(app.cargo_manifest),
        "--required",
    )
    return ScheduledTask(
        name=f"app {app.identifier} dependency precheck",
        command=command,
        pass_fds=pass_fds,
    )


def prime_app_dependency_receipts(root: Path, apps: tuple[App, ...]) -> None:
    """Make path-specific authority diagnostics serial before app overlap."""

    if not _dependency_attempt_required():
        # Outside an authoritative attempt, each app's wrapper performs its
        # ordinary standalone check inside that app's captured task output.
        return
    for app in apps:
        task = _app_dependency_receipt_task(root, app)
        try:
            completed = subprocess.run(
                task.command,
                cwd=root,
                pass_fds=task.pass_fds,
                check=False,
            )
        except OSError as error:
            raise CatalogError(
                f"cannot start app {app.identifier!r} dependency precheck: {error}"
            ) from error
        if completed.returncode != 0:
            status = (
                128 + -completed.returncode
                if completed.returncode < 0
                else completed.returncode
            )
            raise CatalogError(
                f"app {app.identifier!r} dependency precheck failed with status {status}"
            )


def gate_apps_concurrently(
    root: Path,
    target_directory: Path,
    wrapper: Path,
    apps: tuple[App, ...],
    jobs: int,
    *,
    cargo_jobs: int | None = None,
    proven_shared_tests: dict[str, tuple[str, ...]] | None = None,
) -> None:
    """Gate independent app process trees with one deterministic boundary."""

    if not 1 <= jobs <= MAX_APP_GATE_JOBS:
        raise CatalogError(
            f"app gate parallelism must be between 1 and {MAX_APP_GATE_JOBS}"
        )
    if jobs == 1 or len(apps) <= 1:
        for app in apps:
            gate_one_app(
                root,
                target_directory,
                wrapper,
                app,
                cargo_jobs=cargo_jobs,
                proven_shared_tests=(proven_shared_tests or {}).get(
                    app.identifier, ()
                ),
            )
        return
    # The live attempt's authority is deliberately one sequential process. It
    # emits a cache miss and the validator's path-specific diagnostics itself,
    # outside a worker's captured output. Obtain those receipts in catalog
    # order first; each concurrent Cargo wrapper still re-reads the exact
    # inputs and asks that same authority for a hit before it starts Cargo.
    prime_app_dependency_receipts(root, apps)
    tasks = tuple(
        _app_gate_task(
            root,
            target_directory,
            wrapper,
            app,
            cargo_jobs=cargo_jobs,
            proven_shared_tests=(proven_shared_tests or {}).get(app.identifier, ()),
        )
        for app in apps
    )
    try:
        run_tasks(
            tasks,
            max_parallel=min(jobs, len(tasks)),
            working_directory=root,
            heading="Running independent repository application gates",
        )
    except ScheduledTaskFailed as error:
        failed = ", ".join(
            f"{outcome.name.removeprefix('app ')!r} with status {outcome.returncode}"
            for outcome in error.failures
        )
        subject = "gate" if len(error.failures) == 1 else "gates"
        raise CatalogError(
            f"{len(error.failures)} repository application {subject} failed: {failed}"
            + _unrun_application_note(error)
        ) from error
    except SchedulerError as error:
        if isinstance(error, SchedulerInterrupted):
            raise
        raise CatalogError(f"cannot coordinate repository app gates: {error}") from error


def _unrun_application_note(error: ScheduledTaskFailed) -> str:
    """Say what was left unrun beside those failures, and why."""

    note = ""
    if error.not_run:
        note += "; " + ", ".join(
            f"{outcome.name} was not run because {outcome.not_run}"
            for outcome in error.not_run
        )
    if error.abandoned is None:
        return note + "; every other application check ran to its own conclusion"
    return (
        note + "; the remaining application checks were not run because "
        f"{error.abandoned}"
    )


def _run_app_cargo(
    wrapper: Path,
    target_directory: Path,
    app: App,
    arguments: tuple[str, ...],
    *,
    cargo_jobs: int | None,
) -> None:
    """Run one bounded Cargo command in an application's own target."""

    if cargo_jobs is not None and not 1 <= cargo_jobs <= MAX_APP_CARGO_JOBS:
        raise CatalogError(
            f"app Cargo worker budget must be between 1 and {MAX_APP_CARGO_JOBS}"
        )
    command = [os.fspath(wrapper)]
    if cargo_jobs is not None:
        command.extend(("--app-cargo-jobs", str(cargo_jobs)))
    command.extend((
        "--manifest-path",
        os.fspath(app.cargo_manifest),
        "--target-dir",
        os.fspath(app_target_directory(target_directory, app)),
        *arguments,
    ))
    required_value = os.environ.get(ATTEMPT_REQUIRED_ENVIRONMENT)
    if required_value not in {None, "1"}:
        raise CatalogError("the dependency-security attempt requirement is malformed")
    try:
        pass_fds = inherited_attempt_descriptors(required=required_value == "1")
        subprocess.run(
            command,
            cwd=app.directory,
            check=True,
            pass_fds=pass_fds,
        )
    except AttemptError as error:
        raise CatalogError(
            f"the dependency-security attempt is unavailable: {error}"
        ) from error
    except subprocess.CalledProcessError as error:
        raise CatalogError(
            f"app {app.identifier!r} Cargo command failed with status "
            f"{error.returncode}"
        ) from error


def _shared_test_fallback(
    apps: tuple[App, ...],
    resolved_application_count: int,
    reason: str,
    detail: str,
) -> SharedTestCoalescingPlan:
    return SharedTestCoalescingPlan(
        tuple(sorted(app.identifier for app in apps)),
        resolved_application_count,
        (),
        reason,
        detail,
    )


def shared_test_coalescing_plan(
    apps: tuple[App, ...],
    graphs: tuple[ApplicationGraph, ...],
    *,
    resolution_skip_reason: str | None = None,
) -> SharedTestCoalescingPlan:
    """Group only complete, exact shared-test identities with duplicate consumers."""

    selected = tuple(sorted(app.identifier for app in apps))
    if resolution_skip_reason is not None:
        return _shared_test_fallback(
            apps,
            len(graphs),
            SHARED_TEST_SKIP_IDENTITY_UNAVAILABLE,
            resolution_skip_reason,
        )
    graph_by_identifier = {graph.identifier: graph for graph in graphs}
    if len(graph_by_identifier) != len(graphs) or set(selected) != set(
        graph_by_identifier
    ):
        return _shared_test_fallback(
            apps,
            len(graph_by_identifier),
            SHARED_TEST_SKIP_INCOMPLETE_GRAPHS,
            "resolved graphs did not name every selected full application exactly",
        )

    raw_groups: dict[tuple[str, str], list[tuple[str, Path]]] = {}
    seen_app_packages: set[tuple[str, str]] = set()
    for identifier in selected:
        for resolution in graph_by_identifier[identifier].shared_tests:
            if (
                not isinstance(resolution.package, str)
                or CARGO_PACKAGE_NAME.fullmatch(resolution.package) is None
                or not isinstance(resolution.fingerprint, str)
                or SHA256.fullmatch(resolution.fingerprint) is None
                or not isinstance(resolution.manifest, Path)
                or not resolution.manifest.is_absolute()
                or (identifier, resolution.package) in seen_app_packages
            ):
                return _shared_test_fallback(
                    apps,
                    len(graphs),
                    SHARED_TEST_SKIP_INVALID_IDENTITY,
                    f"app {identifier!r} supplied an invalid or repeated shared-test identity",
                )
            seen_app_packages.add((identifier, resolution.package))
            raw_groups.setdefault(
                (resolution.package, resolution.fingerprint), []
            ).append((identifier, resolution.manifest))

    if not raw_groups:
        return _shared_test_fallback(
            apps,
            len(graphs),
            SHARED_TEST_SKIP_NO_SHARED_TESTS,
            "the selected full applications declare no shared-package tests",
        )

    package_consumers: dict[str, int] = {}
    for (package, _fingerprint), consumers in raw_groups.items():
        package_consumers[package] = package_consumers.get(package, 0) + len(consumers)

    groups: list[SharedTestCoalescingGroup] = []
    for (package, fingerprint), raw_consumers in sorted(raw_groups.items()):
        try:
            manifests = {
                manifest.resolve() for _identifier, manifest in raw_consumers
            }
        except (OSError, RuntimeError) as error:
            return _shared_test_fallback(
                apps,
                len(graphs),
                SHARED_TEST_SKIP_SOURCE_CONFLICT,
                f"shared package {package!r} source identity was unavailable: {error}",
            )
        if len(manifests) != 1:
            return _shared_test_fallback(
                apps,
                len(graphs),
                SHARED_TEST_SKIP_SOURCE_CONFLICT,
                f"shared package {package!r} identity {fingerprint[:12]} named multiple sources",
            )
        consumers = tuple(sorted(identifier for identifier, _manifest in raw_consumers))
        if len(consumers) > 1:
            decision = SHARED_TEST_DECISION_COALESCED
            skip_reason = None
        else:
            decision = SHARED_TEST_DECISION_PER_APP
            skip_reason = (
                SHARED_TEST_SKIP_DIFFERENT_IDENTITY
                if package_consumers[package] > 1
                else SHARED_TEST_SKIP_SINGLE_CONSUMER
            )
        groups.append(
            SharedTestCoalescingGroup(
                package,
                fingerprint,
                next(iter(manifests)),
                consumers,
                decision,
                skip_reason,
            )
        )
    return SharedTestCoalescingPlan(selected, len(graphs), tuple(groups))


def _describe_shared_test_coalescing(plan: SharedTestCoalescingPlan) -> None:
    if plan.global_skip_reason is not None:
        detail = (plan.global_skip_detail or "identity evidence was unavailable").rstrip(
            "."
        )
        print(
            "Shared application tests remain per-app because "
            f"{detail}."
        )
        return
    for group in plan.groups:
        consumers = ", ".join(group.consumers)
        if group.decision == SHARED_TEST_DECISION_COALESCED:
            print(
                f"Shared test coalescing group: {group.package} identity "
                f"{group.fingerprint[:12]} is tested once for {consumers}."
            )
        elif group.skip_reason == SHARED_TEST_SKIP_DIFFERENT_IDENTITY:
            print(
                f"Shared test remains per-app: {group.package} identity "
                f"{group.fingerprint[:12]} is unique to {consumers}; other consumers "
                "resolved a different identity."
            )
        else:
            print(
                f"Shared test remains per-app: {group.package} identity "
                f"{group.fingerprint[:12]} has only one selected consumer, {consumers}."
            )


def run_shared_dependency_tests(
    root: Path,
    target_directory: Path,
    wrapper: Path,
    apps: tuple[App, ...],
    graphs: tuple[ApplicationGraph, ...],
    *,
    cargo_jobs: int | None,
    resolution_skip_reason: str | None = None,
) -> dict[str, tuple[str, ...]]:
    """Run each proven duplicate shared-package test identity exactly once."""

    plan = shared_test_coalescing_plan(
        apps, graphs, resolution_skip_reason=resolution_skip_reason
    )
    _describe_shared_test_coalescing(plan)
    by_identifier = {app.identifier: app for app in apps}
    for group in plan.coalesced_groups:
        representative = by_identifier[group.consumers[0]]
        _run_app_cargo(
            wrapper,
            target_directory,
            representative,
            ("test", "--release", "--locked", "-p", group.package),
            cargo_jobs=cargo_jobs,
        )
    return plan.proven_shared_tests


def validate_artifact_build_identity(
    root: Path, target_directory: Path, app: App, expected_build_id: str
) -> None:
    """Require the exact release payload to carry `expected_build_id` in its
    build identity slot, read without running it, and only then start it and
    require its bounded identity reply.

    SeedDesk's broker reads only that slot, and refuses an app whose program
    reserves none rather than run it to ask; a payload without one is refused
    here, before anything starts it.
    """

    artifact = app_artifact(target_directory, app)
    validate_artifact_build_slot(artifact, app, expected_build_id)
    environment = {
        "LANG": "C.UTF-8",
        "LC_ALL": "C.UTF-8",
        "PATH": "/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin",
        "TEMP": "/tmp",
        "TMP": "/tmp",
        "TMPDIR": "/tmp",
    }
    try:
        completed = run_bounded_probe(
            confined((os.fspath(artifact), BUILD_ID_ARGUMENT)),
            cwd=root,
            env=environment,
            timeout_seconds=BUILD_ID_PROBE_TIMEOUT_SECONDS,
            max_output_bytes=MAX_BUILD_ID_BYTES,
        )
    except subprocess.TimeoutExpired as error:
        raise CatalogError(
            f"app {app.identifier!r} release payload did not answer its startup probe "
            f"within {BUILD_ID_PROBE_TIMEOUT_SECONDS:g} seconds"
        ) from error
    except SchedulerError as error:
        raise CatalogError(f"app {app.identifier!r} startup probe failed: {error}") from error
    except OSError as error:
        raise CatalogError(
            f"cannot start app {app.identifier!r} release payload: {error}"
        ) from error
    if (
        completed.returncode != 0
        or len(completed.stdout) > MAX_BUILD_ID_BYTES
        or len(completed.stderr) > MAX_BUILD_ID_BYTES
    ):
        status = (
            128 + -completed.returncode
            if completed.returncode < 0
            else completed.returncode
        )
        raise CatalogError(
            f"app {app.identifier!r} release payload refused its bounded build-identity "
            f"probe with status {status}"
        )
    try:
        answer = completed.stdout.decode("utf-8").strip()
    except UnicodeDecodeError as error:
        raise CatalogError(
            f"app {app.identifier!r} release payload returned a non-UTF-8 build identity"
        ) from error
    if answer != expected_build_id:
        raise CatalogError(
            f"app {app.identifier!r} release payload reported build identity "
            f"{answer!r}, expected {expected_build_id!r}"
        )


def validate_artifact_build_slot(artifact: Path, app: App, expected_build_id: str) -> None:
    """Require the payload at `artifact` to carry `expected_build_id` in its
    build identity slot, read from the file and never by running it."""

    try:
        carried = build_identity.read_build_id(artifact)
    except build_identity.NoBuildIdentitySlot as error:
        raise CatalogError(
            f"app {app.identifier!r} release payload reserves no build identity slot, so SeedDesk "
            "cannot tell which build it is and will not run it: build it with scripts/app.mk's "
            "build goal, which stamps it"
        ) from error
    except (build_identity.BuildIdentityError, OSError) as error:
        raise CatalogError(
            f"app {app.identifier!r} release payload's build identity slot cannot be read: {error}"
        ) from error
    if carried != expected_build_id:
        raise CatalogError(
            f"app {app.identifier!r} release payload carries build identity {carried!r} in its "
            f"slot, expected {expected_build_id!r}"
        )


def check_apps(
    root: Path,
    target_directory: Path,
    wrapper: Path,
    jobs: int = MAX_APP_GATE_JOBS,
) -> tuple[App, ...]:
    """Gate the whole catalog, each app through its own `make test-all`."""
    apps = load_catalog(root)
    checked = apps
    # A catalog check is one coordinated formatting attempt. Shared app
    # crates are independent of the root workspace, and formatting them here
    # keeps them to one pass however many apps consume them.
    format_shared_app_packages(root, target_directory, wrapper)
    try:
        graphs = tuple(
            load_application_graph(
                root,
                app_target_directory(target_directory, app),
                wrapper,
                app,
            )
            for app in checked
        )
    except (PlanError, OSError, subprocess.SubprocessError) as error:
        # Graph identity is an optimization boundary, never authority to omit
        # a shared test. A full app gate whose graph cannot be proven simply
        # keeps every literal shared-package test in its Makefile.
        graphs = ()
        resolution_skip_reason = (
            "their resolved graphs could not be proven identical: " + str(error)
        )
    else:
        resolution_skip_reason = None
    proven_shared_tests = run_shared_dependency_tests(
        root,
        target_directory,
        wrapper,
        checked,
        graphs,
        cargo_jobs=None,
        resolution_skip_reason=resolution_skip_reason,
    )
    gate_apps_concurrently(
        root,
        target_directory,
        wrapper,
        checked,
        jobs,
        proven_shared_tests=proven_shared_tests,
    )
    validate_artifacts(target_directory, checked)
    if checked:
        expected_build_id = _repository_build_id(root)
        for app in checked:
            validate_artifact_build_identity(
                root, target_directory, app, expected_build_id
            )
    stage_artifacts(target_directory, checked, replace_all=True)
    validate_staged_artifacts(target_directory, checked)
    return apps


def validate_artifacts(target_directory: Path, apps: tuple[App, ...]) -> None:
    total = 0
    for app in apps:
        path = app_artifact(target_directory, app)
        metadata = _metadata(path, f"app {app.identifier!r} release artifact")
        if not stat.S_ISREG(metadata.st_mode) or metadata.st_mode & 0o111 == 0:
            raise CatalogError(
                f"app {app.identifier!r} release artifact {path} is not a regular executable"
            )
        if metadata.st_size > MAX_APP_ARTIFACT_BYTES:
            raise CatalogError(
                f"app {app.identifier!r} release artifact exceeds {MAX_APP_ARTIFACT_BYTES} bytes"
            )
        total += metadata.st_size
    if total > MAX_APP_ARTIFACTS_BYTES:
        raise CatalogError(
            f"app release artifacts total {total} bytes, exceeding the {MAX_APP_ARTIFACTS_BYTES}-byte catalog limit"
        )


def staged_app_artifact(target_directory: Path, app: App) -> Path:
    return target_directory / "release" / f"{RELEASE_APP_PREFIX}{app.identifier}"


def staged_app_identifier(name: str) -> str | None:
    """Return only names owned by the repository-app artifact namespace."""

    if not name.startswith(RELEASE_APP_PREFIX) or name == CATALOG_BINARY:
        return None
    identifier = name.removeprefix(RELEASE_APP_PREFIX)
    return identifier if valid_repository_app_id(identifier) else None


def stage_artifacts(
    target_directory: Path,
    apps: tuple[App, ...],
    *,
    replace_all: bool,
    sources: dict[str, Path] | None = None,
) -> None:
    """Put app executables beside root release outputs as first-class artifacts.

    `sources` names the bytes staged for each app, which a focused VM
    diagnostic uses to give an app its selected case did not declare the
    stand-in payload instead of an executable it deliberately did not build.
    Without it every app is staged from its own release artifact.
    """
    release = target_directory / "release"
    release.mkdir(parents=True, exist_ok=True)
    expected = {f"{RELEASE_APP_PREFIX}{app.identifier}" for app in apps}
    if replace_all:
        for entry in release.iterdir():
            if staged_app_identifier(entry.name) is not None and entry.name not in expected:
                metadata = entry.lstat()
                if not stat.S_ISREG(metadata.st_mode) or stat.S_ISLNK(metadata.st_mode):
                    raise CatalogError(f"stale app release output {entry} is not a regular file")
                entry.unlink()
    for app in apps:
        source = (
            app_artifact(target_directory, app)
            if sources is None
            else sources[app.identifier]
        )
        destination = staged_app_artifact(target_directory, app)
        temporary = destination.with_name(
            f".{destination.name}.tmp-{os.getpid()}-{secrets.token_hex(6)}"
        )
        temporary.unlink(missing_ok=True)
        # A link stages the app's executable without writing its bytes again,
        # which a copy did for every app at every composition, changed or
        # not. Nothing rewrites an executable where it stands: a build or a
        # stamp replaces it. A source not already in the staged mode is
        # copied, so staging never changes the mode of the app's own output.
        if not _link_executable(source, temporary):
            shutil.copyfile(source, temporary)
            os.chmod(temporary, 0o755)
        os.replace(temporary, destination)
        # Restaging an unchanged app links the file the destination already
        # names, and rename(2) between two links to one file succeeds without
        # removing either: the temporary would stay behind as a stale
        # executable in the release output.
        temporary.unlink(missing_ok=True)


def _link_executable(source: Path, destination: Path) -> bool:
    """Whether `destination` is now a hard link to the regular, mode-0755
    `source`; False when a copy has to stand in for one."""
    metadata = source.stat()
    if not stat.S_ISREG(metadata.st_mode) or stat.S_IMODE(metadata.st_mode) != 0o755:
        return False
    try:
        os.link(source, destination)
    except OSError as error:
        if error.errno in (errno.EXDEV, errno.EPERM, errno.EMLINK, errno.ENOTSUP):
            return False
        raise
    return True


def validate_staged_artifacts(target_directory: Path, apps: tuple[App, ...]) -> None:
    """Validate the complete independently versioned app payload set."""
    total = 0
    for app in apps:
        artifact = staged_app_artifact(target_directory, app)
        try:
            metadata = artifact.lstat()
        except OSError as error:
            raise CatalogError(
                f"app {app.identifier!r} staged artifact is unavailable: {error}"
            ) from error
        if (
            not stat.S_ISREG(metadata.st_mode)
            or stat.S_ISLNK(metadata.st_mode)
            or metadata.st_mode & 0o111 == 0
        ):
            raise CatalogError(
                f"app {app.identifier!r} staged artifact must be a regular executable"
            )
        if metadata.st_size > MAX_APP_ARTIFACT_BYTES:
            raise CatalogError(
                f"app {app.identifier!r} staged artifact exceeds {MAX_APP_ARTIFACT_BYTES} bytes"
            )
        total += metadata.st_size
    if total > MAX_APP_ARTIFACTS_BYTES:
        raise CatalogError(
            f"staged app release artifacts total {total} bytes, exceeding the {MAX_APP_ARTIFACTS_BYTES}-byte catalog limit"
        )


def _repository_build_id(root: Path) -> str:
    try:
        revision = subprocess.run(
            ["git", "rev-parse", "--verify", "HEAD"],
            cwd=root,
            check=True,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            text=True,
        ).stdout.strip()
        dirty = bool(
            subprocess.run(
                ["git", "status", "--porcelain", "--untracked-files=normal"],
                cwd=root,
                check=True,
                stdout=subprocess.PIPE,
                stderr=subprocess.PIPE,
                text=True,
            ).stdout
        )
    except (OSError, subprocess.CalledProcessError) as error:
        raise CatalogError(f"cannot determine repository build identity: {error}") from error
    if not revision:
        raise CatalogError("repository build identity is empty")
    return revision + ("-dirty" if dirty else "")


def _catalog_document(apps: tuple[App, ...], build_id: str | None, *, root: Path) -> str:
    """The catalog as JSON; `build_id` is omitted when there is none to name."""
    roots = AppRoots(root, host_repositories())
    applications = []
    for app in apps:
        icon = (
            b""
            if app.icon is None
            else _regular_bytes(app.directory / app.icon, MAX_ICON_BYTES, "app icon")
        )
        applications.append(
            {
                "id": app.identifier,
                "title": app.title,
                "description": app.description,
                "keywords": list(app.keywords),
                "artifact": f"{BUNDLE_APP_PREFIX}{app.identifier}",
                "icon_png": base64.b64encode(icon).decode("ascii"),
                "width": app.width,
                "height": app.height,
                "background": app.background,
                "open_path": app.open_path,
                "command_argv": app.command_argv,
                "xwayland": app.xwayland,
                "type_ahead": app.type_ahead,
                "noninteractive": app.noninteractive,
                "unlisted": app.unlisted,
                "open_types": list(app.open_types),
                "open_extensions": list(app.open_extensions),
            }
        )
        if app.locales:
            applications[-1]["locales"] = app.locales
        if app.places:
            applications[-1]["places"] = list(app.places)
        if app.capabilities is not None:
            applications[-1]["capabilities"] = app.capabilities
        location = roots.containing(app.directory)
        if location is not None and location.repository is not None:
            applications[-1]["repository"] = location.repository.name
    document: dict[str, object] = {
        "schema": CATALOG_SCHEMA_VERSION,
        "applications": applications,
    }
    if build_id is not None:
        document["build_id"] = build_id
    return json.dumps(
        document,
        ensure_ascii=False,
        separators=(",", ":"),
        sort_keys=True,
    ) + "\n"


def _write_if_changed(path: Path, contents: str) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    encoded = contents.encode("utf-8")
    try:
        if path.read_bytes() == encoded:
            return
    except FileNotFoundError:
        pass
    # Two sandboxed jobs in separate PID namespaces can share one target
    # directory with the same numeric PID, so a staging name needs entropy too.
    temporary = path.with_name(f".{path.name}.tmp-{os.getpid()}-{secrets.token_hex(6)}")
    try:
        atomic_file.write_bytes(temporary, encoded)
        os.chmod(temporary, 0o600)
        os.replace(temporary, path)
    except BaseException:
        temporary.unlink(missing_ok=True)
        raise


def generate_sources(
    target_directory: Path, apps: tuple[App, ...], build_id: str, *, root: Path
) -> None:
    """Write a route-owned catalog document naming the build it was accepted for."""
    generated = target_directory / "seeddesk-app-catalog"
    _write_if_changed(generated / "catalog.json", _catalog_document(apps, build_id, root=root))


def generate_compile_input(target_directory: Path, apps: tuple[App, ...], *, root: Path) -> Path:
    """Write the document `seeddesk-app-catalog` compiles in, and return its path.

    It names no build. Every trusted wrapper invocation regenerates it in the
    Cargo target it shares with every other invocation, and invocations at
    different build identities run there side by side: a flake hunt's lanes
    beside the VM runtime build, `run-fast` beside a gate. A document that
    carried an identity would carry whichever invocation wrote it last, and a
    catalog executable compiled between that write and its own validation
    would answer for another build. So the executable adds its own compiled-in
    identity when it answers, and two invocations at one source tree write
    identical bytes here, which `_write_if_changed` leaves untouched.
    """
    path = target_directory / "seeddesk-app-catalog" / "catalog.json"
    _write_if_changed(path, _catalog_document(apps, None, root=root))
    return path


def write_repository_catalog(path: Path, apps: tuple[App, ...], build_id: str, *, root: Path) -> None:
    """Write the catalog an asset repository's built apps are installed with:
    exactly `apps`, naming the repository's commit `build_id` as their build
    (the Mutator's installer reads it as a schema-12 repository catalog)."""
    _write_if_changed(path, _catalog_document(apps, build_id, root=root))


def generate_build_catalogs(
    target_directory: Path, builds: Mapping[str, tuple[App, ...]], *, root: Path
) -> None:
    """Emit an app-only gate's changed apps as one catalog per build they
    come from, and remove a catalog an earlier gate left of a build these
    apps no longer come from."""
    directory = target_directory / PREVIEW_CATALOG_TARGET / PREVIEW_BUILD_CATALOGS
    directory.mkdir(parents=True, exist_ok=True)
    for stale in directory.glob("*.json"):
        if stale.name[: -len(".json")] not in builds:
            stale.unlink()
    for build_id, apps in builds.items():
        _write_if_changed(directory / f"{build_id}.json", _catalog_document(apps, build_id, root=root))


def generate_lab_catalog(
    target_directory: Path, apps: tuple[App, ...], build_id: str, *, root: Path
) -> None:
    """Emit a diagnostic VM bundle's changed-app delta, naming its exact build."""
    generate_sources(target_directory / LAB_CATALOG_TARGET, apps, build_id, root=root)


def generate_catalog_outputs(
    target_directory: Path,
    apps: tuple[App, ...],
    build_id: str | None,
    *,
    app_only: bool,
    root: Path,
) -> None:
    """Emit catalogs into paths owned by the route that will consume them.

    A complete or diagnostic build emits only the compile input, which names no
    build; an app-only gate emits its direct-preview delta, naming the build it
    was accepted for.
    """
    if not app_only:
        generate_compile_input(target_directory, apps, root=root)
        return
    if build_id is None:
        raise CatalogError("an app-only catalog names the build it was accepted for")
    generate_sources(target_directory / PREVIEW_CATALOG_TARGET, apps, build_id, root=root)


def _arguments() -> argparse.Namespace:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "command",
        choices=(
            "validate",
            "generate",
            "build",
            "check",
            "gate-one",
        ),
    )
    parser.add_argument("--root", type=Path, required=True)
    parser.add_argument("--target-directory", type=Path, required=True)
    parser.add_argument("--wrapper", type=Path)
    # `scripts/canonical-runtime.sh` names the build it assembles; the
    # catalog document itself names no build, so nothing here reads it.
    parser.add_argument("--build-id")
    parser.add_argument("--jobs", type=int, default=MAX_APP_GATE_JOBS)
    parser.add_argument("--app-cargo-jobs", type=int)
    parser.add_argument("--app-id")
    parser.add_argument("--proven-shared-test", action="append", default=[])
    # A focused VM diagnostic states its selection in two parts, so that a
    # case declaring no application at all is still a selection rather than a
    # missing one. Without the marker every app is built, which is what every
    # authoritative route does.
    parser.add_argument("--focused-vm-selection", action="store_true")
    parser.add_argument("--focused-vm-app", action="append", default=[])
    # A complete build of a clean commit takes every app payload the runtime
    # component store keeps for that commit's job keys instead of compiling it.
    parser.add_argument("--reuse-components", action="store_true")
    # The directory of one app of the user layer, which `validate` compares
    # with SeedDesk's own (`effective_apps`). Which apps a person's
    # configuration holds is the caller's to say; nothing here looks for them.
    parser.add_argument("--user-app", type=Path, action="append", default=[])
    return parser.parse_args()


def _run(arguments: argparse.Namespace) -> int:
    root = arguments.root.resolve()
    target_directory = arguments.target_directory.resolve()
    raw_app_cargo_jobs = getattr(arguments, "app_cargo_jobs", None)
    app_cargo_jobs = (
        raw_app_cargo_jobs if isinstance(raw_app_cargo_jobs, int) else None
    )
    raw_proven_shared_tests = getattr(arguments, "proven_shared_test", ())
    proven_shared_tests = (
        tuple(raw_proven_shared_tests)
        if isinstance(raw_proven_shared_tests, (list, tuple))
        else ()
    )
    raw_jobs = getattr(arguments, "jobs", MAX_APP_GATE_JOBS)
    jobs = raw_jobs if isinstance(raw_jobs, int) else MAX_APP_GATE_JOBS
    raw_app_id = getattr(arguments, "app_id", None)
    app_id = raw_app_id if isinstance(raw_app_id, str) else None
    focused_vm_selection_requested = (
        getattr(arguments, "focused_vm_selection", False) is True
    )
    raw_focused_vm_apps = getattr(arguments, "focused_vm_app", ())
    focused_vm_apps = (
        tuple(raw_focused_vm_apps)
        if isinstance(raw_focused_vm_apps, (list, tuple))
        else ()
    )
    try:
        # Every use of the catalog enters through this command, the app
        # catalog's validation job among them. Hold app manifests and their
        # copied protocol definitions to the repository's MIT license and wire
        # ABI here, so changing an app cannot silently change its license or
        # shift an older message's opcode whichever jobs the change makes
        # pending.
        validate_license_policy(root)
        validate_wayland_protocol_versions(root)
        if arguments.command != "check" and jobs != MAX_APP_GATE_JOBS:
            raise CatalogError(
                "--jobs belongs to a coordinated application check"
            )
        if app_cargo_jobs is not None and arguments.command != "gate-one":
            raise CatalogError(
                "--app-cargo-jobs belongs to an internal one-app gate"
            )
        if proven_shared_tests and arguments.command != "gate-one":
            raise CatalogError(
                "--proven-shared-test belongs only to an internal full app gate"
            )
        if focused_vm_apps and not focused_vm_selection_requested:
            raise CatalogError(
                "--focused-vm-app names part of a selection that "
                "--focused-vm-selection has to declare"
            )
        raw_user_apps = getattr(arguments, "user_app", ())
        user_apps = tuple(raw_user_apps) if isinstance(raw_user_apps, (list, tuple)) else ()
        if user_apps and arguments.command != "validate":
            raise CatalogError("--user-app belongs only to the comparison of every app, validate")
        reuse_components = getattr(arguments, "reuse_components", False) is True
        if reuse_components and arguments.command != "build":
            raise CatalogError(
                "--reuse-components belongs only to the build command"
            )
        if focused_vm_selection_requested and arguments.command != "build":
            raise CatalogError(
                "a focused VM case selection belongs only to the diagnostic "
                "runtime build, which is what assembles one guest"
            )
        for identifier in focused_vm_apps:
            if not valid_repository_app_id(identifier):
                raise CatalogError(
                    f"focused VM case application {identifier!r} is invalid"
                )
        if arguments.command == "gate-one":
            if app_id is None or not valid_repository_app_id(app_id):
                raise CatalogError(
                    f"{arguments.command} requires one valid --app-id"
                )
            if arguments.wrapper is None:
                raise CatalogError(f"{arguments.command} requires --wrapper")
            selected = load_changed_apps(root, {app_id})
            if len(selected) != 1 or selected[0].identifier != app_id:
                raise CatalogError(
                    f"app {app_id!r} is unavailable for its check"
                )
            gate_one_app(
                root,
                target_directory,
                arguments.wrapper.resolve(),
                selected[0],
                cargo_jobs=app_cargo_jobs,
                proven_shared_tests=proven_shared_tests,
            )
            return 0
        if app_id is not None:
            raise CatalogError("--app-id belongs only to an internal one-app check")
        if arguments.command in {"build", "check"}:
            if arguments.wrapper is None:
                raise CatalogError(f"{arguments.command} requires --wrapper")
            wrapper = arguments.wrapper.resolve()
            if arguments.command == "build":
                apps = build_apps(
                    root,
                    target_directory,
                    wrapper,
                    focused_vm_applications=(
                        focused_vm_apps if focused_vm_selection_requested else None
                    ),
                    reuse_components=reuse_components,
                )
            else:
                apps = check_apps(root, target_directory, wrapper, jobs)
        elif arguments.command == "validate":
            # Every app the gate sees: SeedDesk's own, with the apps of the app
            # repositories the host names and any the caller names as the user
            # layer beside them.
            apps = load_built_in_apps(root)
            user = (*(read_app(Path(directory).resolve()) for directory in user_apps), *load_repository_apps(root))
            compare_with_user_apps(root, apps, tuple(user))
        else:
            apps = load_catalog(root)
        if arguments.command != "validate":
            generate_catalog_outputs(target_directory, apps, None, app_only=False, root=root)
    except (
        CatalogError,
        LicensePolicyError,
        WaylandProtocolVersionError,
    ) as error:
        print(f"SeedDesk app catalog: {error}", file=sys.stderr)
        return 1
    return 0


def main() -> int:
    arguments = _arguments()
    try:
        return _run(arguments)
    except SchedulerInterrupted as error:
        return 128 + error.signum


if __name__ == "__main__":
    raise SystemExit(main())
