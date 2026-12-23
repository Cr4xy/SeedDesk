#!/usr/bin/env python3
"""Holds SeedDesk's interface colours, corner radii, baseline hygiene, and theme blindness.

    theme_ratchet.py check               every package against the baseline + workspace checks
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

`check` also enforces four workspace-wide architectural invariants on every
commit:

1. **Zero legacy baseline exceptions:** `config/theme-ratchet.json` must carry
   no retired theme-engine exclusions (`effect`/`reactive`), no retired crates
   (`crates/seeddesk-reactive-background`), no stale excluded paths, and zero
   literal colours/radii in the core render/theme-engine crates.
2. **Workspace-wide zero-theme-name blindness:** no runtime Rust source across
   `crates/`, `src/`, or `apps/settings/` (outside the themes themselves, the
   offline `theme_convert` migration tool, test harnesses, and physical printer
   `"paper"` UI prose) may hardcode any shipped theme name other than
   `"original"`.
3. **Zero legacy `motion.*.effect` declarations:** no shipped theme manifest
   under `crates/seeddesk-appearance/themes/` may declare a retired legacy
   `"effect"` block inside any `"motion"` slot (all window transition effects
   use Theme Bundle 2.0 `effect_material` WGSL shaders).
4. **Zero retired `flourish` fields:** no shipped theme manifest may carry a
   `"flourish"` key anywhere; what a theme draws with a moving window is its
   `effect_material` shader or its particles.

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
(`changed_problems`): only a change that adds a literal, names a shipped theme
in runtime code, adds/changes a theme manifest, or touches a manifest or the
baseline has the ratchet reject or re-run in full.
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

THEMES_DIR = "crates/seeddesk-appearance/themes"
ORIGINAL_NAME = "original"
RETIRED_PACKAGES = frozenset({"crates/seeddesk-reactive-background"})
FORBIDDEN_EXCLUSION_TOKENS = ("effect", "reactive")
# Sole exclusions permitted in SeedDesk's own checkout: icon sets, skins, and themes.
ALLOWED_APPEARANCE_EXCLUDED = frozenset({
    "crates/seeddesk-appearance/src/appearance/icon_set.rs",
    "crates/seeddesk-appearance/src/appearance/icon_set/",
    "crates/seeddesk-appearance/src/appearance/skin.rs",
    "crates/seeddesk-appearance/src/appearance/skin/",
    "crates/seeddesk-appearance/src/appearance/theme.rs",
    "crates/seeddesk-appearance/src/appearance/theme/",
})
ZERO_LITERAL_ENGINE_PACKAGES = (
    "crates/seeddesk-render",
    "crates/seeddesk-renderer",
    "crates/seeddesk-scene",
    "crates/seeddesk-theme-kit",
    "crates/seeddesk-theme-sdk",
    "crates/seeddesk-theme-wasm",
)
THEME_NAME_SCAN_ROOTS = ("crates/", "src/", "apps/settings/")
THEME_NAME_EXCLUDED_PREFIXES = (
    "crates/seeddesk-appearance/themes/",
    "crates/seeddesk-appearance/src/theme_convert/",
    "src/compositor/headless/",
)
THEME_NAME_EXCLUDED_FILES = frozenset({
    "crates/seeddesk-appearance/src/theme_convert.rs",
})
_CFG_TEST_RE = re.compile(r"#\s*\[\s*cfg\s*\(\s*test\s*\)\s*\]")
_WORD_SPLIT = re.compile(r"[^A-Za-z0-9_-]+")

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
    for entry in baseline["excluded"]:
        if not isinstance(entry, str) or not entry:
            raise RatchetError(f"{BASELINE}: every `excluded` entry must be a non-empty string")
    for package, record in baseline["packages"].items():
        if not isinstance(record, dict) or sorted(record) != sorted(KINDS) or not all(
                isinstance(record[kind], int) and record[kind] >= 0 for kind in KINDS):
            raise RatchetError(f"{BASELINE}: {package} needs a count of colours and of radii")
    return baseline


def write_baseline(root: Path, baseline: dict) -> None:
    atomic_file.write_text(root / BASELINE, json.dumps(baseline, indent=2) + "\n", encoding="utf-8")


def _excluded_exists(root: Path, entry: str, listed=None) -> bool:
    if listed is not None:
        if entry.endswith("/"):
            return any(path.startswith(entry) for path in listed)
        return entry in listed
    return (root / entry.rstrip("/")).exists()


def baseline_hygiene_problems(root: Path, baseline: dict, listed=None) -> list[str]:
    """Enforce zero legacy exclusions, retired crates, stale exclusions, or non-zero engine baselines."""
    problems: list[str] = []
    excluded = baseline["excluded"]
    packages_map = baseline["packages"]

    for entry in excluded:
        low = entry.lower()
        for token in FORBIDDEN_EXCLUSION_TOKENS:
            if token in low:
                problems.append(
                    f"{BASELINE}: legacy exclusion {entry!r} contains forbidden token {token!r}"
                )
                break

    for retired in sorted(RETIRED_PACKAGES):
        if retired in packages_map:
            problems.append(f"{BASELINE}: retired package {retired!r} must not remain in baseline")

    for pkg in ZERO_LITERAL_ENGINE_PACKAGES:
        record = packages_map.get(pkg)
        if record is not None and (record["colours"] != 0 or record["radii"] != 0):
            problems.append(
                f"{BASELINE}: {pkg} must stay at 0 colours and 0 radii "
                f"(found colours={record['colours']}, radii={record['radii']})"
            )

    if "crates/seeddesk-appearance" in packages_map:
        excluded_set = set(excluded)
        extra = sorted(excluded_set - ALLOWED_APPEARANCE_EXCLUDED)
        missing = sorted(ALLOWED_APPEARANCE_EXCLUDED - excluded_set)
        if extra:
            problems.append(
                f"{BASELINE}: unexpected excluded entries (zero legacy exceptions permitted): {extra}"
            )
        if missing:
            problems.append(f"{BASELINE}: missing expected appearance exclusions: {missing}")
        if len(excluded) != len(excluded_set):
            problems.append(f"{BASELINE}: duplicate entries in `excluded`")
        for entry in excluded:
            if not _excluded_exists(root, entry, listed):
                problems.append(f"{BASELINE}: excluded path {entry!r} does not exist in tree")
        for pkg in ZERO_LITERAL_ENGINE_PACKAGES:
            if pkg not in packages_map:
                problems.append(f"{BASELINE}: missing required engine package {pkg!r}")

    return problems


def shipped_theme_names(root: Path, listed=None) -> frozenset[str]:
    """Discover shipped theme names other than `original` from `crates/seeddesk-appearance/themes/`."""
    prefix = f"{THEMES_DIR}/"
    names: set[str] = set()
    if listed is not None:
        for relative in listed:
            if not relative.startswith(prefix):
                continue
            rest = relative[len(prefix):]
            if not rest or rest.startswith("."):
                continue
            if rest.endswith("/theme.json") and rest.count("/") == 1:
                name = rest[:-len("/theme.json")]
            elif rest.endswith(".json") and "/" not in rest:
                name = rest[:-len(".json")]
                if name in {"tjm", "order"}:
                    continue
            else:
                continue
            if name and name != ORIGINAL_NAME and not name.startswith("."):
                names.add(name)
        return frozenset(names)

    themes_dir = root / THEMES_DIR
    if not themes_dir.is_dir():
        return frozenset()
    for entry in sorted(themes_dir.iterdir()):
        name = entry.name
        if name.startswith("."):
            continue
        if entry.is_dir() and (entry / "theme.json").is_file():
            theme_name = name
        elif entry.is_file() and name.endswith(".json"):
            stem = name[:-len(".json")]
            if stem in {"tjm", "order"}:
                continue
            theme_name = stem
        else:
            continue
        if theme_name != ORIGINAL_NAME:
            names.add(theme_name)
    return frozenset(names)


def shipped_theme_manifest_paths(root: Path, listed=None) -> list[str]:
    """Return sorted relative paths of shipped theme manifests under `crates/seeddesk-appearance/themes/`."""
    prefix = f"{THEMES_DIR}/"
    paths: list[str] = []
    if listed is not None:
        for relative in sorted(listed):
            if not relative.startswith(prefix):
                continue
            rest = relative[len(prefix):]
            if not rest or rest.startswith("."):
                continue
            if rest.endswith("/theme.json") and rest.count("/") == 1:
                paths.append(relative)
            elif rest.endswith(".json") and "/" not in rest:
                stem = rest[:-len(".json")]
                if stem not in {"tjm", "order"}:
                    paths.append(relative)
        return paths

    themes_dir = root / THEMES_DIR
    if not themes_dir.is_dir():
        return []
    for entry in sorted(themes_dir.iterdir()):
        name = entry.name
        if name.startswith("."):
            continue
        if entry.is_dir() and (entry / "theme.json").is_file():
            paths.append(f"{THEMES_DIR}/{name}/theme.json")
        elif entry.is_file() and name.endswith(".json"):
            stem = name[:-len(".json")]
            if stem not in {"tjm", "order"}:
                paths.append(f"{THEMES_DIR}/{name}")
    return paths


def _flourish_places(value, place: str) -> list[str]:
    """Every place in a manifest's JSON `value` holding a `"flourish"` key, as dotted paths."""
    found: list[str] = []
    if isinstance(value, dict):
        for key, inner in value.items():
            at = f"{place}.{key}" if place else str(key)
            if key == "flourish":
                found.append(at)
            found.extend(_flourish_places(inner, at))
    elif isinstance(value, list):
        for index, inner in enumerate(value):
            found.extend(_flourish_places(inner, f"{place}[{index}]"))
    return found


