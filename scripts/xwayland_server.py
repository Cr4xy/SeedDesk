#!/usr/bin/env python3
"""Build SeedDesk's own exact X server from pinned upstream releases.

SeedDesk hosts every X11 application on an X server it starts itself, one per
launch. Which X server that is decides whether those applications can say when
they have finished drawing and what the pointer over their windows means. A
client hands the compositor a buffer whose GPU work may not have landed, and on
a driver that attaches no fence to the buffer itself — the NVIDIA stack is one
— the only way to say so is `linux-drm-syncobj-v1`. Xwayland gained that in
24.1; Ubuntu Noble packages 23.2.6 and never will ship a newer one, so an X
server taken off this machine cannot carry the acquire point the compositor
already knows how to wait on, and every X11 application intermittently shows a
frame from a previous repaint.

Upstream Xwayland also turns every X cursor into an anonymous pixel surface.
That loses the XFixes name programs and toolkits put on standard cursors, so a
desktop which deliberately owns cursor artwork cannot tell a link hand from an
arrow. The small patch beside this recipe translates recognized semantic X
cursor names to the standard Wayland cursor-shape protocol and retains
Xwayland's pixel-surface path for everything custom or unnamed.

Every launch's applications reach their own X server under the one name `:0`,
although the session runs one server per launch. The broker therefore accepts
connections to `:0` itself and hands each accepted client socket to the right
launch's server. The second patch adds the `-handofffd` option that receives
those sockets. Upstream's own routine for an already-open client skips
authorization; the patch's does not, so a handed-over client is judged by
the same access control as a client the server accepted itself.

So SeedDesk owns the X server exactly, the way it owns the rest of its release
outputs: a fixed list of upstream source archives, each named by URL and
SHA-256, built here into one self-contained executable. Nothing here is
resolved at build time — no version range, no distribution package, no branch,
no repository checkout. An archive whose bytes do not hash to the pin recorded
below is refused before it is unpacked.

The executable this produces links every pinned library statically, so the
artifact the gate validates, the controller installs, and the broker executes
is one file. What it still resolves at runtime is the ordinary shared library
set any program on this machine resolves — libc, libm, libwayland-client,
libGL, libgbm, libdrm, libX11 and their own dependencies — plus `xkbcomp` and
the XKB data below `/usr/share/X11/xkb`, which the X server executes and reads
when it compiles a keymap. `seeddeskctl preflight` states that contract for the
host, and the VM harness installs it explicitly in the guest.

Two of the nine pinned sources are here because Ubuntu Noble cannot supply what
Xwayland 24.1 needs:

- `xorgproto` 2026.1, because Noble's `x11proto-dev` stops at Present 1.3 and
  DRI3 1.3, and the syncobj work Xwayland 24.1 does is DRI3 1.4;
- `mesa` 24.0.9, for one header. `GL/internal/dri_interface.h` is what the X
  server's GLX code includes, and Mesa removed it after 24.x, so a machine
  whose Mesa has moved on no longer has it installed. Only that one file is
  taken out of the archive; nothing in Mesa is built.

SeedDesk supplies the build rule for exactly one pinned source. Upstream
libxcvt declares only a shared library, and a shared library beside the server
would make the artifact a directory rather than a file. Its one translation
unit is compiled here into a static archive instead. The source is the exact
pinned upstream release either way.
"""

from __future__ import annotations

import argparse
import dataclasses
import hashlib
import json
import os
from pathlib import Path
import shutil
import stat
import subprocess
import sys
import tempfile
import atomic_file
import host_requirements
import host_repair
import native_toolchain
import native_archive_cache


#: Bumped only when the meaning of the cache receipt changes. The recipe itself
#: is identified by this file's own digest, so an edit here already invalidates
#: every cached build. Schema 3 receipts name the installed native inputs the
#: server was built with (`native_input_identity`).
RECEIPT_SCHEMA = 3

#: The exact X server release this repository builds and installs. The broker
#: requires this same string from the server it is about to make the only one
#: it can start, so a managed server that is not this one never hosts an
#: application.
XWAYLAND_VERSION = "24.1.15"

#: An exact build marker printed by ``Xwayland -version``. The upstream
#: release alone is no longer the complete runtime contract: this repository's
#: source patches are what preserve standard X cursor meaning across Xwayland
#: and let the broker hand `:0` clients to a launch's own server.
XWAYLAND_BUILD = "SeedDesk managed Xwayland cursor shapes 1, client handoff 1"

#: The bounded source changes SeedDesk applies to the exact upstream archive.
#: Their bytes are part of the recipe identity and manifest, so a changed patch
#: can neither reuse nor masquerade as a prior cached executable.
XWAYLAND_CURSOR_SHAPES_PATCH = Path(__file__).with_name(
    "xwayland-cursor-shapes.patch"
)
XWAYLAND_CLIENT_HANDOFF_PATCH = Path(__file__).with_name(
    "xwayland-client-handoff.patch"
)


