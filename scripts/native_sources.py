#!/usr/bin/env python3
"""Find, verify and adopt newer releases of the X server's pinned sources.

`scripts/xwayland_server.py` builds SeedDesk's X server from nine upstream
archives, each pinned by URL and SHA-256. A SHA-256 pin proves only that the
bytes did not change since someone pinned them, so a newer release reaches
SeedDesk here only when all of this holds:

- it is a stable release of the series the source must stay on
  (`Upstream.series_parts`), never a development snapshot or release
  candidate;
- it was published at least `MINIMUM_RELEASE_AGE` ago according to the
  upstream release listing, or the person approved that exact young release
  because an advisory names the version SeedDesk is on: an agent wrote it
  on the freshness exception list (`dependency_security.FRESHNESS_EXCEPTIONS`,
  ecosystem `native`), and on a computer that keeps young-release approvals
  the Merge Manager asks the person to confirm it before it lands;
- its detached upstream signature verifies against one of the maintainer keys
  this repository pins for that source (`scripts/release-signing-keys/`,
  `release_signatures.PinnedKeys`). A release that is unsigned, or signed by a
  key nobody pinned, is left alone with that reason;
- the source may move automatically at all (`Upstream.automatic`).

Adopting one rewrites the recipe's pin and every stated copy of the version
(`Upstream.stated`), and for the X server itself checks that SeedDesk's
patches (`X_SERVER_PATCHES`) still apply to the new release.

Before a release is adopted, its verified archive's listing is read for the
file the source's build rule starts from (`ENTRY_POINTS`): `configure` for
autotools, `meson.build` for meson. When upstream switched a source from one
of those build systems to the other, `build_rule` says so, and the recipe moves
with it; a release that no rule can build is left alone (`BuildRule`).

The same listings answer which releases exist. NVD (`advisories`) and X.Org's
own security page (`xorg_security`, `xorg_advisories`) answer which known
vulnerabilities name a pinned version; `pinned_vulnerabilities` is what
`dependency_security.py` refuses every SeedDesk build on. `pinned_releases`
answers when each pinned release was published, which the same check holds to
the 30-day age rule. The decisions per source, and why, are in `UPSTREAMS`.
"""

from __future__ import annotations

from dataclasses import dataclass, field, replace
from datetime import datetime, timezone
import ast
import hashlib
import html
import importlib.util
import json
import lzma
import os
from pathlib import Path, PurePosixPath
import re
import shutil
import subprocess
import sys
import tarfile
import tempfile
import threading
import time
from typing import Any, Iterable
from urllib.parse import quote, urljoin


_SCRIPTS_DIRECTORY = Path(__file__).resolve().parent
if str(_SCRIPTS_DIRECTORY) not in sys.path:
    sys.path.insert(0, str(_SCRIPTS_DIRECTORY))
from dependency_security import (  # noqa: E402
    MINIMUM_RELEASE_AGE,
    PrecheckError,
    PublicRecords,
    native_freshness_exception_reason,
)
import release_signatures  # noqa: E402
import atomic_file  # noqa: E402


RECIPE = "scripts/xwayland_server.py"
CURSOR_PATCH = "scripts/xwayland-cursor-shapes.patch"
HANDOFF_PATCH = "scripts/xwayland-client-handoff.patch"
#: Every SeedDesk patch the recipe applies to the X server, with what a
#: rewrite against a new release has to keep.
X_SERVER_PATCHES: tuple[tuple[str, str], ...] = (
    (CURSOR_PATCH, "recognized XFixes cursor names become Wayland cursor shapes, everything else "
     "keeps Xwayland's pixel-surface path"),
    (HANDOFF_PATCH, "-handofffd adopts each client socket received on it, authorized like a client "
     "the server accepted itself"),
)
MAX_LISTING_BYTES = 4 * 1024 * 1024
MAX_ARCHIVE_BYTES = 128 * 1024 * 1024
MAX_UNPACKED_BYTES = 1024 * 1024 * 1024
MAX_SIGNATURE_BYTES = release_signatures.MAX_SIGNATURE_BYTES
MAX_NVD_BYTES = 32 * 1024 * 1024
# rolling by design: NVD's live vulnerability service.
NVD_CVES = "https://services.nvd.nist.gov/rest/json/cves/2.0"
# not downloaded: a link to a vulnerability's page, shown to people.
NVD_WEB = "https://nvd.nist.gov/vuln/detail"
#: X.Org's own list of its security advisories: for each one, the CVEs it
#: covers and the release of each affected module that fixes them.
#: rolling by design: read for the advisories it lists now.
XORG_SECURITY = "https://www.x.org/Development/Security/"
MAX_XORG_SECURITY_BYTES = 4 * 1024 * 1024
MAX_XORG_TITLE_CHARACTERS = 300
#: NVD admits five unauthenticated requests per rolling thirty seconds, so the
#: scan asks at most one every this many seconds.
NVD_REQUEST_SPACING_SECONDS = 6.5
#: An NVD record younger than this whose versions NVD has not analysed yet is
#: reported, so a fresh advisory is not invisible until NVD catches up.
UNANALYSED_WINDOW_DAYS = 120
VERSION = re.compile(r"[0-9]+(?:\.[0-9]+)*\Z")
DATE = re.compile(r"(\d{4})-(\d{2}|[A-Z][a-z]{2})-(\d{2}) (\d{2}):(\d{2})")
MONTHS = {name: number for number, name in enumerate(
    ("Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"), start=1)}
CVE_ID = re.compile(r"CVE-\d{4}-\d{4,}\Z")


class NativeSourceError(RuntimeError):
    """A release listing, archive, signature or advisory record could not be
    read exactly."""



ALAN_COOPERSMITH = ("4A193C06D35E7C670FA4EF0BA2FB9E081F2D130E",
                    "3AB285232C46AE43D8E192F4DAB0F78EA6E7E2D2")
OLIVIER_FOURDAN = ("67DC86F2623FC5FD4BB5225D14706DBE1E4B4540",)
PETER_HUTTERER = ("3C2C43D9447D5938EF4551EBE23B7E70B467F0BF",)
ERIC_ENGESTROM = ("57551DE15B968F6341C248F68D8E31AFC32428A6",)
#: Trusted X.Org release manager keys: each signed an existing SHA-256-pinned archive (or is
#: certified by one, as 3AB28523 is by 4A193C06) and matches freedesktop.org.
#: Releases signed by anyone else are ignored.
XORG_RELEASE_MANAGERS = ALAN_COOPERSMITH + OLIVIER_FOURDAN + PETER_HUTTERER
XORG_ARCHIVE = "https://xorg.freedesktop.org/archive/individual/"


@dataclass(frozen=True)
class StatedCopy:
    """One place outside the pin that states a source's version."""

    path: str
    #: One group, matching exactly the version, exactly once in the file.
    pattern: str
    what: str