def shipped_theme_manifest_problems(root: Path, listed=None) -> list[str]:
    """Enforce zero legacy `motion.*.effect` declarations and zero retired `flourish` fields
    across shipped theme manifests."""
    problems: list[str] = []
    for relative in shipped_theme_manifest_paths(root, listed):
        path = root / relative
        try:
            data = json.loads(path.read_text(encoding="utf-8"))
        except (OSError, ValueError) as error:
            problems.append(f"{relative}: cannot read shipped theme manifest: {error}")
            continue
        if not isinstance(data, dict):
            continue
        for place in _flourish_places(data, ""):
            problems.append(
                f"{relative}: {place} names a retired shell flourish "
                "(draw it in the transition's effect_material or as particles instead)"
            )
        motion = data.get("motion")
        if not isinstance(motion, dict):
            continue
        for slot, value in sorted(motion.items()):
            if isinstance(value, dict) and "effect" in value:
                problems.append(
                    f"{relative}: motion.{slot} must not declare retired legacy 'effect' "
                    "(use effect_material instead)"
                )
    return problems


def _is_theme_manifest_path(relative: str) -> bool:
    return relative.startswith(f"{THEMES_DIR}/") and relative.endswith(".json")


def _is_theme_name_scanned(relative: str) -> bool:
    if not relative.endswith(".rs") or not relative.startswith(THEME_NAME_SCAN_ROOTS):
        return False
    parts = relative.split("/")
    if any(part in SKIPPED or part in ("benches", "examples") for part in parts[:-1]):
        return False
    if is_test_file(relative):
        return False
    if relative in THEME_NAME_EXCLUDED_FILES:
        return False
    if relative.startswith(THEME_NAME_EXCLUDED_PREFIXES):
        return False
    return True


