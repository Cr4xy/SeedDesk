#!/usr/bin/env python3
"""The browser a footage script declares with `app browser`: Chrome for
Testing's current Stable build, read from Google's version feed at each fetch
and kept in the checkout's `target/`, one folder per version.

    python3 scripts/footage_browser.py fetch [--root ROOT]

prints, as JSON, where its executable and its icon are and which version it
is. `scripts/footage.py` calls `fetch` before a recording that declares the
browser, names the version in the recording's output and names both paths to
the recorder, which starts the browser like any app of the Start menu but not
on its clock (`docs/agents/reference/FOOTAGE.md`).

Every fetch takes the newest Stable build, patch builds included, so there is
nothing to keep current by hand. The build is held to no digest: the trust
anchor is HTTPS to Google's own storage, where Chrome comes from anyway. The
version the feed names becomes a folder name and part of an address, so only
four dot-separated decimal numbers are accepted; anything else is refused
before it is used. A new Stable build gets its own kept folder; one already
kept is used without downloading again.

A fetch downloads and unpacks in a private directory beside the kept copy and
puts it in place by one rename once it is whole, so a fetch that stops halfway
leaves no browser for the next to trust; of two fetches at once, the one that
renames first is kept and the other discards its copy. Before it is used,
`ldd` must find every library the browser loads; a machine that lacks one is
told which.

The VM acceptance guests keep their own pinned Chrome build
(tests/vm/vm_acceptance/ubuntu_guest.py), apart from this one: they load only
a local page with background networking off.
"""
from __future__ import annotations

import argparse
import errno
import hashlib
import json
from pathlib import Path
import re
import subprocess
import sys
import tempfile
import urllib.request
import zipfile

ROOT = Path(__file__).resolve().parents[1]

# rolling by design: Chrome for Testing's current Stable version; the footage browser always follows it.
FEED = "https://googlechromelabs.github.io/chrome-for-testing/last-known-good-versions.json"
#: The most of the feed's answer that is read; a longer answer is refused.
FEED_BYTES = 64 << 10
#: The only shape of version accepted from the feed: it names a folder and
#: becomes part of an address.
VERSION_SHAPE = re.compile(r"[0-9]+(\.[0-9]+){3}")
EXECUTABLE = Path("chrome-linux64/chrome")
ICON = Path("chrome-linux64/product_logo_48.png")
#: Below the checkout, where the test seal lets the recorder read it; each
#: Stable build has its own folder below it, named by its version.
CACHE = Path("target/footage-browser")


class BrowserError(Exception):
    pass


def archive_url(version: str) -> str:
    return f"https://storage.googleapis.com/chrome-for-testing-public/{version}/linux64/chrome-linux64.zip"


def stable_version(feed: str = FEED) -> str:
    try:
        with urllib.request.urlopen(feed, timeout=120) as answer:  # noqa: S310
            text = answer.read(FEED_BYTES + 1)
    except OSError as error:
        raise BrowserError(f"the version feed {feed} could not be read: {error}") from None
    if len(text) > FEED_BYTES:
        raise BrowserError(f"the version feed {feed} answered with more than {FEED_BYTES} bytes: refused")
    try:
        version = json.loads(text)["channels"]["Stable"]["version"]
    except (ValueError, KeyError, TypeError):
        raise BrowserError(f"the version feed {feed} names no channels.Stable.version") from None
    if not isinstance(version, str) or not VERSION_SHAPE.fullmatch(version):
        raise BrowserError(f"the version feed {feed} names the Stable version {version!r}, "
                           "not four dot-separated numbers: refused")
    return version


def download(url: str, into: Path) -> str:
    digest = hashlib.sha256()
    with urllib.request.urlopen(url, timeout=120) as answer:  # noqa: S310
        with open(into, "wb") as file:  # atomic-write: exempt private download, renamed into place once whole
            while chunk := answer.read(1 << 20):
                digest.update(chunk)
                file.write(chunk)
    return digest.hexdigest()


def missing_libraries(executable: Path) -> list[str]:
    listed = subprocess.run(["ldd", str(executable)], capture_output=True, text=True, check=False)
    return sorted({line.split("=>", 1)[0].strip() for line in listed.stdout.splitlines()
                   if "not found" in line})


def fetch(root: Path = ROOT, feed: str = FEED, address=archive_url) -> dict[str, str]:
    version = stable_version(feed)
    directory = root / CACHE / version
    directory.parent.mkdir(parents=True, exist_ok=True)
    if not directory.is_dir():
        with tempfile.TemporaryDirectory(dir=directory.parent, prefix=".fetch-") as scratch:
            archive = Path(scratch) / "browser.zip"
            url = address(version)
            try:
                download(url, archive)
            except OSError as error:
                raise BrowserError(f"the browser archive {url} could not be downloaded: {error}") from None
            unpacked = Path(scratch) / "unpacked"
            with zipfile.ZipFile(archive) as packed:
                for member in packed.infolist():
                    target = (unpacked / member.filename).resolve()
                    if not target.is_relative_to(unpacked.resolve()):
                        raise BrowserError(f"the archive places {member.filename} outside itself")
                    packed.extract(member, unpacked)
                    mode = member.external_attr >> 16
                    if mode & 0o111:
                        target.chmod(target.stat().st_mode | 0o755)
            try:
                unpacked.rename(directory)
            except OSError as error:
                # Another fetch put the same build in place first: keep it.
                if error.errno not in (errno.EEXIST, errno.ENOTEMPTY) or not directory.is_dir():
                    raise
    executable, icon = directory / EXECUTABLE, directory / ICON
    if not executable.is_file():
        raise BrowserError(f"the kept browser has no {EXECUTABLE}")
    missing = missing_libraries(executable)
    if missing:
        raise BrowserError("this machine lacks libraries the browser loads: " + ", ".join(missing))
    return {"executable": str(executable), "icon": str(icon) if icon.is_file() else "", "version": version}


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    commands = parser.add_subparsers(dest="command", required=True)
    fetching = commands.add_parser("fetch", help="fetch Chrome for Testing's current Stable unless it is kept")
    fetching.add_argument("--root", type=Path, default=ROOT)
    arguments = parser.parse_args(argv)
    try:
        print(json.dumps(fetch(arguments.root.resolve())))
    except (BrowserError, OSError) as error:
        print(f"footage browser: {error}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