@dataclasses.dataclass(frozen=True)
class SourcePatch:
    """One SeedDesk change to the pinned X server, in the order it applies."""

    #: The manifest key naming it.
    name: str
    path: Path
    #: What it keeps, for the manifest's reader.
    purpose: str
    #: What the build says it is doing while it applies.
    step: str


XWAYLAND_PATCHES: tuple[SourcePatch, ...] = (
    SourcePatch(
        name="cursor_shapes_patch",
        path=XWAYLAND_CURSOR_SHAPES_PATCH,
        purpose="preserve recognized XFixes cursor names as standard "
        "Wayland cursor shapes",
        step="adding standard cursor-shape support to the pinned X server",
    ),
    SourcePatch(
        name="client_handoff_patch",
        path=XWAYLAND_CLIENT_HANDOFF_PATCH,
        purpose="adopt client sockets the broker accepted on :0 and hands "
        "over through -handofffd, authorized like clients the server accepts",
        step="adding client handoff to the pinned X server",
    ),
)

#: Where a Mesa installation keeps the DRI drivers the X server's GLX code
#: loads. Xwayland's build takes the directory from Mesa's own `dri.pc`, which
#: Mesa no longer installs, so SeedDesk states it and refuses to guess.
DRI_DRIVER_DIRECTORIES = (
    "/usr/lib/x86_64-linux-gnu/dri",
    "/usr/lib64/dri",
    "/usr/lib/dri",
)

#: Where the X server finds its keyboard description data, the `xkbcomp` that
#: compiles it, and where it writes a compiled keymap. The server falls back to
#: a temporary directory when the third is not writable by the desktop user,
#: which it is not on an ordinary machine.
XKB_DIRECTORY = "/usr/share/X11/xkb"
XKB_BIN_DIRECTORY = "/usr/bin"
XKB_OUTPUT_DIRECTORY = "/usr/share/X11/xkb/compiled"
#: Where an X server looks for the fonts a client asks for by name. libXfont2
#: carries built-in `fixed` and `cursor` fonts, so a machine with no X font
#: packages at all still starts. Debian and Arch install misc fonts under
#: `/usr/share/fonts`; Fedora's xorg-x11-fonts-misc uses `/usr/share/X11/fonts`.
DEFAULT_FONT_PATH = "/usr/share/fonts/X11/misc"
FONT_DIRECTORIES = (DEFAULT_FONT_PATH, "/usr/share/fonts/misc", "/usr/share/X11/fonts/misc")
ENCODING_DIRECTORIES = ("/usr/share/fonts/X11/encodings", "/usr/share/fonts/encodings",
                        "/usr/share/X11/fonts/encodings")


def immutable_root_owner(owner: int, overflow: int, uid_map: str | None) -> bool:
    """Apply the root library's ownership rule inside a user namespace."""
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


def verified_directory(path: Path) -> Path | None:
    """Probe a system directory, refusing an unsafe preferred entry.

    Like the controller's ordered verifier, only absence permits a fallback.
    Every component below `/` must be a protected root-owned directory; these
    resource locations need no distribution aliases or executable symlinks.
    `/` itself is not judged, as `private_pulse_server.verified_path` does not
    judge it: a host's is root's, and a Mutator sandbox's is its own empty
    root, which belongs to the invoking user and which no unprivileged sandbox
    can give to root.
    """
    try:
        uid_map = Path("/proc/self/uid_map").read_text()
    except OSError:
        uid_map = None
    try:
        overflow = int(Path("/proc/sys/kernel/overflowuid").read_text().strip())
    except (OSError, ValueError):
        overflow = 65534
    current = Path("/")
    for part in path.parts[1:]:
        current /= part
        try:
            metadata = current.lstat()
        except FileNotFoundError:
            return None
        if (not immutable_root_owner(metadata.st_uid, overflow, uid_map)
                or metadata.st_mode & 0o022
                or not stat.S_ISDIR(metadata.st_mode)):
            raise BuildError(f"X font directory component {current} must be a root-owned directory not writable by group or other")
    return path


def resource_directory(candidates: tuple[str, ...], probe=None) -> str:
    """Select the first verified resource path; absent optional fonts are OK.

    libXfont2's built-in fonts still work when none is installed. Keep the
    historical default in that case rather than requiring an optional package.
    """
    probe = verified_directory if probe is None else probe
    for candidate in candidates:
        found = probe(Path(candidate))
        if found is not None:
            return os.fspath(found)
    return candidates[0]


def xwayland_options() -> tuple[str, ...]:
    font_path = resource_directory(FONT_DIRECTORIES)
    return tuple(f"-Ddefault_font_path={font_path}" if option.startswith("-Ddefault_font_path=")
                 else option for option in XWAYLAND_OPTIONS)


def resource_paths() -> dict[str, str]:
    """The resolved build resources shared by recipe and component keys."""
    return {"fonts": resource_directory(FONT_DIRECTORIES),
            "encodings": resource_directory(ENCODING_DIRECTORIES)}