@dataclass(frozen=True)
class Upstream:

    #: `Source.name` in the recipe.
    name: str
    #: An HTTPS directory listing holding every release archive with its date.
    listing: str
    #: `xorg` and `apache` listings are Apache tables; `gnome` is GNOME's
    #: per-series directories with their `cache.json`.
    kind: str
    #: How many leading numbers of the version a release must share with the
    #: pin to be adopted automatically: 0 any release, 1 the same major
    #: version, 2 the same major.minor series.
    series_parts: int
    series_reason: str
    signing_keys: tuple[str, ...] = ()
    #: `None` when a release may move automatically; otherwise why it never does.
    never_automatic: str | None = None
    #: NVD's CPE `vendor:product` naming this source, if NVD has one.
    nvd_product: str | None = None
    #: The word NVD descriptions use for it, to find records NVD has not
    #: analysed yet; `None` when advisories do not apply to what SeedDesk takes.
    nvd_keyword: str | None = None
    advisories_not_applicable: str | None = None
    stated: tuple[StatedCopy, ...] = ()


UPSTREAMS: tuple[Upstream, ...] = (
    Upstream(
        name="xorgproto", listing=XORG_ARCHIVE + "proto/", kind="xorg", series_parts=0,
        series_reason="xorgproto is one line of protocol headers that only ever adds definitions",
        signing_keys=XORG_RELEASE_MANAGERS, nvd_keyword="xorgproto",
        stated=(StatedCopy(RECIPE, r"^- `xorgproto` ([0-9][0-9.]*), because", "the recipe's description"),),
    ),
    Upstream(
        name="libxshmfence", listing=XORG_ARCHIVE + "lib/", kind="xorg", series_parts=1,
        series_reason="an X.Org library keeps its interface within one major version",
        signing_keys=XORG_RELEASE_MANAGERS, nvd_keyword="libxshmfence",
    ),
    Upstream(
        name="libxkbfile", listing=XORG_ARCHIVE + "lib/", kind="xorg", series_parts=1,
        series_reason="an X.Org library keeps its interface within one major version",
        signing_keys=XORG_RELEASE_MANAGERS, nvd_keyword="libxkbfile",
    ),
    Upstream(
        name="libfontenc", listing=XORG_ARCHIVE + "lib/", kind="xorg", series_parts=1,
        series_reason="an X.Org library keeps its interface within one major version",
        signing_keys=XORG_RELEASE_MANAGERS, nvd_keyword="libfontenc",
    ),
    Upstream(
        name="libXfont2", listing=XORG_ARCHIVE + "lib/", kind="xorg", series_parts=1,
        series_reason="an X.Org library keeps its interface within one major version; libXfont2 "
                      "is the second major version of libXfont",
        signing_keys=XORG_RELEASE_MANAGERS, nvd_product="x:libxfont", nvd_keyword="libXfont2",
    ),
    Upstream(
        name="libepoxy", listing="https://download.gnome.org/sources/libepoxy/", kind="gnome",
        series_parts=1, series_reason="libepoxy keeps its interface within one major version",
        never_automatic="libepoxy publishes no release signature (GNOME serves only a SHA-256 "
                        "file beside the archive, and its GitHub releases carry none), so a person "
                        "or model moves this pin by hand after checking the release",
        nvd_keyword="libepoxy",
    ),
    Upstream(
        name="libxcvt", listing=XORG_ARCHIVE + "lib/", kind="xorg", series_parts=1,
        series_reason="an X.Org library keeps its interface within one major version",
        signing_keys=XORG_RELEASE_MANAGERS, nvd_keyword="libxcvt",
    ),
    Upstream(
        name="mesa", listing="https://archive.mesa3d.org/", kind="apache", series_parts=2,
        series_reason="Mesa contributes one header, GL/internal/dri_interface.h, which defines the "
                      "driver interface the X server's GLX code is compiled against; Mesa removed "
                      "it after 24.x, and the 24.0 series it is pinned to has had its final "
                      "release, so a different Mesa is a change to that interface and a model's work",
        signing_keys=ERIC_ENGESTROM,
        advisories_not_applicable="SeedDesk takes one header from Mesa and builds none of its code",
        stated=(StatedCopy(RECIPE, r"^- `mesa` ([0-9][0-9.]*), for one header", "the recipe's description"),),
    ),
    Upstream(
        name="xwayland", listing=XORG_ARCHIVE + "xserver/", kind="xorg", series_parts=2,
        series_reason="SeedDesk's cursor-shape patch, its build options and the broker's explicit "
                      "synchronisation are written and validated against Xwayland 24.1; a new "
                      "series brings new build options and dependencies, so moving to one is a "
                      "model's work",
        signing_keys=XORG_RELEASE_MANAGERS, nvd_product="x.org:xwayland", nvd_keyword="Xwayland",
        stated=(
            StatedCopy("src/compositor/applications/isolation.rs",
                       r'^pub\(super\) const MANAGED_X_SERVER_VERSION: &str = "([^"]+)";',
                       "the version the broker requires of the X server it starts"),
            StatedCopy("src/bin/seeddeskctl/contract.rs",
                       r'^pub\(crate\) const X_SERVER_VERSION: &str = "([^"]+)";',
                       "the version the controller states in its compatibility token"),
            StatedCopy("tests/vm/vm_acceptance/configuration.py", r'^X_SERVER_VERSION = "([^"]+)"$',
                       "the version the VM harness asserts in the guest"),
        ),
    ),
)


def upstream(name: str) -> Upstream:
    for candidate in UPSTREAMS:
        if candidate.name == name:
            return candidate
    raise NativeSourceError(f"no upstream policy names the pinned source {name}")




@dataclass(frozen=True)
class Pin:
    name: str
    version: str
    url: str
    sha256: str
    directory: str
    #: The recipe's build rule for it (`Source.recipe`) and the options that
    #: rule passes to `configure` or `meson setup` (`Source.options`).
    recipe: str = ""
    options: tuple[str, ...] = ()

    @property
    def archive(self) -> str:
        return self.url.rsplit("/", 1)[-1]

    def directory_at(self, version: str) -> str:
        return self.directory.replace(self.version, version)

    @property
    def prefix(self) -> str:
        head = self.archive.rsplit(self.version, 1)[0]
        if not head.endswith("-"):
            raise NativeSourceError(f"the {self.name} archive {self.archive} is not NAME-VERSION")
        return head[:-1]

    @property
    def suffix(self) -> str:
        return self.archive.rsplit(self.version, 1)[1]


