#!/usr/bin/env python3
"""What an app's third-party notice inventory is computed from, read without
writing anything, and the exact inventory its checkout generates.

A build of an app compiles in the notice inventory `scripts/app_api.py`
exports below the checkout's `target/` (`third_party_notices.py export
--app-directory`). A kept build of the app may serve another source, such as
a gate's sealed capture, which holds no `target/` and may be read-only, when
that source would generate the same inventory (`checked_test_reuse`). This
module answers that by a digest of everything the inventory is read from
apart from the archives its lockfile pins by checksum, and gives the build
that kept it the inventory its own checkout generates.

It is a module of its own because the root `build.rs` reads
`scripts/third_party_notices.py`: the controller embeds the desktop's
notices, so a change to that script changes what the standing programs are
built from, which only an installed build loads. Everything here reuses that
script's functions, and reads exactly the files
`third_party_notices.compute` reads (`tests/vm/test_app_notice_source.py`
holds the two together for every app).
"""

from __future__ import annotations

import json
from pathlib import Path
import sys

SCRIPTS = Path(__file__).resolve().parent
if str(SCRIPTS) not in sys.path:
    sys.path.insert(0, str(SCRIPTS))
import third_party_notices as notices  # noqa: E402

#: The form of what `read_source` reads, which `source_digest` covers.
SOURCE_SCHEMA = 1


def read_source(root: Path, scope: notices.Owner, locks: list[Path], inputs: list[Path]) -> dict:
    """Everything one owner's inventory (`third_party_notices.compute`) is
    computed from except what the locked archives and pinned native sources
    hold, which their checksums pin: the crates its lockfiles lock (a vendored
    crate by its recorded base), the supplemental evidence beside SeedDesk and
    beside the owner, its own material's notices and hashes. Each part is read
    as `compute` reads it, with its own functions where it has them; nothing
    else is read, and nothing is written."""

    directory = scope.directory
    crates = notices._packages(root, scope, locks)
    supplemental: dict[str, dict[str, str]] = {}
    for package in crates:
        name = f"{package['name']}-{package['version']}"
        texts: dict[str, str] = {}
        # As `compute` reads them: SeedDesk's shared evidence, then the
        # owner's own over it.
        for owner in dict.fromkeys((root, directory)):
            evidence = owner / "third-party/license-evidence/crates" / name
            texts.update({"upstream/" + p.relative_to(evidence).as_posix(): p.read_text()
                          for p in sorted(evidence.rglob("*"))
                          if p.is_file() and p.name != notices.TEST_JOB_MAPPING})
        if texts:
            supplemental[name] = texts
    return {"schema": notices.SCHEMA, "scope": scope.name, "inputs": notices._input_hashes(scope, inputs),
            "crates": crates, "supplemental": supplemental,
            "native_sources": notices.native_sources(directory) if scope.desktop else [],
            "local_notices": notices._local_notices(scope, inputs)}


def source_digest(source: dict) -> str:
    """What compares two sources' inventories without their archives: equal
    sources give equal inventories, since everything else an inventory is
    computed from is pinned by the checksums `source` names and by the code
    that computes it, which a kept build that compiled an inventory in
    compares too (`checked_test_reuse.NOTICE_GENERATOR` and
    `checked_test_reuse.NOTICE_SOURCE_READER`)."""

    return notices.digest(json.dumps({"schema": SOURCE_SCHEMA, "source": source}, ensure_ascii=False,
                                     sort_keys=True, separators=(",", ":")).encode("utf-8"))


def _app_source(root: Path, directory: Path) -> dict:
    owned = notices.app_owner(directory)
    locks = notices._owned_lockfiles(owned)
    return read_source(root, owned, locks, notices._owned_inputs(owned, locks))


def app_source_digest(root: Path, directory: Path) -> str:
    """The `source_digest` of one app's inventory, read against the SeedDesk
    checkout at `root`: no archive, notice cache or network is read, and
    nothing is written, so a read-only source answers it."""

    return source_digest(_app_source(root, directory))


def inventory_text(inventory: dict) -> str:
    """The text of `inventory.json` as `third_party_notices.write_inventory`
    writes it, which a build of an app compiles in."""

    return json.dumps(inventory, ensure_ascii=False, indent=2) + "\n"


def app_inventory(root: Path, directory: Path, cache: notices.NoticeCache | None = None) -> tuple[str, str]:
    """The `inventory.json` an export of one app writes, as
    `third_party_notices.read_app_inventory` computes it, and the
    `source_digest` of the source it was computed from. The source is read
    before and after the inventory and must not differ, so the digest names
    the source the inventory was read from."""

    before = app_source_digest(root, directory)
    text = inventory_text(notices.read_app_inventory(root, directory, cache))
    if app_source_digest(root, directory) != before:
        raise ValueError(f"the notice material of {directory.name} changed while its inventory was read")
    return text, before
