"""Every path the broker makes beside the desktop store is named by both purges: a `make tree-check` rule.

In account mode the desktop store is `<NSS home>/.local/share/seeddesk/runtime/data/state/desktop.json`, and the
broker keeps more beside it: installed repository apps, the clipboard history (earlier copies, with their text and
data) and the clipboard transfer spool. Two removal lists decide what a full removal deletes there: the account
controller's `uninstall --purge` list (`src/bin/seeddeskctl/uninstall/account.rs`) and the per-user `FOOTPRINT`
(`scripts/user_footprint.py`). Both keep `data/state` only while it is empty. The clipboard history was added
without a row in either, so it survived both purges, and neither report named it. `make tree-check`, which runs
first in every gate, the Flake Gate and the flake hunt, runs this check (`scripts/test_jobs.py check`);
`tests/vm/test_desktop_neighbour_check.py` tests it and holds the repository to it.

The same purge removes the Mutator's added accounts of every account provider only when `FOOTPRINT` names their
store, so this check also holds `FOOTPRINT` to the Mutator's provider list (`AccountProvider` in
`crates/seeddesk-mutator-backend/src/accounts.rs`).

What it refuses
===============

In the broker's Rust (`src/`), a path made from the desktop store's own path as a neighbour of it,
`desktop_store.path.parent()…join(NAME)` or `desktop_store….with_file_name(NAME)`, when:

* `FOOTPRINT` has no `account` row whose pattern is `data/state/NAME`, so the per-user report never names it; or
* the account controller's `--purge` list does not name `"data/state/NAME"`, so `uninstall --purge` keeps it;
* or NAME is neither a string literal, a `src/locations.conf` name nor a `const` of the same file set to one of
  those, so which path it makes cannot be read.

In `FOOTPRINT`'s file, an `AccountProvider` variant whose lower-case name has no `PROVIDER_HOMES` row (its directory,
override variable and default) or no provider `Entry` for that root's `seeddesk-accounts` store, so the per-user
report never names that provider's added accounts and `--provider-accounts` keeps them. It also refuses when the
`AccountProvider` enum cannot be found or `PROVIDER_HOMES` is not a literal table, so the comparison cannot be made.

What to do instead
==================

Add the path to both lists, with what it holds and who writes it.

For a new account provider, add its `PROVIDER_HOMES` row and its provider `Entry` for `seeddesk-accounts`, with what
the profiles hold. If the provider list moved, point `ACCOUNTS` at its new file.

What it cannot see
==================

It reads the Rust by its text: a neighbour made from a copy of the store's path held under another name, or from
the store directory read from the environment again, passes. It reads `FOOTPRINT` rows whose pattern is a literal
or `locations.resolve` of a `locations.conf` name, and the account list by its string literals.
"""

from __future__ import annotations

import ast
import re
from typing import Iterable, Mapping

from tree_check_rule import TreeCheckRule

FOOTPRINT = "scripts/user_footprint.py"
ACCOUNT = "src/bin/seeddeskctl/uninstall/account.rs"
LOCATIONS = "src/locations.conf"
ACCOUNTS = "crates/seeddesk-mutator-backend/src/accounts.rs"
STATE = "data/state/"
RULE = ("every path the broker makes beside the desktop store must be named by both purges: an `account` row "
        "`data/state/NAME` in FOOTPRINT (scripts/user_footprint.py) and `\"data/state/NAME\"` in the account "
        "controller's --purge list (src/bin/seeddeskctl/uninstall/account.rs); otherwise a full removal leaves it "
        "behind and no report names it")
PROVIDER_RULE = ("every Mutator account provider (AccountProvider in crates/seeddesk-mutator-backend/src/accounts.rs) "
                 "must have a PROVIDER_HOMES row and a provider Entry for its `seeddesk-accounts` store in FOOTPRINT "
                 "(scripts/user_footprint.py); otherwise the per-user purge never names or removes its added accounts")
_ENUM = re.compile(r"\bpub\s+enum\s+AccountProvider\s*\{(?P<body>[^{}]*)\}")

# A call's arguments, allowing one level of nested parentheses.
_ARGUMENTS = r"\((?:[^()]|\([^()]*\))*\)"
_STORE = r"\bdesktop_store(?:\s*\.\s*path)?"
_PARENT = re.compile(
    _STORE + r"\s*\.\s*parent\s*\(\s*\)"
    r"(?:\s*(?:\?|\.\s*(?:expect|context|with_context|unwrap|ok_or|ok_or_else)\s*" + _ARGUMENTS + r"))*"
    r"\s*\.\s*join\s*\(\s*(?P<argument>(?:[^()]|\([^()]*\))*?)\s*\)")