def runtime_string_literals(source: str) -> list[tuple[int, str]]:
    """Return `(line, text)` for every string literal compiled outside comments and tests."""
    source = without_test_functions(source)
    literals: list[tuple[int, str]] = []
    passing_over: int | None = None
    i = 0
    n = len(source)
    line = 1
    while i < n:
        ch = source[i]
        if ch == "#":
            match = _CFG_TEST_RE.match(source, i)
            if match is not None:
                if passing_over is None:
                    passing_over = 0
                line += source.count("\n", i, match.end())
                i = match.end()
                continue
        if ch == "/" and i + 1 < n:
            nxt = source[i + 1]
            if nxt == "/":
                end = source.find("\n", i + 2)
                i = n if end == -1 else end
                continue
            if nxt == "*":
                depth = 1
                i += 2
                while i < n and depth > 0:
                    c = source[i]
                    if c == "\n":
                        line += 1
                        i += 1
                    elif c == "/" and i + 1 < n and source[i + 1] == "*":
                        depth += 1
                        i += 2
                    elif c == "*" and i + 1 < n and source[i + 1] == "/":
                        depth -= 1
                        i += 2
                    else:
                        i += 1
                continue
        if ch in ('"', "r", "b", "c"):
            prev_ident = i > 0 and (source[i - 1].isalnum() or source[i - 1] == "_")
            if ch == '"' or not prev_ident:
                j = i
                if source[j] in ("b", "c") and j + 1 < n and source[j + 1] in ('"', "r"):
                    j += 1
                if source[j] == "r" and j + 1 < n and source[j + 1] in ('"', "#"):
                    k = j + 1
                    hashes = 0
                    while k < n and source[k] == "#":
                        hashes += 1
                        k += 1
                    if k < n and source[k] == '"':
                        start_line = line
                        k += 1
                        end_seq = '"' + ("#" * hashes)
                        end = source.find(end_seq, k)
                        if end == -1:
                            break
                        lit = source[k:end]
                        line += lit.count("\n")
                        if passing_over is None:
                            literals.append((start_line, lit))
                        i = end + len(end_seq)
                        continue
                if source[j] == '"':
                    start_line = line
                    k = j + 1
                    escaped = False
                    while k < n:
                        c = source[k]
                        if c == "\n":
                            line += 1
                        if c == '"' and not escaped:
                            if passing_over is None:
                                literals.append((start_line, source[j + 1:k]))
                            i = k + 1
                            break
                        escaped = (c == "\\") and not escaped
                        k += 1
                    else:
                        break
                    continue
        if ch == "'":
            if i + 1 < n and source[i + 1] == "\\":
                end = source.find("'", i + 2)
                if end != -1 and end - i <= 12 and "\n" not in source[i:end]:
                    i = end + 1
                    continue
            elif i + 2 < n and source[i + 2] == "'" and source[i + 1] != "\n":
                i += 3
                continue
        if passing_over is not None:
            if ch in "([{":
                passing_over += 1
            elif ch in ")]}":
                if passing_over == 0 or (ch == "}" and passing_over == 1):
                    passing_over = None
                else:
                    passing_over -= 1
            elif ch in ";," and passing_over == 0:
                passing_over = None
        if ch == "\n":
            line += 1
        i += 1
    return literals