@dataclasses.dataclass(frozen=True)
class Source:
    """One pinned upstream archive and how this repository builds it."""

    #: Identifier used for cache paths and messages.
    name: str
    version: str
    url: str
    sha256: str
    #: The single top-level directory the archive unpacks into.
    directory: str
    #: Which build rule below turns it into something the X server links.
    recipe: str
    #: Why SeedDesk pins it at all, for whoever reads this list next.
    purpose: str
    #: Extra arguments the recipe passes to `configure` or `meson setup`.
    options: tuple[str, ...] = ()

    @property
    def archive(self) -> str:
        return self.url.rsplit("/", 1)[-1]


SOURCES: tuple[Source, ...] = (
    Source(
        name="xorgproto",
        version="2026.1",
        url="https://xorg.freedesktop.org/archive/individual/proto/xorgproto-2026.1.tar.xz",
        sha256="f9bfe4a9ed8c8ab9d2a3b0d49797f046052dadd06b7a8b45dbffaffb137e8290",
        directory="xorgproto-2026.1",
        recipe="meson",
        purpose="X protocol headers, including the Present 1.4 and DRI3 1.4 "
        "definitions Xwayland's syncobj support is written against and Ubuntu "
        "Noble's x11proto-dev does not reach",
    ),
    Source(
        name="libxshmfence",
        version="1.3.3",
        url="https://xorg.freedesktop.org/archive/individual/lib/libxshmfence-1.3.3.tar.xz",
        sha256="d4a4df096aba96fea02c029ee3a44e11a47eb7f7213c1a729be83e85ec3fde10",
        directory="libxshmfence-1.3.3",
        recipe="autotools",
        options=("--with-shared-memory-dir=/dev/shm",),
        purpose="the shared-memory fences DRI3 hands between the X server and "
        "its clients",
    ),
    Source(
        name="libxkbfile",
        version="1.2.0",
        url="https://xorg.freedesktop.org/archive/individual/lib/libxkbfile-1.2.0.tar.xz",
        sha256="7f71884e5faf56fb0e823f3848599cf9b5a9afce51c90982baeb64f635233ebf",
        directory="libxkbfile-1.2.0",
        recipe="meson",
        purpose="the keymap description format the X server exchanges with "
        "xkbcomp",
    ),
    Source(
        name="libfontenc",
        version="1.1.10",
        url="https://xorg.freedesktop.org/archive/individual/lib/libfontenc-1.1.10.tar.xz",
        sha256="daa186a49e3cc2b6fc585ca09971351e6f010f618abc6a164eda82e42e4aa4d6",
        directory="libfontenc-1.1.10",
        recipe="autotools",
        options=("--with-encodingsdir=/usr/share/fonts/X11/encodings",),
        purpose="font encoding tables, which libXfont2 requires",
    ),
    Source(
        name="libXfont2",
        version="2.0.10",
        url="https://xorg.freedesktop.org/archive/individual/lib/libXfont2-2.0.10.tar.xz",
        sha256="cef1f4ad9cd69f439bb1ac484bdc8f9d7f8e70215b92d8ca86b96e31513e5f9c",
        directory="libXfont2-2.0.10",
        recipe="autotools",
        options=("--without-bzip2",),
        purpose="the server-side font library, and with it the built-in fonts "
        "that keep a machine with no X font packages usable",
    ),
    Source(
        name="libepoxy",
        version="1.5.10",
        url="https://download.gnome.org/sources/libepoxy/1.5/libepoxy-1.5.10.tar.xz",
        sha256="072cda4b59dd098bba8c2363a6247299db1fa89411dc221c8b81b8ee8192e623",
        directory="libepoxy-1.5.10",
        recipe="meson",
        options=("-Dtests=false",),
        purpose="the GL and EGL entry-point resolver glamor draws through. "
        "The immutable GNOME 1.5.10 release archive is pinned by its published SHA256",
    ),
    Source(
        name="libxcvt",
        version="0.1.3",
        url="https://xorg.freedesktop.org/archive/individual/lib/libxcvt-0.1.3.tar.xz",
        sha256="a929998a8767de7dfa36d6da4751cdbeef34ed630714f2f4a767b351f2442e01",
        directory="libxcvt-0.1.3",
        recipe="libxcvt",
        purpose="VESA CVT mode generation, which the X server uses to answer "
        "an X client's RandR mode requests",
    ),
    Source(
        name="mesa",
        version="24.0.9",
        url="https://archive.mesa3d.org/mesa-24.0.9.tar.xz",
        sha256="51aa686ca4060e38711a9e8f60c8f1efaa516baf411946ed7f2c265cd582ca4c",
        directory="mesa-24.0.9",
        recipe="dri-interface-header",
        purpose="one header, GL/internal/dri_interface.h, which the X server's "
        "GLX code includes and Mesa stopped installing after 24.x. Nothing in "
        "Mesa is compiled",
    ),
    Source(
        name="xwayland",
        version=XWAYLAND_VERSION,
        url=f"https://xorg.freedesktop.org/archive/individual/xserver/xwayland-{XWAYLAND_VERSION}.tar.xz",
        sha256="7311b4bcda22cfc19cb99680eb1c35cfc1ea885981310639f0429fe2948c122e",
        directory=f"xwayland-{XWAYLAND_VERSION}",
        recipe="xwayland",
        purpose="the X server itself, including SeedDesk's bounded translation "
        "from recognized XFixes cursor names to Wayland cursor shapes and its "
        "adoption of client sockets the broker hands over",
    ),
)