def load_recipe(root: Path, text: str | None = None) -> Any:
    """Load the recipe from root (or text) under a unique module name so another checkout's pins,
    such as an upgrade preparation copy, never overwrite this process's own.
    """

    recipe = root / RECIPE
    source = recipe.read_text(encoding="utf-8") if text is None else text
    digest = hashlib.sha256(source.encode()).hexdigest()[:16]
    spec = importlib.util.spec_from_loader(f"_seeddesk_recipe_{digest}", loader=None,
                                           origin=os.fspath(recipe))
    name = spec.name
    if name in sys.modules:
        return sys.modules[name]
    module = importlib.util.module_from_spec(spec)
    module.__file__ = os.fspath(recipe)
    # Dataclasses look their own module up while they are being defined.
    sys.modules[name] = module
    try:
        exec(compile(source, os.fspath(recipe), "exec"), module.__dict__)  # noqa: S102 - the checkout's own recipe
    except BaseException:
        sys.modules.pop(name, None)
        raise
    return module


def pins(root: Path, text: str | None = None) -> dict[str, Pin]:
    return {source.name: Pin(source.name, source.version, source.url, source.sha256, source.directory,
                             source.recipe, tuple(source.options))
            for source in load_recipe(root, text).SOURCES}



#: Entry-point file in each source directory for ./configure, meson setup, or SeedDesk's single-file
#: rules.
#: A release whose archive lacks its rule's entry point cannot be built by that rule.
ENTRY_POINTS = {
    "autotools": "configure",
    "meson": "meson.build",
    "xwayland": "meson.build",
    "libxcvt": "lib/libxcvt.c",
    "dri-interface-header": "include/GL/internal/dri_interface.h",
}
#: The upstream build systems a source moves between by naming the other rule:
#: both run upstream's own build, static and installed into the same prefix.
BUILD_SYSTEMS = ("autotools", "meson")


@dataclass(frozen=True)
class BuildRule:

    #: The pin's own rule; the other upstream build system's when the release
    #: holds only that one's entry point; `None` when no rule can build it.
    recipe: str | None
    reason: str = ""


def listed_entry_points(archive: Path, directory: str) -> frozenset[str] | None:
    """
    Return ENTRY_POINTS present in directory from archive member names alone without unpacking.
    Returns None when no archive member lies in directory.
    """

    top = PurePosixPath(directory)
    wanted = {top / entry: entry for entry in set(ENTRY_POINTS.values())}
    found: set[str] = set()
    inside = False
    try:
        with tarfile.open(archive) as stream:
            for member in stream:
                path = PurePosixPath(member.name)
                inside = inside or path == top or top in path.parents
                if path in wanted and (member.isfile() or member.islnk()):
                    found.add(wanted[path])
    except (tarfile.TarError, lzma.LZMAError, OSError, EOFError) as error:
        raise NativeSourceError(f"cannot list {archive.name}: {error}") from error
    return frozenset(found) if inside else None


def build_rule(pin: Pin, version: str, archive: Path) -> BuildRule:

    entry = ENTRY_POINTS.get(pin.recipe)
    if entry is None:
        raise NativeSourceError(f"{RECIPE} builds {pin.name} with the {pin.recipe} rule, whose entry "
                                "point scripts/native_sources.py does not name")
    directory = pin.directory_at(version)
    listed = listed_entry_points(archive, directory)
    if listed is None:
        return BuildRule(None, f"its archive holds nothing in {directory}/, where the recipe builds it")
    if entry in listed:
        return BuildRule(pin.recipe)
    if pin.recipe in BUILD_SYSTEMS:
        for other in BUILD_SYSTEMS:
            if other != pin.recipe and ENTRY_POINTS[other] in listed:
                return BuildRule(other, f"upstream builds {pin.name} {version} with {other} alone: its archive "
                                        f"holds {directory}/{ENTRY_POINTS[other]} and no {directory}/{entry}, "
                                        f"which the recipe's {pin.recipe} rule runs")
        return BuildRule(None, "its archive holds neither " + " nor ".join(
            f"{directory}/{ENTRY_POINTS[rule]}" for rule in BUILD_SYSTEMS)
            + ", so no build system the recipe runs can build it")
    return BuildRule(None, f"its archive holds no {directory}/{entry}, which the recipe's own "
                           f"{pin.recipe} rule reads")




def release_key(version: str) -> tuple[int, ...]:
    if VERSION.fullmatch(version) is None:
        raise NativeSourceError(f"{version!r} is not a release number SeedDesk compares")
    return tuple(int(part) for part in version.split("."))


def is_stable(version: str) -> bool:
    """
    True if version is a stable release rather than a snapshot or candidate.
    X.Org uses X.Y.99.Z for dev snapshots and X.Y.99.90N for release candidates, and Mesa uses -rcN,
    so any letter or any component >= 99 after the first marks a non-release.
    """

    if VERSION.fullmatch(version) is None:
        return False
    return all(int(part) < 99 for part in version.split(".")[1:])


def same_series(version: str, pinned: str, parts: int) -> bool:
    return release_key(version)[:parts] == release_key(pinned)[:parts]




@dataclass(frozen=True)
class Release:
    name: str
    version: str
    url: str
    published_at: datetime
    signature_url: str | None


class RateLimit:
    """Spaces one host's requests, across every thread of this process."""

    def __init__(self, spacing: float) -> None:
        self.spacing = spacing
        self._lock = threading.Lock()
        self._next = 0.0

    def wait(self) -> None:
        with self._lock:
            now = time.monotonic()
            delay = self._next - now
            self._next = max(now, self._next) + self.spacing
        if delay > 0:
            # sleep: exempt NVD's published request rate offers nothing to wait on but time
            time.sleep(delay)


NVD_RATE = RateLimit(NVD_REQUEST_SPACING_SECONDS)


def listing_rows(text: str) -> dict[str, datetime]:

    rows: dict[str, datetime] = {}
    for row in re.split(r"(?i)<tr[\s>]", text):
        link = re.search(r'href="([^"/?#]+)"', row)
        date = DATE.search(row)
        if link is None or date is None:
            continue
        year, month, day, hour, minute = date.groups()
        month_number = int(month) if month.isdigit() else MONTHS.get(month)
        if month_number is None:
            continue
        try:
            moment = datetime(int(year), month_number, int(day), int(hour), int(minute), tzinfo=timezone.utc)
        except ValueError:
            continue
        rows[html.unescape(link.group(1))] = moment
    return rows


def _listing(records: PublicRecords, url: str) -> dict[str, datetime]:
    def validate(raw: bytes) -> None:
        try:
            text = raw.decode("utf-8")
        except UnicodeDecodeError as error:
            raise PrecheckError(f"the release listing {url} is not UTF-8") from error
        if not listing_rows(text):
            raise PrecheckError(f"the release listing {url} lists no dated files")

    try:
        raw = records.fetch(url, maximum=MAX_LISTING_BYTES, validate=validate, accept="text/html")
    except PrecheckError as error:
        raise NativeSourceError(str(error)) from error
    return listing_rows(raw.decode("utf-8"))


