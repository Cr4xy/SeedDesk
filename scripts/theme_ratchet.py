#!/usr/bin/env python3
"""Holds SeedDesk's interface colours and corner radii to the theme.

    theme_ratchet.py check               every package against the baseline
    theme_ratchet.py record              write today's counts as the baseline
    theme_ratchet.py count DIRECTORY     one directory's counts, as JSON

Every interface colour and corner radius SeedDesk draws is meant to come from
the theme (`crates/seeddesk-appearance/src/appearance/theme`) or a skin, so a theme
file can change it. This counts the literal ones still written anywhere else,
package by package, and holds each package to the count recorded in
`config/theme-ratchet.json`, which may only go down: `check` fails when a
package has more than its baseline, and `record` refuses to write a count
higher than the one recorded. A package with fewer passes `check`, which
names it, and `record` writes the lower count.

The packages are every Cargo package SeedDesk keeps outside `apps/`: the
root, `crates/*`, `crates/apps/*` and the rest. A file belongs to the package
of the nearest `Cargo.toml` above it. An app is counted by its own
`check-app-<id>` job instead, through `count_directory`, with its baseline
kept in its own directory, because a check of each app belongs to that app.

What counts, in code (comments are not code):

* a colour: an `[r, g, b, a]` array of four integers no larger than 255, an
  opaque `0xffrrggbb` word, a `Color(r, g, b)` or `Color::rgb(...)` call with
  a literal first channel, and a `#rrggbb` or `#rrggbbaa` string;
* a corner radius: a number given to a name containing `radius`, `radii`,
  `corner` or `rounding`, as a field (`radius: 6`) or a binding
  (`const RADIUS: i32 = 4`, `let corner = 2.0`).

What does not count: the theme and skin modules the baseline lists as
`excluded`, test code (a file in a `tests` directory, a `tests.rs`, a file
whose name ends in `_tests.rs` or `_test.rs`, and everything from an inline
`#[cfg(test)]` module to the end of its file, plus individual `#[test]`
functions in mixed files), and a line that says it holds
content rather than interface with the marker `theme-ratchet: content` —
documents, artwork, a picture's pixels, chart series, syntax colours, game
scenes. The patterns are deliberately simple, so a count is a measure of
progress, not a proof that no interface colour hides elsewhere.

`make tree-check` asks the same of each gate's change first
(`changed_problems`): only a change that adds a literal, or touches a
manifest or the baseline, has the whole ratchet decide.
"""

from __future__ import annotations

import argparse
from dataclasses import dataclass, field
import io
import json
import os
from pathlib import Path, PurePosixPath
import re
import sys
from typing import Iterable, Mapping

ROOT = Path(__file__).resolve().parents[1]
SCRIPTS = ROOT / "scripts"
if os.fspath(SCRIPTS) not in sys.path:
    sys.path.insert(0, os.fspath(SCRIPTS))
import atomic_file  # noqa: E402
from check_identity import mask_rust  # noqa: E402

BASELINE = Path("config/theme-ratchet.json")
KINDS = ("colours", "radii")
# A line carrying this is content, not interface, and is never counted.
CONTENT_MARKER = "theme-ratchet: content"
# Directories that hold no package of SeedDesk's own: its apps, which their
# own jobs count; asset repositories a gate composes in; vendored crates; and
# build and scratch output.
OUTSIDE = frozenset({"apps", "app-repositories", "third-party"})
SKIPPED = frozenset({"target", ".git", ".artifacts", "node_modules"})

_BYTE = r"(?:25[0-5]|2[0-4]\d|1\d\d|\d\d?)"
_SUFFIX = r"(?:_?u8)?"
COLOUR_PATTERNS = (
    re.compile(rf"\[\s*{_BYTE}{_SUFFIX}\s*,\s*{_BYTE}{_SUFFIX}\s*,\s*{_BYTE}{_SUFFIX}\s*,\s*{_BYTE}{_SUFFIX}\s*\]"),
    re.compile(r"\b0x[fF]{2}_?[0-9a-fA-F]{2}_?[0-9a-fA-F]{2}_?[0-9a-fA-F]{2}(?:_?u32)?\b"),
    re.compile(r"\bColor(?:::rgba?)?\s*\(\s*(?:0x[0-9a-fA-F]{1,2}|\d{1,3})\s*,"),
    re.compile(r"#[0-9a-fA-F]{6}(?:[0-9a-fA-F]{2})?\b"),
)
_ROUNDED = r"\b\w*(?:radius|radii|corner|rounding)\w*"
_NUMBER = r"-?\d+(?:\.\d+)?(?:_?[iuf](?:8|16|32|64|size))?"
RADIUS_PATTERNS = (
    re.compile(rf"(?i){_ROUNDED}\s*:\s*{_NUMBER}\s*(?=[,}}\)\n]|$)"),
    re.compile(rf"(?i){_ROUNDED}\s*(?::\s*[\w<>\[\]; ]+)?=\s*{_NUMBER}\s*;"),
)
TEST_MODULE = re.compile(r"^\s*#\[cfg\(test\)\]\s*$")
MODULE_OPENS = re.compile(r"^\s*(?:pub(?:\([^)]*\))?\s+)?mod\s+\w+\s*\{")
TEST_FUNCTION = re.compile(
    r"#\s*\[\s*test\s*\]\s*(?:#\s*\[[^\[\]]*\]\s*)*"
    r"(?:pub(?:\([^)]*\))?\s+)?fn\s+\w+\s*\(\s*\)[^{;]*\{"
)


