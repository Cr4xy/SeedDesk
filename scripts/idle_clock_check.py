"""No VM case can meet the desktop's own idle clock: a `make tree-check` rule.

The desktop blanks its display, turns it off, suspends and locks the session after deadlines of idle time
(`PowerPreferences` in crates/seeddesk-desktop/src/desktop/power.rs, `lock_after_seconds` in
crates/seeddesk-desktop/src/desktop/state.rs); a guest not known to be on mains blanks after 300 seconds, and
blanking locks. vm-desktop-removable-media (item 45) waited five quiet minutes, the session locked itself, and the
next pick was refused by the lock screen: whether a case met that clock was decided by how long its waits took.
Every VM session launch therefore sets each of those deadlines to zero (never) in the account's desktop store
(`vm_acceptance.account_launch.launch_in_parallel`). `make tree-check`, which runs first in every gate, the Flake
Gate and the flake hunt, runs this check (`scripts/test_jobs.py check`); `tests/vm/test_idle_clock_check.py` tests it
and holds the repository to it.

What it refuses
===============

* `tests/vm/vm_acceptance/account_launch.py` when its `IDLE_POWER` leaves out a `*_seconds` field the product's
  `PowerPreferences` declares, or its launch preparation does not set `lock_after_seconds` to zero while the
  product's state declares it: a deadline the product adds is turned off by every launch, or tree-check says so;
* `account_launch.py` when its `REQUIRED_GENERATION`, the generation a launch writes where the store has none,
  leaves out a field the product's `PersistentState` requires (no serde default): the desktop refuses such a store
  and the session does not start;
* in the harness's own Python (files under `tests/` and `tools/` that are not `test_*.py` unit tests, which hand
  such values to scratch stores), a dict literal that sets one of those deadlines to a number other than zero: a
  case that turns the idle clock on. No VM case tests the idle deadlines; one that does would declare it here first.

There is no list of allowed sites and no exemption marker.

What it cannot see
==================

A deadline set through a variable or computed key, or written by a program a test hands the guest as text. It reads
the product's two declarations by their Rust text: a field renamed away from `_seconds` is not seen.
"""

from __future__ import annotations

import ast
import re
import tokenize
from typing import Iterable, Mapping

from tree_check_rule import TreeCheckRule

POWER = "crates/seeddesk-desktop/src/desktop/power.rs"
STATE = "crates/seeddesk-desktop/src/desktop/state.rs"
LAUNCH = "tests/vm/vm_acceptance/account_launch.py"
LOCK = "lock_after_seconds"
RULE = ("no VM case can meet the desktop's idle clock: every launch turns each automatic blank, off, suspend and "
        "lock deadline off (vm_acceptance.account_launch), and harness code never turns one on "
        "(scripts/idle_clock_check.py)")
_STRUCT = re.compile(r"struct\s+PowerPreferences\s*\{(?P<body>.*?)\n\}", re.S)
_FIELD = re.compile(r"\bpub(?:\([^)]*\))?\s+(\w+_seconds)\s*:")
_PERSISTENT = re.compile(r"struct\s+PersistentState\s*\{(?P<body>.*?)\n\}", re.S)
_ANY_FIELD = re.compile(r"^\s*pub(?:\([^)]*\))?\s+(\w+)\s*:", re.M)


_SERDE = re.compile(r"#\[serde\((?P<arguments>.*?)\)\]", re.S)


def _serde_arguments(attributes: str) -> set[str]:
    """The names of the serde arguments in a field's attributes: `default`, `default = "f"`, `flatten`, ...

    Arguments are split at commas outside quoted strings, so a value such as `skip_serializing_if =
    "X::is_default"` names `skip_serializing_if`, never `default`."""
    names = set()
    for match in _SERDE.finditer(attributes):
        argument, quoted = "", False
        for character in match.group("arguments") + ",":
            if character == '"':
                quoted = not quoted
            if character == "," and not quoted:
                if argument.strip():
                    names.add(argument.split("=", 1)[0].strip())
                argument = ""
            else:
                argument += character
    return names


def _required(body: str) -> frozenset[str]:
    """The fields of a Rust struct body with no serde default (and not flattened): what a stored value must hold."""
    required, attributes = set(), ""
    for line in body.split("\n"):
        stripped = line.strip()
        if stripped.startswith("///") or not stripped:
            continue
        field = _ANY_FIELD.match(line)
        if field is None:
            attributes += " " + stripped
            continue
        if not {"default", "flatten"} & _serde_arguments(attributes):
            required.add(field.group(1))
        attributes = ""
    return frozenset(required)