def _is_physical_printer_paper_prose(relative: str, word: str, literal: str) -> bool:
    """True only for documented CUPS/document printing strings about physical printer paper."""
    if word != "paper":
        return False
    is_printer_file = (
        relative in (
            "crates/seeddesk-desktop/src/desktop/printing.rs",
            "crates/seeddesk-printing/src/lib.rs",
        )
        or relative.startswith((
            "apps/settings/src/pages/printers/",
            "crates/apps/seeddesk-app-documents/src/printing/",
        ))
    )
    if not is_printer_file:
        return False
    low = literal.lower()
    if (
        "paper size" in low
        or "paper completion" in low
        or "paper and color" in low
        or "load paper in the printer" in low
        or "paper jam" in low
        or "margins for this paper" in low
        or "larger paper or smaller margins" in low
        or "too long for this paper" in low
    ):
        return True
    return (
        relative == "crates/apps/seeddesk-app-documents/src/printing/mod.rs"
        and literal in ("print.paper", "paper")
    )


def theme_name_problems_in_source(
    relative: str,
    source: str,
    theme_names: frozenset[str],
    prefilter: re.Pattern[str] | None = None,
) -> list[str]:
    """Return problem descriptions if runtime literals in `source` name any shipped theme."""
    if not theme_names:
        return []
    if prefilter is not None and prefilter.search(source) is None:
        return []
    hits: list[tuple[int, str]] = []
    for lineno, literal in runtime_string_literals(source):
        for word in _WORD_SPLIT.split(literal):
            if word in theme_names and not _is_physical_printer_paper_prose(relative, word, literal):
                hits.append((lineno, word))
    if not hits:
        return []
    places = "\n".join(f"    {relative}:{lineno}: {word!r}" for lineno, word in hits[:50])
    more = f"\n    … and {len(hits) - 50} more" if len(hits) > 50 else ""
    return [
        f"{relative} names shipped theme(s) in runtime string literals "
        f"(engine code may name only {ORIGINAL_NAME!r}):\n{places}{more}"
    ]


def theme_name_problems(root: Path, listed=None) -> list[str]:
    """Check that no runtime Rust source across the workspace names a shipped theme."""
    theme_names = shipped_theme_names(root, listed)
    if not theme_names:
        return []
    prefilter = re.compile("|".join(re.escape(name) for name in sorted(theme_names)))
    problems: list[str] = []
    if listed is not None:
        for relative in sorted(listed):
            if not _is_theme_name_scanned(relative):
                continue
            source = (root / relative).read_text(encoding="utf-8", errors="replace")
            problems.extend(theme_name_problems_in_source(relative, source, theme_names, prefilter))
        return problems

    for scan_root in THEME_NAME_SCAN_ROOTS:
        below = root / scan_root.rstrip("/")
        if not below.is_dir():
            continue
        for directory, subdirectories, files in os.walk(below):
            subdirectories[:] = sorted(
                name for name in subdirectories if name not in SKIPPED and name not in ("benches", "examples")
            )
            for name in sorted(files):
                if not name.endswith(".rs"):
                    continue
                path = Path(directory) / name
                relative = path.relative_to(root).as_posix()
                if not _is_theme_name_scanned(relative):
                    continue
                source = path.read_text(encoding="utf-8", errors="replace")
                problems.extend(theme_name_problems_in_source(relative, source, theme_names, prefilter))
    return problems