class RatchetError(RuntimeError):
    """The baseline cannot be read or written as asked."""


@dataclass
class Found:

    path: str
    line: int
    kind: str
    text: str


@dataclass
class Counts:
    colours: int = 0
    radii: int = 0
    found: list[Found] = field(default_factory=list)

    def as_record(self) -> dict[str, int]:
        return {"colours": self.colours, "radii": self.radii}


def is_test_file(relative: str) -> bool:
    parts = relative.split("/")
    name = parts[-1]
    return ("tests" in parts[:-1] or name == "tests.rs"
            or name.endswith("_tests.rs") or name.endswith("_test.rs"))


def code_of(line: str) -> str:
    """The line without its comment. A `//` inside a string ends the code
    early, which costs at most a literal on that line."""

    return line.split("//", 1)[0]


def without_test_functions(source: str) -> str:
    """Blank complete test functions while preserving offsets and line numbers; uses `mask_rust` so
    braces in comments or literals cannot end a function early or hide production code after it.
    """
    if TEST_FUNCTION.search(source) is None:
        return source
    masked, _ = mask_rust(source)
    pieces = []
    kept = 0
    for match in TEST_FUNCTION.finditer(masked):
        if match.start() < kept:
            continue
        depth = 0
        for index in range(match.end() - 1, len(masked)):
            if masked[index] == "{":
                depth += 1
            elif masked[index] == "}":
                depth -= 1
                if depth == 0:
                    end = index + 1
                    pieces.extend([source[kept:match.start()],
                                   re.sub(r"[^\n]", " ", source[match.start():end])])
                    kept = end
                    break
    pieces.append(source[kept:])
    return "".join(pieces)


def count_file(path: Path, relative: str, counts: Counts) -> None:

    count_text(path.read_text(encoding="utf-8", errors="replace"), relative, counts)


def count_text(source: str, relative: str, counts: Counts) -> None:

    lines = without_test_functions(source).splitlines()
    for number, line in enumerate(lines, start=1):
        if TEST_MODULE.match(line):
            following = next((rest for rest in lines[number:] if rest.strip()), "")
            if MODULE_OPENS.match(following):
                return
        if CONTENT_MARKER in line:
            continue
        code = code_of(line)
        for kind, patterns in (("colours", COLOUR_PATTERNS), ("radii", RADIUS_PATTERNS)):
            for pattern in patterns:
                for match in pattern.finditer(code):
                    counts.found.append(Found(relative, number, kind, match.group(0).strip()))
                    if kind == "colours":
                        counts.colours += 1
                    else:
                        counts.radii += 1


def _excluded(relative: str, excluded: tuple[str, ...]) -> bool:
    return any(relative == entry or (entry.endswith("/") and relative.startswith(entry))
               for entry in excluded)


def _rust_files(root: Path, below: Path, outside: frozenset[str] = frozenset(), listed=None):
    """Every Rust source below `below`, as paths relative to `root`, skipping
    build and scratch output and the top-level directories in `outside`, and,
    when `listed` names the files of the tree, every file it does not list."""

    if listed is not None:
        prefix = "" if below == root else below.relative_to(root).as_posix() + "/"
        for relative in sorted(listed):
            if not relative.endswith(".rs") or not relative.startswith(prefix):
                continue
            parts = relative.split("/")
            if parts[0] in outside or any(part in SKIPPED for part in parts[:-1]):
                continue
            yield root / relative, relative
        return
    for directory, subdirectories, files in os.walk(below):
        top = Path(directory) == root
        subdirectories[:] = sorted(name for name in subdirectories
                                   if name not in SKIPPED and not (top and name in outside))
        for name in sorted(files):
            if name.endswith(".rs"):
                path = Path(directory) / name
                relative = path.relative_to(root).as_posix()
                yield path, relative