#: The Xwayland build options SeedDesk fixes. Glamor and DRI3 are the two that
#: matter: together they are the whole explicit-synchronisation path, and a
#: server built without either can only ever hand the compositor a buffer it
#: cannot wait on. The rest turn off what this desktop never asks an X server
#: for, so the artifact resolves nothing at runtime it has no use for.
XWAYLAND_OPTIONS: tuple[str, ...] = (
    "-Dprefer_static=true",
    "-Dglamor=true",
    "-Ddri3=true",
    "-Dglx=true",
    "-Dxvfb=false",
    "-Dlibdecor=false",
    "-Dxselinux=false",
    "-Dsystemd_notify=false",
    "-Dxwayland_ei=false",
    "-Dsecure-rpc=false",
    # Nothing in SeedDesk uses XVideo, and an X11 video player falls back to
    # its GL or software output without it. Building without it leaves the
    # extension and its glamor adaptor out of the server entirely, so no client
    # can reach code this desktop has no use for.
    "-Dxv=false",
    "-Ddocs=false",
    "-Ddevel-docs=false",
    f"-Dbuilder_string={XWAYLAND_BUILD}",
    f"-Dxkb_dir={XKB_DIRECTORY}",
    f"-Dxkb_bin_dir={XKB_BIN_DIRECTORY}",
    f"-Dxkb_output_dir={XKB_OUTPUT_DIRECTORY}",
    f"-Ddefault_font_path={DEFAULT_FONT_PATH}",
)

#: Commands this build needs, with what installs them.
BUILD_COMMANDS: tuple[tuple[str, str], ...] = (
    ("meson", "x-server-build"),
    ("ninja", "x-server-build-executor"),
    ("cc", "native-build-tools"),
    ("ar", "binary-tools"),
    ("make", "build-driver"),
    ("tar", "source-archives"),
    ("xz", "source-compression"),
    ("curl", "source-downloads"),
    ("pkg-config", "native-library-discovery"),
    ("patch", "source-patches"),
)

#: A pinned archive is an idempotent GET whose digest is checked before any of
#: its bytes are used. X.org's release mirror can occasionally drop a TLS
#: connection while the complete gate walks its several archives. A loaded
#: host can lose several consecutive handshakes before the mirror answers
#: again, so retry transport failures for a bounded five-minute window instead
#: of making that transient outage fail an otherwise deterministic build. That
#: window bounds retries, not a transfer that keeps receiving data. A minute
#: with less than one byte per second abandons a stalled transfer for a retry.
ARCHIVE_CURL_OPTIONS: tuple[str, ...] = (
    "--http1.1",
    "--fail",
    "--location",
    "--silent",
    "--show-error",
    "--retry",
    "11",
    "--retry-all-errors",
    "--retry-delay",
    "3",
    "--retry-max-time",
    "300",
    "--connect-timeout",
    "20",
    "--speed-limit",
    "1",
    "--speed-time",
    "60",
)

#: The development libraries the host supplies, named as pkg-config asks for
#: them, with the exact package that installs each. Everything else the X
#: server links comes from the pinned sources above.
BUILD_LIBRARIES: tuple[tuple[str, str], ...] = (
    ("pixman-1", "pixel-library"),
    ("libdrm", "drm-library"),
    ("wayland-client", "wayland-development"),
    ("wayland-protocols", "wayland-protocols"),
    ("gbm", "buffer-management"),
    ("egl", "egl-development"),
    ("gl", "gl-development"),
    ("x11", "x11-development"),
    ("xtrans", "x11-transport"),
    ("xau", "x11-authorization"),
    ("xdmcp", "x11-display-manager-control"),
    ("freetype2", "font-rasterizer"),
    ("zlib", "compression-library"),
    ("openssl", "tls-library"),
)

#: The host needs whose installed versions shape the server this recipe
#: builds, beside its pinned sources: the C toolchain that compiles and links
#: every source, the tools that drive those builds, and every library
#: `BUILD_LIBRARIES` resolves, several of which the server carries inside it
#: rather than loading at run time. The commands that only fetch, unpack or
#: patch verified bytes are not among them: they cannot change what is built.
#: A cached server is bound to the versions these name when it was built
#: (`native_input_identity`), and the `build-xserver` job names the same needs
#: as its `host_needs`, so a host update that reaches any of them rebuilds the
#: server instead of reusing one built against what the host no longer has.
NATIVE_INPUT_NEEDS: tuple[str, ...] = tuple(dict.fromkeys((
    *native_toolchain.C_TOOLCHAIN_NEEDS,
    "x-server-build",
    "x-server-build-executor",
    "build-driver",
    "native-library-discovery",
    *(need for _library, need in BUILD_LIBRARIES),
)))


class BuildError(RuntimeError):
    """A failure stated the way this repository states one."""


def require(condition: bool, missing: str, repair: str, verify: str) -> None:
    if not condition:
        raise BuildError(f"{missing}. Repair: {repair}. Verify: {verify}")