def releases(source: Upstream, pin: Pin, records: PublicRecords) -> list[Release]:
    """Every stable release of `source` its upstream lists, oldest first."""

    pattern = re.compile(re.escape(pin.prefix) + r"-([0-9][0-9A-Za-z.]*)" + re.escape(pin.suffix) + r"\Z")
    found: dict[str, Release] = {}
    if source.kind in ("xorg", "apache"):
        rows = _listing(records, source.listing)
        for name, moment in rows.items():
            match = pattern.fullmatch(name)
            if match is None or not is_stable(match.group(1)):
                continue
            signature = name + ".sig"
            found[match.group(1)] = Release(source.name, match.group(1), urljoin(source.listing, name),
                                            moment, urljoin(source.listing, signature) if signature in rows else None)
    elif source.kind == "gnome":
        for version, url in _gnome_versions(records, source, pin).items():
            found[version] = Release(source.name, version, url, _gnome_date(records, url), None)
    else:
        raise NativeSourceError(f"unknown listing kind {source.kind} for {source.name}")
    return sorted(found.values(), key=lambda release: release_key(release.version))


_GNOME_ARCHIVE_PATH = re.compile(r"[0-9A-Za-z._+-]+(/[0-9A-Za-z._+-]+)*")


def _gnome_versions(records: PublicRecords, source: Upstream, pin: Pin) -> dict[str, str]:
    url = urljoin(source.listing, "cache.json")

    def validate(raw: bytes) -> None:
        try:
            value = json.loads(raw)
        except ValueError as error:
            raise PrecheckError(f"GNOME's release index {url} is not JSON") from error
        if not isinstance(value, list) or len(value) < 2 or not isinstance(value[1], dict):
            raise PrecheckError(f"GNOME's release index {url} has an unexpected shape")

    try:
        document = json.loads(records.fetch(url, maximum=MAX_LISTING_BYTES, validate=validate,
                                            accept="application/json"))
    except PrecheckError as error:
        raise NativeSourceError(str(error)) from error
    versions = document[1].get(pin.prefix, {})
    found = {}
    if isinstance(versions, dict):
        for version, files in versions.items():
            archive = files.get(pin.suffix.lstrip(".")) if isinstance(files, dict) else None
            # Only a relative path of plain name characters, so every address
            # built from the index lies below the source's own listing.
            if (isinstance(version, str) and is_stable(version) and isinstance(archive, str)
                    and _GNOME_ARCHIVE_PATH.fullmatch(archive)
                    and PurePosixPath(archive).name == f"{pin.prefix}-{version}{pin.suffix}"
                    and ".." not in PurePosixPath(archive).parts):
                found[version] = urljoin(source.listing, archive)
    return found


def _gnome_date(records: PublicRecords, url: str) -> datetime:
    directory, name = url.rsplit("/", 1)
    rows = _listing(records, directory + "/")
    if name not in rows:
        raise NativeSourceError(f"GNOME's listing {directory}/ does not date {name}")
    return rows[name]




@dataclass
class NativeFinding:

    name: str
    pinned: str
    #: The release the upgrade adopts, verified, or `None`.
    adopt: Release | None = None
    sha256: str | None = None
    signer: str | None = None
    #: Why the newest eligible release is not adopted, when one is not.
    left_alone: list[str] = field(default_factory=list)
    #: The adoption is held for a model: SeedDesk's patch does not apply.
    patch_conflict: str | None = None
    #: A young release the adoption reaches only because an advisory names
    #: the pinned version; it needs the person's approval.
    security_fix: Release | None = None
    security_advisories: tuple[str, ...] = ()
    #: The approval's exact reason, once a person gave it.
    approved: str | None = None
    advisories: list["Advisory"] = field(default_factory=list)
    unanalysed: list["Advisory"] = field(default_factory=list)
    advisories_skipped: str | None = None


def describe_signer(fingerprint: str) -> str:
    names = {**{key: "Alan Coopersmith" for key in ALAN_COOPERSMITH},
             **{key: "Olivier Fourdan" for key in OLIVIER_FOURDAN},
             **{key: "Peter Hutterer" for key in PETER_HUTTERER},
             **{key: "Eric Engestrom" for key in ERIC_ENGESTROM}}
    return f"{names.get(fingerprint, 'the pinned key')} ({fingerprint})"


def choose(source: Upstream, pin: Pin, listed: list[Release], cutoff: datetime,
           advisories: list["Advisory"], approved: dict[str, str] | None = None) -> tuple[
        Release | None, Release | None, list[str]]:
    """The release to adopt, a young release that fixes an advisory, and what
    holds every other newer release back.

    The release to adopt is the newest one of the source's series published by
    `cutoff`, unless the freshness exception list names a younger one
    (`approved`, by version). When advisories name the pinned version and
    that release does not reach the newest fix, the oldest young release of
    the series that does is reported as a security fix, which only the person
    can approve, in a conversation with an agent.
    """

    approved = approved or {}
    newer = [release for release in listed if release_key(release.version) > release_key(pin.version)]
    on_series = [release for release in newer if same_series(release.version, pin.version, source.series_parts)]
    off_series = [release for release in newer if release not in on_series]
    series = ".".join(pin.version.split(".")[:source.series_parts])
    notes = []
    if off_series:
        notes.append(f"{source.name} {off_series[-1].version} is out, but SeedDesk stays on {series}.x "
                     f"automatically because {source.series_reason}")
    old_enough = [release for release in on_series if release.published_at <= cutoff]
    young = [release for release in on_series if release.published_at > cutoff]
    chosen = old_enough[-1] if old_enough else None
    approved_young = [release for release in young if release.version in approved]
    if approved_young and (chosen is None or release_key(approved_young[-1].version) > release_key(chosen.version)):
        chosen = approved_young[-1]
    security = None
    fixes = [advisory.fixed for advisory in advisories if advisory.fixed is not None]
    if fixes:
        needed = max(fixes, key=release_key)
        if chosen is None or release_key(chosen.version) < release_key(needed):
            fixing = [release for release in young if release_key(release.version) >= release_key(needed)]
            if fixing:
                security = fixing[0]
            else:
                notes.append(f"no {source.name} {series}.x release SeedDesk can adopt fixes "
                             f"{', '.join(advisory.identifier for advisory in advisories if advisory.fixed)} "
                             f"yet; the fix is {needed}")
    waiting = [release for release in young if release is not security
               and (chosen is None or release_key(release.version) > release_key(chosen.version))]
    if waiting:
        notes.append(f"{source.name} {waiting[-1].version} was published {waiting[-1].published_at:%Y-%m-%d}, "
                     f"less than {MINIMUM_RELEASE_AGE.days} days ago")
    return chosen, security, notes




def download(records: PublicRecords, url: str, maximum: int) -> bytes:
    try:
        return records.fetch(url, maximum=maximum, cache=False, accept="application/octet-stream")
    except PrecheckError as error:
        raise NativeSourceError(str(error)) from error


