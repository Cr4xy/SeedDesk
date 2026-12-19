"""Every download a guest recipe or tool pins comes from a source that keeps its files: a `make tree-check` rule.

`make check` builds its test machines, and the X server they run, from pinned downloads: base disk images, package
indexes and packages, installer media and source archives, each held to a digest. A digest proves the bytes, never
that they stay published. Arch's image mirror kept six releases, about three months; Fedora empties a release's
trees two weeks after its end of life. A pin on such a source makes every machine without the file cached fail
`make check` on a date nobody chose, for a reason no change caused. `make tree-check`, which runs first in every
gate, runs this check (`scripts/test_jobs.py check`); `tests/vm/test_durable_download_check.py` tests it and holds the
repository to it. `docs/agents/reference/VM_GUEST_RECIPES.md` ("Pinned downloads come from sources that keep their
files") describes it for people adding a pin.

What it reads
=============

Every `http://` or `https://` address in a Python string literal (docstrings and comments are prose) in the guest
recipes and their harness (`tests/vm/vm_acceptance/`), the fresh-install tool (`tools/fresh-install/`, its tests
aside) and the repository's scripts (`scripts/`, `root/scripts/`, which hold the X server source pins and the live
feeds the dependency tools read). An address whose host is a placeholder, a number or a reserved example name is
local and skipped.

What it accepts
===============

* An address under a prefix in `DURABLE`, each a source whose owner keeps its files, with the evidence for that.
* An address under a prefix in `ARCHIVED`, a tree its owner empties on a known schedule after moving the files,
  unchanged, to an archive, when the same file also holds the address with that archive prefix: the fallback the
  code tries once the primary tree answers that the file is gone.
* An address carrying a declaration with a reason, on the first line of the literal or of the statement holding it,
  or on the comment lines directly above either:
  `# rolling by design: <reason>` for a source meant to move or not counted on (a live index, a feed, a later
  attempt behind a kept source), and `# not downloaded: <reason>` for an address no code fetches (a namespace, a
  citation, a link shown to people).

Everything else is refused, and so is a declaration that covers no address needing it.

What it cannot see
==================

An address assembled from parts none of which is a literal starting with the scheme, read from a data file or the
network, or written in another language; whether the code really tries the archive address it holds; and whether
a reason is true.
"""

from __future__ import annotations

import ast
import os
from pathlib import Path
import re
import sys
from typing import Iterable

if os.fspath(Path(__file__).resolve().parent) not in sys.path:
    sys.path.insert(0, os.fspath(Path(__file__).resolve().parent))
from counted_wait_check import _comments  # noqa: E402
from tree_check_rule import TreeCheckRule, ast_docstrings as _docstrings  # noqa: E402

ROLLING = "rolling by design:"
NOT_DOWNLOADED = "not downloaded:"
GUIDE = "docs/agents/reference/VM_GUEST_RECIPES.md (\"Pinned downloads come from sources that keep their files\")"
RULE = ("a pinned download must come from a source that keeps its files: a file its source deletes makes every "
        "machine without it cached fail `make check` on a date nobody chose. Pin an address under a source "
        "scripts/durable_download_check.py lists in DURABLE (add a source there only with its owner's evidence that "
        "it keeps files); for a tree listed in ARCHIVED, also pin the archive address the code tries after it; for "
        f"a live feed meant to move, write `# {ROLLING} <reason>`, and for an address no code fetches "
        f"`# {NOT_DOWNLOADED} <reason>`, on the first line of the literal or of its statement, or the comment lines "
        "directly above. "
        f"See {GUIDE}")