_SIBLING = re.compile(_STORE + r"\s*\.\s*with_file_name\s*\(\s*(?P<argument>(?:[^()]|\([^()]*\))*?)\s*\)")
_LITERAL = re.compile(r'^"((?:[^"\\]|\\.)*)"$')
_PATH = re.compile(r"^(?:(?:crate|self|super|seeddesk|[a-z_][a-z0-9_]*)\s*::\s*)*(?P<name>[A-Z][A-Z0-9_]*)$")
_STRINGS = re.compile(r'"((?:[^"\\]|\\.)*)"')


def scanned(paths: Iterable[str]) -> list[str]:
    """The two removal lists, the locations table, the Mutator's provider list and the broker's Rust."""
    return [path for path in paths
            if path in (FOOTPRINT, LOCATIONS, ACCOUNTS) or (path.startswith("src/") and path.endswith(".rs"))]


def _locations(text: str) -> dict[str, str]:
    table = {}
    for line in text.splitlines():
        line = line.strip()
        if line and not line.startswith("#") and "=" in line:
            name, value = line.split("=", 1)
            table[name] = value
    return table


def _pattern(node: ast.expr, table: Mapping[str, str]) -> str | None:
    """A FOOTPRINT pattern as it is written: a literal, `locations.resolve("NAME")`, or a sum of those."""
    if isinstance(node, ast.Constant) and isinstance(node.value, str):
        return node.value
    if isinstance(node, ast.BinOp) and isinstance(node.op, ast.Add):
        left, right = _pattern(node.left, table), _pattern(node.right, table)
        return None if left is None or right is None else left + right
    if (isinstance(node, ast.Call) and isinstance(node.func, ast.Attribute) and node.func.attr == "resolve"
            and isinstance(node.func.value, ast.Name) and node.func.value.id == "locations"
            and len(node.args) == 1 and isinstance(node.args[0], ast.Constant)):
        return table.get(node.args[0].value)
    return None


def _footprint(text: str, table: Mapping[str, str]) -> frozenset[str]:
    try:
        tree = ast.parse(text)
    except SyntaxError:
        return frozenset()
    patterns = set()
    for statement in tree.body:
        if not (isinstance(statement, ast.Assign) and any(
                isinstance(target, ast.Name) and target.id == "FOOTPRINT" for target in statement.targets)):
            continue
        for node in ast.walk(statement.value):
            if (isinstance(node, ast.Call) and isinstance(node.func, ast.Name) and node.func.id == "Entry"
                    and len(node.args) >= 2 and isinstance(node.args[0], ast.Constant)
                    and node.args[0].value == "account"):
                pattern = _pattern(node.args[1], table)
                if pattern is not None:
                    patterns.add(pattern)
    return frozenset(patterns)


def _provider_homes(text: str) -> frozenset[str] | None:
    """The keys of FOOTPRINT's file's `PROVIDER_HOMES`, or None when it is not a literal table of rows."""
    try:
        tree = ast.parse(text)
    except SyntaxError:
        return None
    for statement in tree.body:
        if isinstance(statement, ast.Assign) and any(
                isinstance(target, ast.Name) and target.id == "PROVIDER_HOMES" for target in statement.targets):
            try:
                rows = ast.literal_eval(statement.value)
                return frozenset(key for key, _variable, _default in rows if isinstance(key, str))
            except (ValueError, TypeError, SyntaxError):
                return None
    return None


def _provider_rows(text: str) -> frozenset[tuple[str, str]]:
    """Every FOOTPRINT `Entry` marked `provider=True`, as (root, pattern)."""
    try:
        tree = ast.parse(text)
    except SyntaxError:
        return frozenset()
    rows = set()
    for statement in tree.body:
        if not (isinstance(statement, ast.Assign) and any(
                isinstance(target, ast.Name) and target.id == "FOOTPRINT" for target in statement.targets)):
            continue
        for node in ast.walk(statement.value):
            if (isinstance(node, ast.Call) and isinstance(node.func, ast.Name) and node.func.id == "Entry"
                    and len(node.args) >= 2 and all(isinstance(argument, ast.Constant) for argument in node.args[:2])
                    and any(keyword.arg == "provider" and isinstance(keyword.value, ast.Constant)
                            and keyword.value.value is True for keyword in node.keywords)):
                rows.add((node.args[0].value, node.args[1].value))
    return frozenset(rows)


def _account_providers(text: str) -> tuple[str, ...] | None:
    """The variants of `pub enum AccountProvider`, or None when the file or the enum is missing."""
    source = re.sub(r"/\*.*?\*/", "", text, flags=re.S)
    source = re.sub(r"//[^\n]*", "", source)
    enum = _ENUM.search(source)
    if enum is None:
        return None
    body = re.sub(r"#\[[^\]]*\]", "", enum.group("body"))
    return tuple(variant.strip() for variant in body.split(",") if variant.strip())