def check(root: Path, out=sys.stdout, listed=None) -> list[str]:
    """Return problem lines for packages exceeding baseline, baseline hygiene, or runtime theme-name
    leaks (empty passes). When `listed` is given (from `scripts/tree_check_memo.py`), unlisted/stray/
    ignored files are skipped.
    """

    baseline = read_baseline(root)
    counts = count_packages(root, tuple(baseline["excluded"]), listed)
    problems = baseline_hygiene_problems(root, baseline, listed)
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
                listed_places = "\n".join(f"    {item.path}:{item.line}: {item.text}" for item in places[:200])
                more = f"\n    … and {len(places) - 200} more" if len(places) > 200 else ""
                problems.append(
                    f"{package} writes {now} literal {kind}, more than the {recorded[kind]} recorded. Take the "
                    f"new one from the theme, or mark a content line `// {CONTENT_MARKER}`. Every one it "
                    f"holds:\n{listed_places}{more}")
            elif now < recorded[kind]:
                print(f"{package}: {now} literal {kind}, fewer than the {recorded[kind]} recorded; "
                      "`theme_ratchet.py record` lowers the baseline.", file=out)
    for package in sorted(set(baseline["packages"]) - set(counts)):
        print(f"{package} is recorded but is no package any more; `theme_ratchet.py record` drops it.", file=out)
    problems.extend(theme_name_problems(root, listed))
    problems.extend(shipped_theme_manifest_problems(root, listed))
    return problems


def watched(relative: str) -> bool:
    """Whether a change to the file can change what `check` decides: a Rust
    source of a package it counts, a runtime source scanned for shipped theme
    names (including `apps/settings/`), a theme manifest, a Cargo manifest, or
    the baseline."""

    parts = relative.split("/")
    if any(part in SKIPPED for part in parts[:-1]):
        return False
    if _is_theme_name_scanned(relative) or _is_theme_manifest_path(relative):
        return True
    if parts[0] in OUTSIDE:
        return False
    return relative.endswith(".rs") or parts[-1] == "Cargo.toml" or relative == BASELINE.as_posix()


def changed_problems(root: Path, files: Iterable[str], changes: Mapping[str, tuple[bytes | None, bytes | None]],
                     out=None) -> list[str]:
    """Incremental `check` from `changes` (`path -> (base_bytes, now_bytes)`, `None` where absent)
    against a passing base: falls back to full `check` if a manifest/baseline changed or a
    package gained a literal, and inspects changed runtime sources (or all sources when a theme
    manifest changes) for hardcoded shipped theme names.
    """

    listed = frozenset(files)
    if any(PurePosixPath(path).name == "Cargo.toml" or path == BASELINE.as_posix() for path in changes):
        return check(root, out=out or io.StringIO(), listed=listed)
    excluded = tuple(read_baseline(root)["excluded"])
    manifests = sorted((str(PurePosixPath(path).parent) for path in listed
                        if PurePosixPath(path).name == "Cargo.toml"
                        and path.split("/")[0] not in OUTSIDE), key=len, reverse=True)
    risen: dict[tuple[str, str], int] = {}
    for path, (before, after) in changes.items():
        if path.split("/")[0] in OUTSIDE:
            continue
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
    if any(delta > 0 for delta in risen.values()):
        return check(root, out=out or io.StringIO(), listed=listed)

    if any(_is_theme_manifest_path(path) for path in changes):
        return (
            theme_name_problems(root, listed=listed)
            + shipped_theme_manifest_problems(root, listed=listed)
        )
    theme_names = shipped_theme_names(root, listed)
    if not theme_names:
        return []
    prefilter = re.compile("|".join(re.escape(name) for name in sorted(theme_names)))
    name_problems: list[str] = []
    for path, (_before, after) in sorted(changes.items()):
        if after is None or not _is_theme_name_scanned(path):
            continue
        source = after.decode("utf-8", errors="replace")
        name_problems.extend(theme_name_problems_in_source(path, source, theme_names, prefilter))
    return name_problems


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
        print("Theme ratchet check failed:", file=sys.stderr)
        for problem in problems:
            print(f"- {problem}", file=sys.stderr)
        return 1
    print("Theme ratchet passed: no package exceeded its baseline, baseline hygiene holds, "
          "and no runtime engine source names a shipped theme.")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