def recipe_identity() -> str:
    """What a cached build is keyed by.

    This file holds both the pins and the rules that consume them, so its own
    digest changes whenever either does. A cached prefix therefore never
    outlives the recipe that produced it.
    """
    digest = hashlib.sha256()
    digest.update(b"seeddesk-managed-x-server-v1\0")
    digest.update(Path(__file__).resolve().read_bytes())
    digest.update(b"\0cursor-shapes-patch\0")
    digest.update(XWAYLAND_CURSOR_SHAPES_PATCH.read_bytes())
    digest.update(b"\0client-handoff-patch\0")
    digest.update(XWAYLAND_CLIENT_HANDOFF_PATCH.read_bytes())
    for path in resource_paths().values():
        digest.update(b"\0resource-directory\0")
        digest.update(path.encode())
    return digest.hexdigest()


def native_input_identity() -> dict[str, object]:
    """The installed packages `NATIVE_INPUT_NEEDS` name on this host, with
    their versions: what a cached server must have been built with to be
    reused. A package that is not installed is named with no version; a need
    this host cannot resolve, or a package database that cannot be read,
    stops the build rather than reuse a server on a partial answer."""

    try:
        return native_toolchain.installed_identity(Path(__file__).resolve().parents[1], NATIVE_INPUT_NEEDS)
    except host_requirements.RequirementsError as error:
        raise BuildError(
            f"the native toolchain the managed X server is built with cannot be determined: {error}. "
            "Repair: restore the host's package database or its host profile, see docs/agents/reference/HOST_DISTRIBUTIONS.md. "
            "Verify: python3 scripts/host_requirements.py check --tier development"
        ) from error


def manifest() -> dict[str, object]:
    return {
        "schema": RECEIPT_SCHEMA,
        "version": XWAYLAND_VERSION,
        "build": XWAYLAND_BUILD,
        "recipe": recipe_identity(),
        **{
            patch.name: {"sha256": sha256_file(patch.path), "purpose": patch.purpose}
            for patch in XWAYLAND_PATCHES
        },
        "options": list(xwayland_options()),
        "encodings_directory": resource_directory(ENCODING_DIRECTORIES),
        "sources": [
            {
                "name": source.name,
                "version": source.version,
                "url": source.url,
                "sha256": source.sha256,
                "recipe": source.recipe,
                "purpose": source.purpose,
            }
            for source in SOURCES
        ],
    }