def verified_archive(source: Upstream, release: Release, records: PublicRecords, scratch: Path,
                     *, verifier: Any = None) -> tuple[Path, str, str]:
    """Fetch one release and its signature, and verify them before anything
    reads the archive. Answers the archive's path, SHA-256 and signer."""

    if release.signature_url is None:
        raise release_signatures.SignatureError(
            f"{source.name} {release.version} has no signature in its upstream listing")
    signature = download(records, release.signature_url, MAX_SIGNATURE_BYTES)
    raw = download(records, release.url, MAX_ARCHIVE_BYTES)
    scratch.mkdir(parents=True, exist_ok=True)
    path = scratch / release.url.rsplit("/", 1)[-1]
    atomic_file.write_bytes(path, raw)
    verifier = verifier or release_signatures.PinnedKeys(source.signing_keys)
    signer = verifier.verify(path, signature)
    return path, hashlib.sha256(raw).hexdigest(), signer.primary_key


def unpack(archive: Path, destination: Path) -> Path:
    """Unpack a verified source archive below `destination`, refusing links,
    devices and paths outside its one top directory."""

    destination.mkdir(parents=True, exist_ok=True)
    total = 0
    top = None
    try:
        with tarfile.open(archive) as stream:
            members = []
            for member in stream:
                path = PurePosixPath(member.name)
                if path.is_absolute() or ".." in path.parts or not path.parts:
                    raise NativeSourceError(f"{archive.name} holds an unsafe path: {member.name}")
                if top is None:
                    top = path.parts[0]
                if path.parts[0] != top or not (member.isfile() or member.isdir()):
                    raise NativeSourceError(f"{archive.name} holds something other than files below {top}/")
                total += member.size
                if total > MAX_UNPACKED_BYTES:
                    raise NativeSourceError(f"{archive.name} unpacks larger than SeedDesk reads")
                members.append(member)
            stream.extractall(destination, members=members, filter="data")
    except (tarfile.TarError, lzma.LZMAError, OSError, EOFError) as error:
        raise NativeSourceError(f"cannot unpack {archive.name}: {error}") from error
    if top is None:
        raise NativeSourceError(f"{archive.name} is empty")
    return destination / top


def archive_files(archive: Path) -> dict[str, bytes]:
    """Every file of a verified source archive, by its path below the
    archive's one top directory, read without unpacking it, under the same
    limits as `unpack`."""

    files: dict[str, bytes] = {}
    total = 0
    top = None
    try:
        with tarfile.open(archive) as stream:
            for member in stream:
                path = PurePosixPath(member.name)
                if path.is_absolute() or ".." in path.parts or not path.parts:
                    raise NativeSourceError(f"{archive.name} holds an unsafe path: {member.name}")
                top = top or path.parts[0]
                if path.parts[0] != top or not (member.isfile() or member.isdir()):
                    raise NativeSourceError(f"{archive.name} holds something other than files below {top}/")
                if member.isdir() or len(path.parts) < 2:
                    continue
                total += member.size
                if total > MAX_UNPACKED_BYTES:
                    raise NativeSourceError(f"{archive.name} unpacks larger than SeedDesk reads")
                content = stream.extractfile(member)
                files[PurePosixPath(*path.parts[1:]).as_posix()] = content.read() if content else b""
    except (tarfile.TarError, lzma.LZMAError, OSError, EOFError) as error:
        raise NativeSourceError(f"cannot read {archive.name}: {error}") from error
    return files


def patch_applies(tree: Path, patch: Path) -> tuple[bool, str]:
    """Whether SeedDesk's patch applies to an unpacked release, as the build
    applies it, and what `patch` said."""

    completed = subprocess.run(
        ["patch", "--dry-run", "--batch", "--forward", "--strip=1", "--input", os.fspath(patch)],
        cwd=tree, capture_output=True, text=True, check=False,
        env={"PATH": "/usr/bin:/bin", "LC_ALL": "C"},
    )
    return completed.returncode == 0, (completed.stdout + completed.stderr).strip()




@dataclass(frozen=True)
class Advisory:
    identifier: str
    summary: str
    published: str
    #: The first release no longer affected, when the record says.
    fixed: str | None
    #: Unknown pinned-version applicability: "not-analysed" or "no-product".
    applicability_unknown: str | None = None
    published_at: datetime | None = None
    #: Who NVD says filed the record: its `sourceIdentifier`, usually the
    #: numbering authority's address.
    filed_by: str | None = None
    #: Where the record comes from: "NVD", or "X.Org" for an advisory on
    #: X.Org's own security page.
    origin: str = "NVD"
    #: The record's public page, when it is not NVD's page for `identifier`.
    reference: str | None = None

    @property
    def url(self) -> str:
        if self.reference is not None:
            return self.reference
        return f"{NVD_WEB}/{quote(self.identifier, safe='')}"


def _nvd(records: PublicRecords, query: str) -> list[dict]:
    url = f"{NVD_CVES}?{query}"

    def validate(raw: bytes) -> None:
        try:
            value = json.loads(raw)
        except ValueError as error:
            raise PrecheckError(f"NVD answered {url} with something other than JSON") from error
        if not isinstance(value, dict) or not isinstance(value.get("vulnerabilities"), list):
            raise PrecheckError(f"NVD answered {url} without a vulnerability list")
        if value.get("totalResults", 0) > len(value["vulnerabilities"]):
            raise PrecheckError(f"NVD paginated {url}, which SeedDesk does not follow")

    try:
        raw = records.fetch(url, maximum=MAX_NVD_BYTES, validate=validate, accept="application/json",
                            before=NVD_RATE.wait)
    except PrecheckError as error:
        raise NativeSourceError(str(error)) from error
    found = []
    for entry in json.loads(raw)["vulnerabilities"]:
        record = entry.get("cve") if isinstance(entry, dict) else None
        if isinstance(record, dict) and isinstance(record.get("id"), str) and CVE_ID.fullmatch(record["id"]):
            found.append(record)
    return found


def _summary(record: dict) -> str:
    for description in record.get("descriptions", []):
        if isinstance(description, dict) and description.get("lang") == "en" \
                and isinstance(description.get("value"), str):
            # Sanitize untrusted NVD text: keep only printable non-breaking characters so control,
            # format (zero-width, bidirectional, tag), or line-separating characters cannot spoof or
            # break the quoted display line.
            printable = "".join(char if char.isprintable() else " " for char in description["value"])
            text = " ".join(printable.split())
            return text if len(text) <= 300 else text[:297] + "..."
    return "NVD gives no description."


def _published_at(record: dict) -> datetime | None:
    """NVD's publication time of `record`; NVD writes UTC without an offset."""

    value = record.get("published")
    if not isinstance(value, str):
        return None
    try:
        published = datetime.fromisoformat(value.replace("Z", "+00:00"))
    except ValueError:
        return None
    return published.replace(tzinfo=timezone.utc) if published.tzinfo is None else published.astimezone(timezone.utc)