#: Sources whose owners keep their files, by address prefix, with the evidence. A prefix ending in "/" also
#: accepts the bare address without it.
DURABLE: dict[str, str] = {
    "https://archive.archlinux.org/":
        "The Arch Linux Archive keeps every dated repository snapshot, package and installation medium; packages "
        "older than a few years move to archive.org behind a redirect "
        "(https://wiki.archlinux.org/title/Arch_Linux_Archive).",
    "https://dl.fedoraproject.org/pub/archive/fedora/linux/":
        "Fedora's archive of end-of-life releases, where the release and updates trees move unchanged "
        "(https://docs.fedoraproject.org/en-US/infra/howtos/archive-old-fedora/).",
    "https://mirrors.fedoraproject.org/metalink?repo=fedora-":
        "MirrorManager moves an end-of-life release's repositories to archive mirrors (the move-to-archive step of "
        "https://docs.fedoraproject.org/en-US/infra/howtos/archive-old-fedora/); fedora-40's metalink lists archive "
        "mirrors after its end of life.",
    "https://codecs.fedoraproject.org/openh264/":
        "Not archived, never deleted: it serves every release since Fedora 24. SeedDesk's maintainer counted it as "
        "keeping its files.",
    "https://cloud-images.ubuntu.com/releases/noble/":
        "Ubuntu deletes no LTS release's cloud images, during or after standard support "
        "(https://documentation.ubuntu.com/public-images/, \"Public images retention policy\"). Only LTS series "
        "are listed here.",
    "https://old-releases.ubuntu.com/releases/":
        "Ubuntu's permanent home of every release since 4.10.",
    "https://snapshot.ubuntu.com/":
        "Canonical states snapshots stay at least two years and has kept every one since the service began; it is "
        "the only source of dated Ubuntu indexes. SeedDesk's maintainer counted it as keeping its files.",
    "https://launchpad.net/ubuntu/+archive/primary/+files/":
        "Launchpad serves every file Ubuntu's primary archive ever published, back to 2006. SeedDesk's maintainer "
        "counted it as keeping its files.",
    "https://storage.googleapis.com/chrome-for-testing-public/":
        "Chrome for Testing keeps every version its known-good-versions list names, back to its first. SeedDesk's "
        "maintainer counted it as keeping its files.",
    "https://xorg.freedesktop.org/archive/individual/":
        "X.Org's release archive, holding every release since the modular split.",
    "https://download.gnome.org/sources/":
        "GNOME's source archive keeps every release tarball of every module.",
    "https://archive.mesa3d.org/":
        "Mesa's release archive keeps every release.",
    "https://static.crates.io/crates/":
        "crates.io never deletes a published crate's file; yanking only hides it from new resolutions.",
}

#: Trees their owners empty on a schedule after moving the files unchanged to an archive: primary prefix -> archive
#: prefix. A pin under the primary is accepted only beside its archive address in the same file.
ARCHIVED: dict[str, str] = {
    "https://dl.fedoraproject.org/pub/fedora/linux/": "https://dl.fedoraproject.org/pub/archive/fedora/linux/",
}

__all__ = ["ARCHIVED", "DURABLE", "NOT_DOWNLOADED", "ROLLING", "RULE", "addresses", "findings", "scanned",
           "tree_findings", "working_tree_contents", "working_tree_findings"]

#: The rule's own tables are its declarations, not pins.
OWN = "scripts/durable_download_check.py"
_ADDRESS = re.compile(r"(?<![A-Za-z0-9+.-])(https?)://([^/\s\"'<>{}()\\?#]*)([^\s\"'<>\\]*)")
_HOST = re.compile(r"[a-z0-9](?:[a-z0-9-]*[a-z0-9])?(?:\.[a-z0-9](?:[a-z0-9-]*[a-z0-9])?)*\.[a-z]{2,}")
_RESERVED = (".invalid", ".example", ".test", ".localhost", ".local", "example.com", "example.org", "example.net")


def scanned(paths: Iterable[str]) -> list[str]:
    """The Python files whose string literals this rule reads, in path order."""

    def read(path: str) -> bool:
        if not path.endswith(".py") or path == OWN:
            return False
        if path.startswith(("scripts/", "root/scripts/", "tests/vm/vm_acceptance/")):
            return True
        return path.startswith("tools/fresh-install/") and not path.rsplit("/", 1)[-1].startswith("test_")

    return sorted(path for path in paths if read(path))


