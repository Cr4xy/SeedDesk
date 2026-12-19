"""Fetch checksum-verified crate archives from crates.io for `scripts/third_party_notices.py`
(fallback after Cargo cache, checkout downloads, and shared store) and `scripts/vendored_crates.py`;
no archive is used until its lockfile/record checksum matches.
"""

from __future__ import annotations

import hashlib
import http.client
import os
from pathlib import Path
import tempfile
import time
import urllib.error
import urllib.request

CRATE_ARCHIVE_URL = "https://static.crates.io/crates/{name}/{name}-{version}.crate"
MAX_CRATE_ARCHIVE_BYTES = 256 * 1024 * 1024
DOWNLOAD_TIMEOUT_SECONDS = 120
DOWNLOAD_ATTEMPTS = 3
RETRY_DELAYS_SECONDS = (0.5, 1.5)
TRANSIENT_HTTP_STATUS = frozenset({408, 429, 500, 502, 503, 504})
USER_AGENT = "SeedDesk third-party notices/1"
CRATE_ARCHIVES = Path("target/seeddesk-third-party-archives/crates")
#: Where a checkout keeps the pinned X server source archives; the X server
#: build downloads into the same place.
NATIVE_ARCHIVES = Path("target/seeddesk-xwayland/archives")


class FetchFailure(RuntimeError):

    def __init__(self, url: str, detail: str) -> None:
        super().__init__(f"{url}: {detail}")
        self.url = url
        self.detail = detail


def digest_file(path: Path) -> str:
    accumulator = hashlib.sha256()
    with path.open("rb") as stream:
        for block in iter(lambda: stream.read(1024 * 1024), b""):
            accumulator.update(block)
    return accumulator.hexdigest()


def _printable_line(value: str, limit: int) -> str:
    """Sanitize untrusted server text to one printable line <= `limit` chars; intentionally copied
    from `crate_standing.printable_line` so this module imports only the standard library.
    """

    collapsed = " ".join(value.split())[:limit]
    return "".join(character if character.isprintable() else "?" for character in collapsed)


def _is_transient_fetch_error(error: BaseException) -> bool:
    if isinstance(error, urllib.error.HTTPError):
        return error.code in TRANSIENT_HTTP_STATUS
    # A broken status line or a body cut short (http.client.HTTPException) is
    # retried like a reset connection.
    return isinstance(error, (urllib.error.URLError, OSError, http.client.HTTPException))


def download_crate(name: str, version: str, checksum: str, destination: Path, *, sleep=time.sleep) -> None:

    url = CRATE_ARCHIVE_URL.format(name=name, version=version)
    request = urllib.request.Request(url, headers={"User-Agent": USER_AGENT})
    last_error: BaseException | None = None
    for attempt in range(DOWNLOAD_ATTEMPTS):
        descriptor, temporary = tempfile.mkstemp(
            prefix=f".{name}-{version}-", dir=destination.parent
        )
        partial = Path(temporary)
        try:
            with os.fdopen(descriptor, "wb") as stream:
                with urllib.request.urlopen(
                    request, timeout=DOWNLOAD_TIMEOUT_SECONDS
                ) as response:
                    copied = 0
                    while True:
                        block = response.read(1024 * 1024)
                        if not block:
                            break
                        copied += len(block)
                        if copied > MAX_CRATE_ARCHIVE_BYTES:
                            raise FetchFailure(url, f"{name} {version} is larger than SeedDesk reads")
                        stream.write(block)
            found = digest_file(partial)
            if found != checksum:
                raise FetchFailure(
                    url,
                    f"{name} {version} arrived with checksum {found}, not the locked "
                    f"{checksum}",
                )
            partial.replace(destination)
            return
        except FetchFailure:
            raise
        except (urllib.error.URLError, OSError, http.client.HTTPException) as error:
            last_error = error
            if isinstance(error, urllib.error.HTTPError):
                error.close()
            if not _is_transient_fetch_error(error) or attempt + 1 >= DOWNLOAD_ATTEMPTS:
                raise FetchFailure(url, f"{name} {version} could not be fetched: "
                                        f"{_printable_line(str(error), 300)}") from error
            delay = RETRY_DELAYS_SECONDS[min(attempt, len(RETRY_DELAYS_SECONDS) - 1)]
            sleep(delay)
        finally:
            partial.unlink(missing_ok=True)
    raise FetchFailure(url, f"{name} {version} could not be fetched: "
                            f"{_printable_line(str(last_error), 300)}")