def scanned(paths: Iterable[str]) -> list[str]:
    """The product's two declarations and the Python of the test trees and tools, apart from vendored sources."""
    return [path for path in paths
            if path in (POWER, STATE)
            or (path.endswith(".py") and path.startswith(("tests/", "tools/"))
                and "/third-party/" not in path and not path.startswith("third-party/"))]


def settle(contents: Mapping[str, bytes]) -> dict:
    """The idle deadlines the product declares: PowerPreferences' `*_seconds` fields, and whether the session lock is
    one (`lock_after_seconds`)."""
    power = contents.get(POWER, b"").decode("utf-8", "replace")
    match = _STRUCT.search(power)
    fields = frozenset(_FIELD.findall(match.group("body"))) if match else frozenset()
    state = contents.get(STATE, b"").decode("utf-8", "replace")
    persistent = _PERSISTENT.search(state)
    return {"power": fields, "lock": re.search(rf"\b{LOCK}\s*:", state) is not None,
            "required": _required(persistent.group("body")) if persistent else frozenset()}


def _launch_findings(tree: ast.Module, power: frozenset[str], lock: bool,
                     required: frozenset[str]) -> list[tuple[int, str]]:
    declared, line, seeded, seed_line = None, 1, None, 1
    for node in tree.body:
        names = {target.id for target in getattr(node, "targets", ()) if isinstance(target, ast.Name)}
        if isinstance(node, ast.Assign) and "IDLE_POWER" in names:
            line = node.lineno
            if isinstance(node.value, ast.Tuple):
                declared = {element.value for element in node.value.elts
                            if isinstance(element, ast.Constant) and isinstance(element.value, str)}
        if isinstance(node, ast.Assign) and "REQUIRED_GENERATION" in names and isinstance(node.value, ast.Dict):
            seed_line = node.lineno
            seeded = {key.value for key in node.value.keys if isinstance(key, ast.Constant)}
    found = []
    refused = "so a launch on a removed store writes a generation the desktop refuses"
    if seeded is None:
        found.append((1, f"declares no REQUIRED_GENERATION, {refused}"))
    else:
        for field in sorted(required - seeded):
            found.append((seed_line, f"leaves the product's required {field} out of REQUIRED_GENERATION, {refused}"))
    if not power:
        found.append((1, f"cannot be checked: the product's PowerPreferences in {POWER} declares no *_seconds field"))
    if declared is None:
        found.append((1, "declares no IDLE_POWER, so no launch turns the power deadlines off"))
    else:
        for field in sorted(power - declared):
            found.append((line, f"leaves the product's {field} out of IDLE_POWER, so launches keep that deadline"))
    if lock and not any(isinstance(node, ast.Constant) and isinstance(node.value, str)
                        and f"g['{LOCK}']=0" in node.value for node in ast.walk(tree)):
        found.append((1, f"has no launch preparation setting {LOCK} to zero, so launches keep the session lock"))
    return found


def _turned_on(tree: ast.Module, keys: frozenset[str]) -> list[tuple[int, str]]:
    found = []
    for node in ast.walk(tree):
        if not isinstance(node, ast.Dict):
            continue
        for key, value in zip(node.keys, node.values):
            if (isinstance(key, ast.Constant) and key.value in keys and isinstance(value, ast.Constant)
                    and type(value.value) in (int, float) and value.value != 0):
                found.append((key.lineno, f"turns the desktop's idle clock on ({key.value}: {value.value})"))
    return found


def findings(path: str, content: bytes, power: frozenset[str] = frozenset(),
             lock: bool = True, required: frozenset[str] = frozenset()) -> list[tuple[str, str]]:
    """Every refused site in one file, as (finding, the rule it breaks); `power` and `lock` are what `settle` read."""
    if path in (POWER, STATE):
        return []
    launch = path == LAUNCH
    name = path.rsplit("/", 1)[-1]
    if not launch and (name.startswith("test_") or b"_seconds" not in content):
        return []
    try:
        tree = ast.parse(content.decode("utf-8"))
    except (UnicodeDecodeError, SyntaxError, ValueError, tokenize.TokenError) as error:
        return [(f"{path}: cannot be read ({error})", "its idle deadlines cannot be checked")]
    found = _turned_on(tree, frozenset(power) | {LOCK})
    if launch:
        found += _launch_findings(tree, frozenset(power), lock, frozenset(required))
    return [(f"{path}:{line}: {what}", RULE) for line, what in sorted(set(found))]


_DRIVER = TreeCheckRule(scanned, findings=findings, settle=settle, namespace=globals())
tree_findings, working_tree_findings = _DRIVER.tree_entry_points()