def _filed_by(record: dict) -> str | None:

    value = record.get("sourceIdentifier")
    if not isinstance(value, str):
        return None
    text = " ".join("".join(char if char.isprintable() else " " for char in value).split())[:100]
    return text or None


def _criteria_product(criteria: str) -> tuple[str, str] | None:
    parts = criteria.split(":")
    if len(parts) < 6 or parts[:3] != ["cpe", "2.3", "a"]:
        return None
    return f"{parts[3]}:{parts[4]}", parts[5]


def affects(record: dict, product: str, version: str) -> tuple[bool, str | None]:
    """Whether one NVD record names `version` of `product` as vulnerable, and
    the first release it names as fixed."""

    pinned = release_key(version)
    affected = False
    fixed: str | None = None
    for configuration in record.get("configurations", []) or []:
        for node in configuration.get("nodes", []) if isinstance(configuration, dict) else []:
            for match in node.get("cpeMatch", []) if isinstance(node, dict) else []:
                if not isinstance(match, dict) or not match.get("vulnerable"):
                    continue
                named = _criteria_product(str(match.get("criteria", "")))
                if named is None or named[0] != product:
                    continue
                exact = named[1]
                try:
                    if exact not in ("*", "-"):
                        if release_key(exact) == pinned:
                            affected = True
                        continue
                    lower = match.get("versionStartIncluding"), match.get("versionStartExcluding")
                    upper = match.get("versionEndIncluding"), match.get("versionEndExcluding")
                    if lower[0] and pinned < release_key(lower[0]):
                        continue
                    if lower[1] and pinned <= release_key(lower[1]):
                        continue
                    if upper[0] and pinned > release_key(upper[0]):
                        continue
                    if upper[1] and pinned >= release_key(upper[1]):
                        continue
                except NativeSourceError:
                    # A range NVD wrote in a form SeedDesk cannot compare is
                    # counted as affecting the pin rather than dropped.
                    affected = True
                    continue
                affected = True
                if upper[1]:
                    if fixed is None or release_key(upper[1]) > release_key(fixed):
                        fixed = upper[1]
    return affected, fixed


def advisories(source: Upstream, pin: Pin, records: PublicRecords,
               now: datetime, *, analysed_only: bool = False) -> tuple[list[Advisory], list[Advisory]]:
    """
    Return (confirmed_pin_advisories, unknown_applicability_advisories); the second list holds
    recent unanalysed records and any-age keyword matches for unmapped sources (none establishes a
    fix).
    analysed_only queries NVD only for analysed version ranges that can name the pin, which is all a
    build refuses on.
    """

    if source.advisories_not_applicable:
        return [], []
    found: dict[str, Advisory] = {}
    if source.nvd_product:
        for record in _nvd(records, f"virtualMatchString=cpe:2.3:a:{source.nvd_product}"):
            hit, fixed = affects(record, source.nvd_product, pin.version)
            if hit:
                found[record["id"]] = Advisory(record["id"], _summary(record),
                                               _published_date(record), fixed,
                                               published_at=_published_at(record), filed_by=_filed_by(record))
    unanalysed: dict[str, Advisory] = {}
    if source.nvd_keyword and not analysed_only:
        for record in _nvd(records, f"keywordSearch={quote(source.nvd_keyword)}"):
            if record["id"] in found or source.nvd_keyword.casefold() not in _summary(record).casefold():
                continue
            published = _published_date(record)
            if record.get("configurations"):
                if not source.nvd_product:
                    unanalysed[record["id"]] = Advisory(record["id"], _summary(record), published, None, "no-product")
                continue
            try:
                age = now - datetime.strptime(published, "%Y-%m-%d").replace(tzinfo=timezone.utc)
            except ValueError:
                continue
            if age.days <= UNANALYSED_WINDOW_DAYS:
                unanalysed[record["id"]] = Advisory(record["id"], _summary(record), published, None, "not-analysed")
    return (sorted(found.values(), key=lambda advisory: advisory.identifier),
            sorted(unanalysed.values(), key=lambda advisory: advisory.identifier))



#: One advisory on the page: `<li><p>TITLE</p><ul>ITEMS</ul></li>`, the
#: layout X.Org's wiki gives every advisory after X.Org 7.7.
_XORG_ENTRY = re.compile(r"<li>\s*<p>(.*?)</p>\s*<ul>(.*?)</ul>\s*</li>", re.S)
_XORG_ITEM = re.compile(r"<li>(.*?)</li>", re.S)
_XORG_FIXED = re.compile(r"Fixed in:?\s+(.+)\Z", re.S)
#: A module's release as the page names it, "xwayland 24.1.15" or
#: "libfontenc-1.1.10".
_XORG_RELEASE = re.compile(r"([A-Za-z][A-Za-z0-9_+.]*(?:-[A-Za-z][A-Za-z0-9_+.]*)*)[ -]([0-9]+(?:\.[0-9]+)+)\Z")
def _published_date(record: dict[str, Any]) -> str:

    published = str(record.get("published", ""))[:10]
    return published if _NVD_DATE.fullmatch(published) else ""


_NVD_DATE = re.compile(r"[0-9]{4}-[0-9]{2}-[0-9]{2}")
#: The only advisory address kept from X.Org's security page: an announcement
#: in the xorg-announce archive, the form every advisory there links to.
_XORG_ANNOUNCEMENT = re.compile(r"https://lists\.x\.org/archives/xorg-announce/[0-9]{4}-[A-Za-z]+/[0-9]{6}\.html")
_XORG_LINK = re.compile(r'<a\s[^>]*href="(https://[^"\s<>]+)"[^>]*>\s*the advisory\s*</a>', re.S)
_CVE = re.compile(r"CVE-\d{4}-\d{4,}")


@dataclass(frozen=True)
class XorgAdvisory:
    """One advisory on X.Org's security page."""

    #: Its heading, X.Org's own text, kept printable and quoted wherever it
    #: is shown.
    title: str
    cves: tuple[str, ...]
    #: Each module release the advisory names as the fix, `(module, version)`.
    fixes: tuple[tuple[str, str], ...]
    #: The announcement it links to, or the page itself.
    reference: str


def _page_text(fragment: str) -> str:
    text = html.unescape(re.sub(r"<[^>]*>", " ", fragment))
    return " ".join("".join(char if char.isprintable() else " " for char in text).split())