def count_directory(directory: Path, excluded: tuple[str, ...] = ()) -> Counts:
    """Every literal in the Rust sources below `directory`, test code and
    content left out. This is what an app's own check calls for its
    directory, wherever the app lies."""

    directory = directory.resolve()
    counts = Counts()
    for path, relative in _rust_files(directory, directory):
        if is_test_file(relative) or _excluded(relative, excluded):
            continue
        count_file(path, relative, counts)
    return counts


def packages(root: Path, listed=None) -> list[str]:
    """Every Cargo package SeedDesk keeps outside its apps, as the directory
    of its `Cargo.toml` relative to the checkout, `.` for the root; of those
    `listed` lists, when it names the files of the tree."""

    found = []
    if listed is not None:
        for relative in sorted(listed):
            parts = relative.split("/")
            if parts[-1] != "Cargo.toml":
                continue
            if parts[0] in OUTSIDE or any(part in SKIPPED for part in parts[:-1]):
                continue
            manifest = (root / relative).read_text(encoding="utf-8", errors="replace")
            if re.search(r"(?m)^\[package\]", manifest):
                found.append("/".join(parts[:-1]) if len(parts) > 1 else ".")
        return sorted(found)
    for directory, subdirectories, files in os.walk(root):
        top = Path(directory) == root
        subdirectories[:] = sorted(name for name in subdirectories
                                   if name not in SKIPPED and not (top and name in OUTSIDE))
        if "Cargo.toml" in files:
            manifest = (Path(directory) / "Cargo.toml").read_text(encoding="utf-8", errors="replace")
            if re.search(r"(?m)^\[package\]", manifest):
                found.append(Path(directory).relative_to(root).as_posix())
    return sorted(found)


def count_packages(root: Path, excluded: tuple[str, ...], listed=None) -> dict[str, Counts]:
    """Every package's literals, each file counted for the package whose
    `Cargo.toml` is nearest above it; only of the files `listed` lists, when
    it names the files of the tree."""

    root = root.resolve()
    owners = packages(root, listed)
    counts = {package: Counts() for package in owners}
    nearest_first = sorted(owners, key=len, reverse=True)
    for path, relative in _rust_files(root, root, OUTSIDE, listed):
        if is_test_file(relative) or _excluded(relative, excluded):
            continue
        owner = next((package for package in nearest_first
                      if package == "." or relative.startswith(package + "/")), None)
        if owner is not None:
            count_file(path, relative, counts[owner])
    return counts


def read_baseline(root: Path) -> dict:
    path = root / BASELINE
    try:
        baseline = json.loads(path.read_text(encoding="utf-8"))
    except (OSError, ValueError) as error:
        raise RatchetError(f"{BASELINE} cannot be read: {error}") from error
    if not isinstance(baseline.get("excluded"), list) or not isinstance(baseline.get("packages"), dict):
        raise RatchetError(f"{BASELINE} needs an `excluded` list and a `packages` table")
    for package, record in baseline["packages"].items():
        if not isinstance(record, dict) or sorted(record) != sorted(KINDS) or not all(
                isinstance(record[kind], int) and record[kind] >= 0 for kind in KINDS):
            raise RatchetError(f"{BASELINE}: {package} needs a count of colours and of radii")
    return baseline


def write_baseline(root: Path, baseline: dict) -> None:
    atomic_file.write_text(root / BASELINE, json.dumps(baseline, indent=2) + "\n", encoding="utf-8")


def check(root: Path, out=sys.stdout, listed=None) -> list[str]:
    """Return problem lines for packages exceeding baseline or lacking one (empty passes). When
    `listed` is given (from `scripts/tree_check_memo.py`), unlisted/stray/ignored files are skipped.
    """

    baseline = read_baseline(root)
    counts = count_packages(root, tuple(baseline["excluded"]), listed)
    problems = []
    for package, found in counts.items():
        recorded = baseline["packages"].get(package)
        if recorded is None:
            problems.append(f"{package} has no recorded counts: run `python3 scripts/theme_ratchet.py record` "
                            f"and commit {BASELINE} ({found.colours} colours, {found.radii} radii)")
            continue
        for kind in KINDS:
            now = getattr(found, kind)
            if now > recorded[kind]:
                places = [item for item in found.found if item.kind == kind]
                listed = "\n".join(f"    {item.path}:{item.line}: {item.text}" for item in places[:200])
                more = f"\n    … and {len(places) - 200} more" if len(places) > 200 else ""
                problems.append(
                    f"{package} writes {now} literal {kind}, more than the {recorded[kind]} recorded. Take the "
                    f"new one from the theme, or mark a content line `// {CONTENT_MARKER}`. Every one it "
                    f"holds:\n{listed}{more}")
            elif now < recorded[kind]:
                print(f"{package}: {now} literal {kind}, fewer than the {recorded[kind]} recorded; "
                      "`theme_ratchet.py record` lowers the baseline.", file=out)
    for package in sorted(set(baseline["packages"]) - set(counts)):
        print(f"{package} is recorded but is no package any more; `theme_ratchet.py record` drops it.", file=out)
    return problems