def settle(contents: Mapping[str, bytes]) -> dict:
    """What the Rust is judged against: the locations table, FOOTPRINT's account patterns and the account
    controller's string literals; and what FOOTPRINT is judged against: its provider table and rows, and the
    Mutator's account providers."""
    table = _locations(contents.get(LOCATIONS, b"").decode("utf-8", "replace"))
    footprint = contents.get(FOOTPRINT, b"").decode("utf-8", "replace")
    accounts = contents.get(ACCOUNTS)
    return {"locations": table,
            "footprint": _footprint(footprint, table),
            "purged": frozenset(_STRINGS.findall(contents.get(ACCOUNT, b"").decode("utf-8", "replace"))),
            "provider_homes": _provider_homes(footprint),
            "provider_rows": _provider_rows(footprint),
            "providers": None if accounts is None else _account_providers(accounts.decode("utf-8", "replace"))}


def _name(argument: str, source: str, table: Mapping[str, str], seen: frozenset[str] = frozenset()) -> str | None:
    """The file name a `join`/`with_file_name` argument makes, or None when its text does not say."""
    argument = re.sub(r"^&\s*", "", argument.strip())
    literal = _LITERAL.match(argument)
    if literal:
        return literal.group(1)
    path = _PATH.match(argument)
    if path is None:
        return None
    name = path.group("name")
    if name in table:
        return table[name]
    if name in seen:
        return None
    constant = re.search(rf"\bconst\s+{name}\s*:\s*&(?:'static\s+)?str\s*=\s*(?P<value>[^;]+);", source)
    return None if constant is None else _name(constant.group("value"), source, table, seen | {name})


_UNSETTLED = object()


def _provider_findings(provider_homes: frozenset[str] | None, provider_rows: frozenset[tuple[str, str]],
                       providers: tuple[str, ...] | None) -> list[tuple[str, str]]:
    """Every account provider FOOTPRINT leaves out, as (finding, rule)."""
    if providers is None:
        return [(f"{FOOTPRINT}: the account provider list moved: no `pub enum AccountProvider` in {ACCOUNTS}; "
                 "point this check at it", PROVIDER_RULE)]
    if provider_homes is None:
        return [(f"{FOOTPRINT}: PROVIDER_HOMES cannot be read as a literal table of (provider, variable, default) "
                 "rows", PROVIDER_RULE)]
    found = []
    for variant in providers:
        name = variant.lower()
        missing = []
        if name not in provider_homes:
            missing.append(f"no PROVIDER_HOMES row `{name}`")
        if (name, "seeddesk-accounts") not in provider_rows:
            missing.append(f"no provider Entry(\"{name}\", \"seeddesk-accounts\", …)")
        if missing:
            found.append((f"{FOOTPRINT}: the account provider {variant} has " + " and ".join(missing),
                          PROVIDER_RULE))
    return found


def findings(path: str, content: bytes, locations: Mapping[str, str] | None = None,
             footprint: frozenset[str] = frozenset(), purged: frozenset[str] = frozenset(),
             provider_homes=_UNSETTLED, provider_rows: frozenset[tuple[str, str]] = frozenset(),
             providers=_UNSETTLED) -> list[tuple[str, str]]:
    """Every neighbour of the desktop store a file makes that a purge would leave, and in FOOTPRINT's file every
    account provider it leaves out, as (finding, rule)."""
    if path == FOOTPRINT:
        if provider_homes is _UNSETTLED or providers is _UNSETTLED:
            return []
        return _provider_findings(provider_homes, provider_rows, providers)
    if not path.endswith(".rs") or b"desktop_store" not in content:
        return []
    source = content.decode("utf-8", "replace")
    table = locations or {}
    found = []
    for match in sorted((*_PARENT.finditer(source), *_SIBLING.finditer(source)), key=lambda match: match.start()):
        line = source.count("\n", 0, match.start()) + 1
        name = _name(match.group("argument"), source, table)
        if name is None:
            found.append((f"{path}:{line}: makes a path beside the desktop store whose name "
                          f"`{match.group('argument')}` cannot be read; use a string literal or a locations.conf name",
                          RULE))
            continue
        missing = []
        if STATE + name not in footprint:
            missing.append(f"FOOTPRINT has no account row `{STATE + name}`")
        if STATE + name not in purged:
            missing.append(f"the account --purge list does not name \"{STATE + name}\"")
        if missing:
            found.append((f"{path}:{line}: makes `{name}` beside the desktop store, but " + " and ".join(missing),
                          RULE))
    return found


_DRIVER = TreeCheckRule(scanned, findings=findings, settle=settle, namespace=globals())
tree_findings, working_tree_findings = _DRIVER.tree_entry_points()