def parse_xorg_security(text: str) -> list[XorgAdvisory]:
    """Every advisory on X.Org's security page that names a fixed release.

    A page that no longer has the layout this reads, so that no advisory with
    a fixed release can be found in it, raises rather than reading as a page
    that names nothing: a build must never pass because the page changed.
    """

    if 'id="securityadvisories"' not in text:
        raise NativeSourceError(f"X.Org's security page {XORG_SECURITY} no longer has its "
                                "Security Advisories heading, so SeedDesk cannot read it")
    found = []
    for title, body in _XORG_ENTRY.findall(text):
        cves: dict[str, None] = {}
        fixes: dict[tuple[str, str], None] = {}
        for item in _XORG_ITEM.findall(body):
            words = _page_text(item)
            cves.update(dict.fromkeys(_CVE.findall(words)))
            fixed = _XORG_FIXED.match(words)
            if fixed is None:
                continue
            for part in re.split(r",\s*|\s+and\s+", fixed.group(1)):
                release = _XORG_RELEASE.fullmatch(part.strip())
                if release is not None:
                    fixes[(release.group(1), release.group(2))] = None
        if not fixes:
            continue
        link = _XORG_LINK.search(body)
        address = html.unescape(link.group(1)) if link else XORG_SECURITY
        if not _XORG_ANNOUNCEMENT.fullmatch(address):
            address = XORG_SECURITY
        heading = _page_text(title)
        if len(heading) > MAX_XORG_TITLE_CHARACTERS:
            heading = heading[:MAX_XORG_TITLE_CHARACTERS - 3] + "..."
        found.append(XorgAdvisory(heading, tuple(cves), tuple(fixes),
                                  address))
    if not found:
        raise NativeSourceError(f"X.Org's security page {XORG_SECURITY} lists no advisory in the layout "
                                "SeedDesk reads, so SeedDesk cannot tell which releases it names")
    return found


def xorg_security(records: PublicRecords) -> list[XorgAdvisory]:
    """X.Org's security page, read through the shared public-record cache."""

    def validate(raw: bytes) -> None:
        try:
            parse_xorg_security(raw.decode("utf-8"))
        except UnicodeDecodeError as error:
            raise PrecheckError(f"X.Org's security page {XORG_SECURITY} is not UTF-8") from error
        except NativeSourceError as error:
            raise PrecheckError(str(error)) from error

    try:
        raw = records.fetch(XORG_SECURITY, maximum=MAX_XORG_SECURITY_BYTES, validate=validate,
                            accept="text/html")
    except PrecheckError as error:
        raise NativeSourceError(str(error)) from error
    return parse_xorg_security(raw.decode("utf-8"))


def xorg_advisories(source: Upstream, pin: Pin, page: list[XorgAdvisory]) -> list[Advisory]:
    """
    Return X.Org advisories affecting pin: lists a fix for the module, pin < newest listed fix, and
    no listed fix in pin's major.minor series is <= pin.
    E.g., fixed in 24.1.15 and 25.0.3 matches 24.1.14 and 25.0.2, not 24.1.15 or 25.0.3.
    """

    if source.advisories_not_applicable:
        return []
    pinned = release_key(pin.version)
    found = []
    for advisory in page:
        fixed = [version for module, version in advisory.fixes if module.casefold() == source.name.casefold()]
        if not fixed:
            continue
        keys = sorted(release_key(version) for version in fixed)
        if pinned >= keys[-1] or any(key <= pinned and key[:2] == pinned[:2] for key in keys):
            continue
        later = [key for key in keys if key > pinned]
        first = next((key for key in later if key[:2] == pinned[:2]), later[0])
        identifier = (f"X.Org's advisory for {', '.join(advisory.cves)}" if advisory.cves
                      else "an X.Org advisory")
        found.append(Advisory(identifier, advisory.title, "", ".".join(str(part) for part in first),
                              origin="X.Org", reference=advisory.reference))
    return found


def pinned_versions(text: str) -> dict[str, tuple[str, str]]:
    """
    Return {name: (version, sha256)} by AST-parsing recipe text without running it.
    Executing the recipe would pull every module it imports into the build's dependency check.
    """

    tree = ast.parse(text)
    constants = {node.targets[0].id: node.value.value for node in tree.body
                 if isinstance(node, ast.Assign) and len(node.targets) == 1
                 and isinstance(node.targets[0], ast.Name) and isinstance(node.value, ast.Constant)
                 and isinstance(node.value.value, str)}
    found: dict[str, tuple[str, str]] = {}
    for node in ast.walk(tree):
        if not (isinstance(node, ast.Call) and getattr(node.func, "id", None) == "Source"):
            continue
        values = {}
        for keyword in node.keywords:
            if keyword.arg in ("name", "version", "sha256"):
                value = keyword.value
                if isinstance(value, ast.Name) and value.id in constants:
                    values[keyword.arg] = constants[value.id]
                elif isinstance(value, ast.Constant) and isinstance(value.value, str):
                    values[keyword.arg] = value.value
                else:
                    raise NativeSourceError(f"{RECIPE} states a {keyword.arg} that is not a literal")
        if set(values) != {"name", "version", "sha256"} or values["name"] in found \
                or VERSION.fullmatch(values["version"]) is None:
            raise NativeSourceError(f"{RECIPE} pins a source SeedDesk cannot read without running it")
        found[values["name"]] = (values["version"], values["sha256"])
    return found


@dataclass(frozen=True)
class PinnedVulnerability:

    name: str
    version: str
    sha256: str
    advisories: tuple[Advisory, ...]


def pinned_vulnerabilities(recipe: str, records: PublicRecords, now: datetime) -> list[PinnedVulnerability]:
    """Every pinned source of the recipe text `recipe` that a known advisory
    names: an NVD record whose analysed version ranges include the pin, or an
    advisory on X.Org's own security page.

    An NVD record NVD has not analysed yet is never enough on its own; X.Org's
    page names a release of its modules as soon as it publishes the fix.
    Any record that cannot be read raises.
    """

    stated = pinned_versions(recipe)
    missing = [source.name for source in UPSTREAMS if source.name not in stated]
    if missing:
        raise NativeSourceError(f"{RECIPE} no longer pins {', '.join(missing)}")
    page = xorg_security(records)
    found = []
    for source in UPSTREAMS:
        version, sha256 = stated[source.name]
        pin = Pin(source.name, version, "", sha256, "")
        named = list(xorg_advisories(source, pin, page))
        if source.nvd_product and not source.advisories_not_applicable:
            named += advisories(source, pin, records, now, analysed_only=True)[0]
        if named:
            found.append(PinnedVulnerability(source.name, version, sha256, tuple(named)))
    return found


ARCHIVE_SUFFIXES = (".tar.xz", ".tar.gz", ".tar.bz2")


@dataclass(frozen=True)
class PinnedRelease:

    name: str
    version: str
    sha256: str
    published_at: datetime
    listing: str


def pinned_releases(recipe: str, records: PublicRecords) -> list[PinnedRelease]:
    """Every pinned source of the recipe text `recipe` with its publication
    time, read from the upstream listing `UPSTREAMS` names and never from a
    URL the recipe states. A release its listing does not date raises."""

    stated = pinned_versions(recipe)
    found = []
    for source in UPSTREAMS:
        if source.name not in stated:
            raise NativeSourceError(f"{RECIPE} no longer pins {source.name}")
        version, sha256 = stated[source.name]
        found.append(PinnedRelease(source.name, version, sha256,
                                   _published(source, version, records), source.listing))
    return found