def sha256_file(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as source:
        for block in iter(lambda: source.read(1024 * 1024), b""):
            digest.update(block)
    return digest.hexdigest()


def archive_download_command(source: Source, destination: Path) -> list[str]:
    """The curl invocation that retries stalls while fetching one pinned archive."""
    return [
        "curl",
        *ARCHIVE_CURL_OPTIONS,
        "--output",
        os.fspath(destination),
        source.url,
    ]


def repair_need(need: str) -> str:
    """A hint cannot turn an unknown identity into the build's real failure."""
    try:
        requirements = host_requirements.load(Path(__file__).resolve().parents[1])
        return host_repair.repair(requirements, [need])
    except host_requirements.RequirementsError:
        return f"install the host software providing {need}; see docs/agents/reference/HOST_DISTRIBUTIONS.md"


def check_build_environment() -> None:
    for command, need in BUILD_COMMANDS:
        if shutil.which(command) is not None:
            continue
        require(
            False,
            f"the managed X server build needs the command {command!r}",
            repair_need(need),
            f"command -v {command}",
        )
    for library, need in BUILD_LIBRARIES:
        found = subprocess.run(
            ["pkg-config", "--exists", library], check=False
        ).returncode == 0
        if found:
            continue
        require(
            False,
            f"pkg-config cannot resolve {library}, which the managed X server links against",
            repair_need(need),
            f"pkg-config --exists {library}",
        )


def dri_driver_directory() -> str:
    for candidate in DRI_DRIVER_DIRECTORIES:
        if Path(candidate).is_dir():
            return candidate
    raise BuildError(
        "no Mesa DRI driver directory exists, so the managed X server's GLX "
        f"code would be built against a path that loads nothing. Repair: "
        f"{repair_need('graphics-drivers')}. "
        f"Verify: test -d {DRI_DRIVER_DIRECTORIES[0]}"
    )


def download(source: Source, archives: Path) -> Path:
    """Reuse only checked pinned bytes, across worktrees as well as locally."""
    archives.mkdir(parents=True, exist_ok=True)
    cached = archives / f"{source.sha256}-{source.archive}"
    with native_archive_cache.session(source.sha256) as shared:
        if cached.is_file() and sha256_file(cached) == source.sha256:
            if shared is not None:
                shared.publish(source.sha256, cached)
            return cached
        cached.unlink(missing_ok=True)
        if shared is not None and shared.restore(source.sha256, cached):
            return cached
        fetch_archive(source, cached)
        if shared is not None:
            shared.publish(source.sha256, cached)
    return cached


def fetch_archive(source: Source, cached: Path) -> None:
    """Keep the existing transport, retries and checksum refusal on cache misses."""
    with tempfile.NamedTemporaryFile(
        dir=cached.parent, prefix=f".{source.name}-", delete=False
    ) as partial:
        partial_path = Path(partial.name)
    try:
        completed = subprocess.run(
            archive_download_command(source, partial_path),
            check=False,
            text=True,
            capture_output=True,
        )
        require(
            completed.returncode == 0,
            f"the pinned {source.name} {source.version} archive could not be "
            f"fetched from {source.url}: {(completed.stderr or '').strip()!r}",
            "restore network access to the pinned upstream release mirror and rerun the gate",
            f"curl {' '.join(ARCHIVE_CURL_OPTIONS)} "
            f"--output /dev/null {source.url}",
        )
        digest = sha256_file(partial_path)
        require(
            digest == source.sha256,
            f"the {source.name} {source.version} archive fetched from {source.url} "
            f"hashes to {digest}, not to the pinned {source.sha256}",
            "verify the pinned checksum against the upstream release before changing it; "
            "an archive that does not match its pin is never built",
            f"curl {' '.join(ARCHIVE_CURL_OPTIONS)} "
            f"{source.url} | sha256sum",
        )
        partial_path.replace(cached)
    finally:
        partial_path.unlink(missing_ok=True)


def unpack(source: Source, archive: Path, work: Path) -> Path:
    unpacked = work / source.directory
    if unpacked.exists():
        shutil.rmtree(unpacked)
    completed = subprocess.run(
        ["tar", "--extract", "--file", os.fspath(archive), "--directory", os.fspath(work)],
        check=False,
        text=True,
        capture_output=True,
    )
    require(
        completed.returncode == 0,
        f"the pinned {source.name} {source.version} archive could not be unpacked: "
        f"{(completed.stderr or '').strip()!r}",
        "delete the cached archive so the pinned bytes are fetched and verified again",
        f"tar --list --file {archive} >/dev/null",
    )
    require(
        unpacked.is_dir(),
        f"the pinned {source.name} archive does not unpack into {source.directory}",
        "re-verify the pinned archive against its upstream release",
        f"tar --list --file {archive} | head -1",
    )
    return unpacked


def build_environment(prefix: Path) -> dict[str, str]:
    environment = dict(os.environ)
    environment["PKG_CONFIG_PATH"] = os.pathsep.join(
        os.fspath(prefix / part)
        for part in ("lib/pkgconfig", "share/pkgconfig")
    )
    # An X server is built once and then run for as long as a session lasts, so
    # it is optimised rather than left at whatever a build system defaults to,
    # and the position-independent code keeps every static archive here usable
    # in the executable's own layout. Setting CFLAGS replaces the hardening a
    # distribution's own build flags would add, so it is stated here: stack
    # protectors, stack-clash and control-flow protection and fortified libc
    # calls while compiling, and a relocation table that is read-only once the
    # server has started. The server parses every X client's requests, so
    # these turn more of its memory errors into a stop instead of an exploit.
    environment["CFLAGS"] = (
        "-O2 -fPIC -fstack-protector-strong -fstack-clash-protection -fcf-protection "
        "-D_FORTIFY_SOURCE=3"
    )
    environment["LDFLAGS"] = "-Wl,-z,relro -Wl,-z,now"
    environment["LC_ALL"] = "C.UTF-8"
    return environment


def run_step(command: list[str], *, cwd: Path, environment: dict[str, str], what: str) -> None:
    try:
        workers = max(1, len(os.sched_getaffinity(0)))
    except (AttributeError, OSError):
        workers = max(1, os.cpu_count() or 1)
    admitted_raw = environment.get("SEEDDESK_TEST_WORKER_CPUS", "")
    if admitted_raw.isascii() and admitted_raw.isdigit() and int(admitted_raw) >= 1:
        workers = min(workers, int(admitted_raw))
    declared = environment.get("SEEDDESK_GATE_CARGO_JOBS", "")
    if declared.isascii() and declared.isdigit() and int(declared) >= 1:
        workers = min(workers, int(declared))
    command = [str(workers) if part == "@SEEDDESK_WORKERS@" else part for part in command]
    completed = subprocess.run(
        command, cwd=cwd, env=environment, check=False, text=True, capture_output=True
    )
    if completed.returncode != 0:
        tail = "\n".join((completed.stdout + completed.stderr).splitlines()[-40:])
        raise BuildError(
            f"{what} failed with exit status {completed.returncode}.\n{tail}"
        )


def build_meson(source: Source, unpacked: Path, prefix: Path, environment: dict[str, str]) -> None:
    run_step(
        [
            "meson",
            "setup",
            "build",
            f"--prefix={prefix}",
            "--libdir=lib",
            "--default-library=static",
            "--buildtype=release",
            *source.options,
        ],
        cwd=unpacked,
        environment=environment,
        what=f"configuring pinned {source.name} {source.version}",
    )
    run_step(
        ["meson", "compile", "-C", "build", "-j", "@SEEDDESK_WORKERS@"],
        cwd=unpacked,
        environment=environment,
        what=f"building pinned {source.name} {source.version}",
    )
    run_step(
        ["meson", "install", "--no-rebuild", "-C", "build"],
        cwd=unpacked, environment=environment,
        what=f"installing pinned {source.name} {source.version}",
    )


def build_autotools(source: Source, unpacked: Path, prefix: Path, environment: dict[str, str]) -> None:
    options = tuple(
        f"--with-encodingsdir={resource_directory(ENCODING_DIRECTORIES)}"
        if option.startswith("--with-encodingsdir=") else option
        for option in source.options
    )
    run_step(
        [
            "./configure",
            f"--prefix={prefix}",
            "--disable-shared",
            "--enable-static",
            *options,
        ],
        cwd=unpacked,
        environment=environment,
        what=f"configuring pinned {source.name} {source.version}",
    )
    run_step(
        ["make", "-j", "@SEEDDESK_WORKERS@"],
        cwd=unpacked,
        environment=environment,
        what=f"building pinned {source.name} {source.version}",
    )
    run_step(
        ["make", "install"],
        cwd=unpacked,
        environment=environment,
        what=f"installing pinned {source.name} {source.version}",
    )


def build_libxcvt(source: Source, unpacked: Path, prefix: Path, environment: dict[str, str]) -> None:
    """Compile libxcvt's one translation unit into a static archive.

    This is the single place SeedDesk supplies a build rule rather than running
    upstream's. Upstream declares a shared library only, and one shared library
    beside the server would turn the artifact the controller installs and the
    broker executes from a file into a directory. The source compiled is the
    exact pinned release.
    """
    library = prefix / "lib"
    library.mkdir(parents=True, exist_ok=True)
    (prefix / "lib/pkgconfig").mkdir(parents=True, exist_ok=True)
    object_file = unpacked / "libxcvt.o"
    run_step(
        ["cc", "-O2", "-fPIC", "-Iinclude", "-c", "lib/libxcvt.c", "-o", os.fspath(object_file)],
        cwd=unpacked,
        environment=environment,
        what=f"compiling pinned {source.name} {source.version}",
    )
    archive = library / "libxcvt.a"
    archive.unlink(missing_ok=True)
    run_step(
        ["ar", "rcs", os.fspath(archive), os.fspath(object_file)],
        cwd=unpacked,
        environment=environment,
        what=f"archiving pinned {source.name} {source.version}",
    )
    headers = prefix / "include/libxcvt"
    if headers.exists():
        shutil.rmtree(headers)
    shutil.copytree(unpacked / "include/libxcvt", headers)
    atomic_file.write_text(prefix / "lib/pkgconfig/libxcvt.pc",
        f"prefix={prefix}\n"
        "libdir=${prefix}/lib\n"
        "includedir=${prefix}/include\n"
        "\n"
        "Name: libxcvt\n"
        "Description: VESA CVT standard timing modelines, built by SeedDesk\n"
        f"Version: {source.version}\n"
        "Libs: -L${libdir} -lxcvt\n"
        "Cflags: -I${includedir}\n"
    )


def build_dri_interface_header(
    source: Source, unpacked: Path, prefix: Path, environment: dict[str, str]
) -> None:
    """Install Mesa's DRI interface header, and state where DRI drivers live.

    Both halves are what Mesa's own `dri.pc` used to supply. Mesa installs
    neither any more, so the header is taken from the pinned release and the
    directory is stated rather than guessed.
    """
    header = unpacked / "include/GL/internal/dri_interface.h"
    require(
        header.is_file(),
        f"the pinned {source.name} {source.version} archive no longer carries "
        "include/GL/internal/dri_interface.h",
        "pin a Mesa release that still installs the DRI interface header",
        f"tar --list --file <archive> | grep dri_interface.h",
    )
    destination = prefix / "include/GL/internal"
    destination.mkdir(parents=True, exist_ok=True)
    shutil.copy2(header, destination / "dri_interface.h")
    (prefix / "lib/pkgconfig").mkdir(parents=True, exist_ok=True)
    atomic_file.write_text(prefix / "lib/pkgconfig/dri.pc",
        f"dridriverdir={dri_driver_directory()}\n"
        "\n"
        "Name: dri\n"
        "Description: DRI driver directory, stated by SeedDesk\n"
        f"Version: {source.version}\n"
    )


def build_xwayland(
    source: Source, unpacked: Path, prefix: Path, environment: dict[str, str]
) -> Path:
    for patch in XWAYLAND_PATCHES:
        run_step(
            [
                "patch",
                "--batch",
                "--forward",
                "--strip=1",
                "--input",
                os.fspath(patch.path.resolve()),
            ],
            cwd=unpacked,
            environment=environment,
            what=patch.step,
        )
    run_step(
        [
            "meson",
            "setup",
            "build",
            f"--prefix={prefix}",
            "--libdir=lib",
            "--buildtype=release",
            *xwayland_options(),
        ],
        cwd=unpacked,
        environment=environment,
        what=f"configuring the pinned X server {source.version}",
    )
    run_step(
        ["ninja", "-C", "build", "-j", "@SEEDDESK_WORKERS@"],
        cwd=unpacked,
        environment=environment,
        what=f"building the pinned X server {source.version}",
    )
    built = unpacked / "build/hw/xwayland/Xwayland"
    require(
        built.is_file(),
        f"the pinned X server {source.version} build produced no executable",
        "inspect the meson build output above",
        f"test -x {built}",
    )
    return built


RECIPES = {
    "meson": build_meson,
    "autotools": build_autotools,
    "libxcvt": build_libxcvt,
    "dri-interface-header": build_dri_interface_header,
}


def build_server(cache: Path) -> Path:
    """Build the managed X server, or return the cached one for this recipe
    and the native toolchain this host has now.

    The entry is named by the recipe, and its receipt binds it to the native
    inputs it was built with: an entry whose receipt names other installed
    versions, or none, is built again in its place rather than reused."""
    identity = recipe_identity()
    native_inputs = native_input_identity()
    built_root = cache / "build" / identity
    server = built_root / "Xwayland"
    receipt_path = built_root / "receipt.json"
    if server.is_file() and receipt_path.is_file():
        try:
            receipt = json.loads(receipt_path.read_text())
        except json.JSONDecodeError:
            receipt = {}
        if (receipt.get("recipe") == identity and receipt.get("native_inputs") == native_inputs
                and receipt.get("sha256") == sha256_file(server)):
            return server
    check_build_environment()
    if built_root.exists():
        shutil.rmtree(built_root)
    built_root.mkdir(parents=True)
    prefix = built_root / "prefix"
    prefix.mkdir()
    work = built_root / "work"
    work.mkdir()
    environment = build_environment(prefix)
    produced: Path | None = None
    for source in SOURCES:
        archive = download(source, cache / "archives")
        print(
            f"Building the managed X server's pinned {source.name} {source.version}.",
            flush=True,
        )
        unpacked = unpack(source, archive, work)
        if source.recipe == "xwayland":
            produced = build_xwayland(source, unpacked, prefix, environment)
        else:
            RECIPES[source.recipe](source, unpacked, prefix, environment)
    require(
        produced is not None,
        "the pinned source list contains no X server",
        "restore the xwayland entry in the pinned source list",
        "python3 scripts/xwayland_server.py manifest",
    )
    assert produced is not None
    shutil.copy2(produced, server)
    server.chmod(0o755)
    receipt = manifest()
    receipt["native_inputs"] = native_inputs
    receipt["sha256"] = sha256_file(server)
    atomic_file.write_text(receipt_path, json.dumps(receipt, indent=2, sort_keys=True) + "\n")
    # The unpacked trees are large and say nothing the archives do not.
    shutil.rmtree(work, ignore_errors=True)
    return server


def verify_server(server: Path) -> None:
    """Prove the built server is the pinned release before anything installs it."""
    completed = subprocess.run(
        [os.fspath(server), "-version"], check=False, text=True, capture_output=True
    )
    reported = (completed.stdout + completed.stderr).strip()
    require(
        completed.returncode == 0,
        f"the managed X server did not report its version: {reported!r}",
        "rebuild it from the pinned sources",
        f"{server} -version",
    )
    require(
        f"Xwayland Version {XWAYLAND_VERSION}" in reported,
        f"the managed X server reports {reported!r}, not the pinned {XWAYLAND_VERSION}",
        "delete the managed X server build cache and rerun the gate",
        f"{server} -version",
    )
    require(
        XWAYLAND_BUILD in {line.strip() for line in reported.splitlines()},
        f"the managed X server reports {reported!r} without SeedDesk's cursor support",
        "delete the managed X server build cache and rerun the gate",
        f"{server} -version",
    )


def command_build(args: argparse.Namespace) -> None:
    server = build_server(args.cache_directory)
    verify_server(server)
    output = args.output
    output.parent.mkdir(parents=True, exist_ok=True)
    replacement = output.with_name(f".{output.name}.new")
    replacement.unlink(missing_ok=True)
    shutil.copy2(server, replacement)
    replacement.chmod(0o755)
    replacement.replace(output)
    print(
        f"The managed X server {XWAYLAND_VERSION} is at {output} "
        f"({sha256_file(output)})."
    )


def command_manifest(args: argparse.Namespace) -> None:
    print(json.dumps(manifest(), indent=2, sort_keys=True))


def command_version(args: argparse.Namespace) -> None:
    print(XWAYLAND_VERSION)


def parser() -> argparse.ArgumentParser:
    result = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    commands = result.add_subparsers(dest="command", required=True)

    build = commands.add_parser("build", help="build the managed X server")
    build.add_argument("--cache-directory", required=True, type=Path)
    build.add_argument("--output", required=True, type=Path)
    build.set_defaults(function=command_build)

    described = commands.add_parser("manifest", help="print the pinned source manifest")
    described.set_defaults(function=command_manifest)

    version = commands.add_parser("version", help="print the pinned X server version")
    version.set_defaults(function=command_version)
    return result


def main() -> int:
    args = parser().parse_args()
    try:
        args.function(args)
    except (BuildError, host_requirements.RequirementsError) as error:
        print(f"{error}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
