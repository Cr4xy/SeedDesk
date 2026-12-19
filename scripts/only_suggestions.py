"""Explain an empty ONLY selection without changing what a test runner selects."""

from __future__ import annotations

import re


LIMIT = 10


def edit_distance(left: str, right: str) -> int:
    previous = list(range(len(right) + 1))
    for row, character in enumerate(left, 1):
        current = [row]
        for column, other in enumerate(right, 1):
            current.append(min(current[-1] + 1, previous[column] + 1,
                               previous[column - 1] + (character != other)))
        previous = current
    return previous[-1]


def closest_distance(entry: str, name: str, separator: str) -> int:
    """Compare full paths, prefixes, and terminal names so a mistyped short name does not pay for
    missing module prefixes and a mistyped class still finds tests below it.
    """
    parts = name.split(separator)
    prefixes = [separator.join(parts[:end]) for end in range(1, len(parts) + 1)]
    terminal = entry.rsplit(separator, 1)[-1]
    return min(min(edit_distance(entry, prefix) for prefix in prefixes),
               min(edit_distance(terminal, part) for part in parts))


def hints(names: list[str], only: list[str], separator: str) -> str:
    """Bounded, deterministic full-path hints: prefer literal containment (handles wrong module
    paths or class names like StatusTests matching 'status' tests), else edit distance. Hints only,
    never a substring or fuzzy selection mode.
    """
    available = sorted(set(names))
    lines = [f"ONLY entries must be full test paths or path prefixes (using {separator!r})."]
    if not available:
        lines.append("This job's selection contains no tests to suggest; check its modules or test list.")
        return "\n".join(lines)
    lines.append("Did you mean one of these full paths from this job's selection? Copy a path into ONLY.")
    for entry in dict.fromkeys(only):
        matches = [name for name in available if entry in name]
        description = f"full paths containing {entry!r}"
        terminal = entry.rsplit(separator, 1)[-1]
        if not matches and terminal != entry:
            matches = [name for name in available if terminal in name]
            description = f"full paths containing the terminal name {terminal!r}"
        if not matches:
            words = [word.lower() for word in re.findall(r"[A-Z]?[a-z]+|[A-Z]+(?![a-z])|\d+", terminal)
                     if word.lower() not in {"test", "tests"}]
            if words:
                matches = [name for name in available if all(word in name.lower() for word in words)]
                description = f"full paths containing words from {terminal!r}"
        if not matches:
            matches = sorted(available, key=lambda name: (closest_distance(entry, name, separator), name))
            description = "closest full paths by edit distance"
        shown = matches[:LIMIT]
        lines.append(f"  ONLY={entry}: {description} (showing {len(shown)} of {len(matches)}):")
        lines.extend(f"    {name}" for name in shown)
    return "\n".join(lines)