def _published(source: Upstream, version: str, records: PublicRecords) -> datetime:
    """When upstream published `version`: the latest time among its archives."""

    dates = []
    for suffix in ARCHIVE_SUFFIXES:
        archive = f"{source.name}-{version}{suffix}"
        if source.kind == "gnome":
            pin = Pin(source.name, version, urljoin(source.listing, archive), "", "")
            url = _gnome_versions(records, source, pin).get(version)
            if url is not None:
                dates.append(_gnome_date(records, url))
        else:
            moment = _listing(records, source.listing).get(archive)
            if moment is not None:
                dates.append(moment)
    if not dates:
        raise NativeSourceError(f"{source.listing} does not date {source.name} {version}")
    return max(dates)




def _source_call(tree: ast.Module, name: str) -> ast.Call:
    for node in ast.walk(tree):
        if isinstance(node, ast.Call) and getattr(node.func, "id", None) == "Source":
            for keyword in node.keywords:
                if keyword.arg == "name" and isinstance(keyword.value, ast.Constant) \
                        and keyword.value.value == name:
                    return node
    raise NativeSourceError(f"{RECIPE} pins no source named {name}")


def _offset(lines: list[str], line: int, column: int) -> int:
    """The string index of an `ast` position, whose column counts UTF-8 bytes."""
    return sum(len(text) for text in lines[:line - 1]) + len(lines[line - 1].encode("utf-8")[:column].decode("utf-8"))


def rewrite_recipe(text: str, pin: Pin, version: str, sha256: str, recipe: str | None = None) -> str:
    """
    Rewrite pin to version/sha256 (and optional recipe) without altering anything else, handling
    both inline literals and XWAYLAND_VERSION.
    Reloads the output to verify it pins the new release and leaves every other source unchanged.
    """

    tree = ast.parse(text)
    call = _source_call(tree, pin.name)
    lines = text.splitlines(keepends=True)
    edits: list[tuple[int, int, str]] = []
    for keyword in call.keywords:
        value = keyword.value
        if keyword.arg == "sha256":
            if not isinstance(value, ast.Constant) or value.value != pin.sha256:
                raise NativeSourceError(f"the {pin.name} pin's checksum is not one literal")
            start = _offset(lines, value.lineno, value.col_offset)
            end = _offset(lines, value.end_lineno, value.end_col_offset)
            edits.append((start, end, json.dumps(sha256)))
        elif keyword.arg == "recipe" and recipe not in (None, pin.recipe):
            if not isinstance(value, ast.Constant) or value.value != pin.recipe:
                raise NativeSourceError(f"the {pin.name} pin's recipe is not one literal")
            start = _offset(lines, value.lineno, value.col_offset)
            end = _offset(lines, value.end_lineno, value.end_col_offset)
            edits.append((start, end, json.dumps(recipe)))
        elif keyword.arg in ("version", "url", "directory") and isinstance(value, ast.Constant):
            if not isinstance(value.value, str) or pin.version not in value.value:
                raise NativeSourceError(f"the {pin.name} pin's {keyword.arg} does not state its version")
            start = _offset(lines, value.lineno, value.col_offset)
            end = _offset(lines, value.end_lineno, value.end_col_offset)
            written = text[start:end]
            if written.count(pin.version) != 1:
                raise NativeSourceError(f"the {pin.name} pin's {keyword.arg} states its version ambiguously")
            edits.append((start, end, written.replace(pin.version, version)))
    if pin.name == "xwayland":
        constant = re.compile(r'^XWAYLAND_VERSION = "([^"]+)"$', re.M)
        matches = list(constant.finditer(text))
        if len(matches) != 1 or matches[0].group(1) != pin.version:
            raise NativeSourceError(f"{RECIPE} does not state XWAYLAND_VERSION exactly once")
        edits.append((matches[0].start(1), matches[0].end(1), version))
    rewritten = text
    for start, end, replacement in sorted(edits, reverse=True):
        rewritten = rewritten[:start] + replacement + rewritten[end:]
    return rewritten


def rewrite_stated(text: str, copy: StatedCopy, old: str, new: str) -> str:
    matches = list(re.finditer(copy.pattern, text, re.M))
    if len(matches) != 1:
        raise NativeSourceError(f"{copy.path} must state {copy.what} exactly once")
    if matches[0].group(1) != old:
        raise NativeSourceError(f"{copy.path} states {matches[0].group(1)} as {copy.what}, not the pinned {old}")
    return text[:matches[0].start(1)] + new + text[matches[0].end(1):]


def adopt(root: Path, source: Upstream, pin: Pin, version: str, sha256: str,
          files: dict[str, str] | None = None, recipe: str | None = None) -> dict[str, str]:
    """
    Return updated file contents (writing nothing to disk) moving source to version and optionally
    recipe (restricted to BUILD_SYSTEMS).
    Pass prior files to chain multi-source updates.
    """

    files = dict(files or {})

    def current(path: str) -> str:
        return files[path] if path in files else (root / path).read_text(encoding="utf-8")

    recipe = recipe or pin.recipe
    if recipe != pin.recipe and {recipe, pin.recipe} != set(BUILD_SYSTEMS):
        raise NativeSourceError(f"{pin.name} cannot move from the {pin.recipe} rule to the {recipe} rule")
    before = pins(root, current(RECIPE))
    if before.get(pin.name) != pin:
        raise NativeSourceError(f"{RECIPE} no longer pins {pin.name} {pin.version}")
    files[RECIPE] = rewrite_recipe(current(RECIPE), pin, version, sha256, recipe)
    for copy in source.stated:
        files[copy.path] = rewrite_stated(current(copy.path), copy, pin.version, version)
    expected = {**before, pin.name: replace(pin, version=version, sha256=sha256,
                                            url=pin.url.replace(pin.version, version),
                                            directory=pin.directory_at(version), recipe=recipe)}
    if pins(root, files[RECIPE]) != expected:
        raise NativeSourceError(f"rewriting the {pin.name} pin would change more than its own release")
    return files


def current_recipe(root: Path) -> str:
    return (root / RECIPE).read_text(encoding="utf-8")


def stated_versions(root: Path) -> dict[tuple[str, str], str]:
    """Every stated copy's version as it stands, by (source, path)."""

    found = {}
    for source in UPSTREAMS:
        for copy in source.stated:
            matches = list(re.finditer(copy.pattern, (root / copy.path).read_text(encoding="utf-8"), re.M))
            if len(matches) != 1:
                raise NativeSourceError(f"{copy.path} must state {copy.what} exactly once")
            found[(source.name, copy.path)] = matches[0].group(1)
    return found


def native_archive_cache(root: Path) -> Path:
    """Where the recipe's own `download` looks for a verified archive first,
    and where the notices are read from: `third_party_archives.NATIVE_ARCHIVES`
    in the checkout."""
    return root / "target/seeddesk-xwayland/archives"