def watched(relative: str) -> bool:
    """Whether a change to the file can change what `check` decides: a Rust
    source of a package it counts, a manifest, or the baseline."""

    parts = relative.split("/")
    if parts[0] in OUTSIDE or any(part in SKIPPED for part in parts[:-1]):
        return False
    return relative.endswith(".rs") or parts[-1] == "Cargo.toml" or relative == BASELINE.as_posix()


def changed_problems(root: Path, files: Iterable[str], changes: Mapping[str, tuple[bytes | None, bytes | None]],
                     out=None) -> list[str]:
    """Incremental `check` from `changes` (`path -> (base_bytes, now_bytes)`, `None` where absent)
    against a passing base: falls back to full `check` only if a manifest/baseline changed or a
    package gained a literal.
    """

    listed = frozenset(files)
    if any(PurePosixPath(path).name == "Cargo.toml" or path == BASELINE.as_posix() for path in changes):
        return check(root, out=out or io.StringIO(), listed=listed)
    excluded = tuple(read_baseline(root)["excluded"])
    manifests = sorted((str(PurePosixPath(path).parent) for path in listed
                        if PurePosixPath(path).name == "Cargo.toml"), key=len, reverse=True)
    risen: dict[tuple[str, str], int] = {}
    for path, (before, after) in changes.items():
        if not path.endswith(".rs") or is_test_file(path) or _excluded(path, excluded):
            continue
        package = next((directory for directory in manifests
                        if directory == "." or path.startswith(directory + "/")), ".")
        for sign, content in ((-1, before), (1, after)):
            if content is None:
                continue
            counts = Counts()
            count_text(content.decode("utf-8", errors="replace"), path, counts)
            for kind in KINDS:
                risen[(package, kind)] = risen.get((package, kind), 0) + sign * getattr(counts, kind)
    if not any(delta > 0 for delta in risen.values()):
        return []
    return check(root, out=out or io.StringIO(), listed=listed)


def record(root: Path) -> dict:
    """Writes today's counts, refusing any that rose. A new package is
    recorded as it stands; a vanished one is dropped."""

    baseline = read_baseline(root)
    counts = count_packages(root, tuple(baseline["excluded"]))
    risen = [f"{package}: {kind} rose from {baseline['packages'][package][kind]} to {getattr(found, kind)}"
             for package, found in counts.items() if package in baseline["packages"]
             for kind in KINDS if getattr(found, kind) > baseline["packages"][package][kind]]
    if risen:
        raise RatchetError("the baseline only goes down; these rose: " + "; ".join(risen))
    baseline["packages"] = {package: counts[package].as_record() for package in sorted(counts)}
    write_baseline(root, baseline)
    return baseline


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--root", type=Path, default=ROOT, help="the SeedDesk checkout; default: this one")
    commands = parser.add_subparsers(dest="command", required=True)
    commands.add_parser("check", help="hold every package to its baseline")
    commands.add_parser("record", help="write today's counts, refusing any rise")
    counting = commands.add_parser("count", help="print one directory's counts as JSON")
    counting.add_argument("directory", type=Path)
    arguments = parser.parse_args(argv)
    root = arguments.root.resolve()
    try:
        if arguments.command == "count":
            directory = arguments.directory if arguments.directory.is_absolute() else root / arguments.directory
            print(json.dumps(count_directory(directory).as_record()))
            return 0
        if arguments.command == "record":
            baseline = record(root)
            print(f"Recorded the literal colours and radii of {len(baseline['packages'])} packages in {BASELINE}.")
            return 0
        problems = check(root)
    except RatchetError as error:
        print(f"theme_ratchet: {error}", file=sys.stderr)
        return 1
    if problems:
        print("Interface literals rose outside the theme:", file=sys.stderr)
        for problem in problems:
            print(f"- {problem}", file=sys.stderr)
        return 1
    print("No package writes more literal colours or corner radii outside the theme than its baseline records.")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