def _literals(tree: ast.AST) -> list[tuple[int, int, str]]:
    """(first line, first line of its innermost statement, text) of every string literal outside docstrings; an
    f-string gives its literal parts, with "{}" for each placeholder."""

    prose = _docstrings(tree)
    statement_of: dict[int, int] = {}
    # ast.walk visits outer statements first, so an inner one overwrites what an outer one claimed.
    for statement in ast.walk(tree):
        if isinstance(statement, ast.stmt):
            for node in ast.walk(statement):
                statement_of[id(node)] = statement.lineno
    parts = set()
    found = []
    for node in ast.walk(tree):
        if isinstance(node, ast.JoinedStr):
            parts.update(id(value) for value in node.values)
            text = "".join(value.value if isinstance(value, ast.Constant) else "{}" for value in node.values)
            found.append((node.lineno, statement_of.get(id(node), node.lineno), text))
    for node in ast.walk(tree):
        if isinstance(node, ast.Constant) and isinstance(node.value, str) and id(node) not in prose \
                and id(node) not in parts:
            found.append((node.lineno, statement_of.get(id(node), node.lineno), node.value))
    return found


def addresses(text: str) -> list[str]:
    """The public addresses in one literal's text, each up to its first space, quote or placeholder."""

    found = []
    for match in _ADDRESS.finditer(text):
        host = match.group(2).lower()
        if ":" in host:
            host = host.split(":", 1)[0]
        if not _HOST.fullmatch(host) or host.endswith(_RESERVED) or host == "localhost":
            continue
        found.append(match.group(0))
    return found


def _under(address: str, prefix: str) -> bool:
    return address.startswith(prefix) or (prefix.endswith("/") and address == prefix[:-1])


def durable(address: str) -> bool:
    return any(_under(address, prefix) for prefix in DURABLE)


def _archive_of(address: str) -> str | None:
    for primary, archive in ARCHIVED.items():
        if _under(address, primary):
            return archive + address[len(primary):] if address.startswith(primary) else archive[:-1]
    return None


def findings(path: str, content: bytes) -> list[tuple[str, str]]:
    """(finding, rule) for every address in one file this rule refuses, and every declaration that covers none."""

    try:
        source = content.decode("utf-8")
        tree = ast.parse(source, filename=path)
    except (UnicodeDecodeError, SyntaxError, ValueError):
        return [(f"{path}: cannot be read as Python, so its download addresses cannot be checked", RULE)]
    literals = [(line, statement, address) for line, statement, text in _literals(tree)
                for address in addresses(text)]
    present = {address for _, _, address in literals}
    rolling, preamble = _comments(source, ROLLING)
    cited, _ = _comments(source, NOT_DOWNLOADED)
    used: set[int] = set()
    results = []
    declared = rolling | cited
    for line, statement, address in sorted(literals):
        if durable(address):
            continue
        archive = _archive_of(address)
        if archive is not None and archive in present:
            continue
        covering = _covering_lines(line, declared, preamble) | _covering_lines(statement, declared, preamble)
        if covering:
            used.update(covering)
            continue
        if archive is not None:
            results.append((f"{path}:{line}: {address} is on a tree its owner empties after moving the files to "
                            f"{_archive_prefix(address)}, and this file pins no archive address {archive} to try "
                            "after it", RULE))
        else:
            results.append((f"{path}:{line}: {address} is not on a source declared to keep its files", RULE))
    for line in sorted(declared - used):
        results.append((f"{path}:{line}: this declaration covers no address that needs one; remove it",
                        RULE))
    return results


def _covering_lines(line: int, marked: set[int], preamble: set[int]) -> set[int]:
    """The declaration lines that cover the literal starting on `line`."""

    lines = set()
    while True:
        if line in marked:
            lines.add(line)
        line -= 1
        if line not in preamble:
            return lines


def _archive_prefix(address: str) -> str:
    return next(archive for primary, archive in ARCHIVED.items() if _under(address, primary))


_DRIVER = TreeCheckRule(scanned, findings=findings, exit_on_findings=False, namespace=globals())
tree_findings, working_tree_findings = _DRIVER.tree_entry_points()
working_tree_contents = _DRIVER.working_tree_contents

if __name__ == "__main__":
    _DRIVER.cli()
