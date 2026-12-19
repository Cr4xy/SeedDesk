"""Only root's two keys switch the test clock on, and only its readers read them: the check behind `make tree-check`.

Every SeedDesk build carries a test clock (`crates/seeddesk-core/src/clock/held.rs`, its independent root copy
`root/spawner/held_clock.rs`): with the kernel command line's word `seeddesk.test_clock=allowed` and root's file
`/run/seeddesk-test-clock/clock`, the named limits that decide a login stand still until a test moves them. That is
safe only while nothing else can switch it on. Today's harness clock, which test builds alone carry, is switched on
by an environment variable, and stays test-only.

`make tree-check`, which runs first in every gate, runs this check (`scripts/test_jobs.py check`).
`tests/vm/test_test_clock_check.py` tests it and holds the repository to it.

What it refuses
===============

* The word or the clock's directory (`seeddesk.test_clock`, `seeddesk-test-clock`) in any file but the test clock's
  readers and the harness that writes the file (`KEYS_ALLOWED`), its tests and documentation: a second reader could
  read them less carefully, and a second writer could switch the clock on outside a test guest.
* An environment read (`env::var`, `env::var_os`, `env::vars`, `std::env`, `os.environ`, `os.getenv`) in the test
  clock's readers outside their tests: no key may come from the environment, which anyone who starts a program sets.
* A read of the harness clock's variable (`SEEDDESK_HARNESS_CLOCK`, `HARNESS_CLOCK_VARIABLE`) through `env::var` or
  `env::var_os` in a Rust file, outside its tests, unless an item that encloses it, or the file's own `mod`
  declaration, is gated by `cfg(...)` naming the `harness-clock` feature or `test`: a production program never reads
  it.

What to do instead
==================

Read the test clock through `seeddesk_core::clock::held` (user space) or `held_clock` (the root spawner), and switch it
on in a guest through `tests/vm/vm_acceptance/held_clock.py`.
"""

from __future__ import annotations

import ast
import re
import sys
from typing import Iterable, Mapping

from tree_check_rule import TreeCheckRule, rust_closing_brace

KEYS = ("seeddesk.test_clock", "seeddesk-test-clock")
#: SeedDesk's two readers, which read no environment.
READERS = (
    "crates/seeddesk-core/src/clock/held.rs",
    "root/spawner/held_clock.rs",
)
#: The readers, the console login's line about the clock, and the harness that
#: writes root's file in a guest: the only files that may name the keys.
KEYS_ALLOWED = READERS + (
    "root/package/console/console-login",
    "tests/vm/vm_acceptance/held_clock.py",
    "scripts/test_clock_check.py",
)
TEXT_SUFFIXES = (".rs", ".py", ".sh", ".service", ".socket", ".toml", ".json", ".conf", ".rules", ".c", ".h",
                 ".js", ".ts", ".yaml", ".yml", ".txt", ".desktop", ".in", ".nix", ".cfg", ".ini")
HARNESS_VARIABLE = re.compile(r"\benv::var(?:_os)?\s*\(\s*(?:[\w:]*HARNESS_CLOCK_VARIABLE|\"SEEDDESK_HARNESS_CLOCK\")")
ENVIRONMENT = re.compile(r"\benv::var(?:_os|s|s_os)?\b|\bstd::env\b|\bos\.environ\b|\bos\.getenv\b|\bgetenv\b")
#: The two readers' copies of the vectors every reader runs; they must stay equal.
VECTORS = ("crates/seeddesk-core/src/clock/held_vectors.json", "root/spawner/held_clock_vectors.json")
#: A user-space watchdog named like the root spawner's login waits would be held by `login.*`.
USER_LOGIN_WATCHDOG = re.compile(r"Watchdog::named\(\s*\"login\.", re.S)
#: The harness's keys, imported: only the boot line's writer and the account helper may.
HARNESS_KEY_NAMES = frozenset(("KERNEL_WORD", "CLOCK_DIRECTORY", "CLOCK_FILE", "GUEST_SOURCE"))
HARNESS_KEYS_ALLOWED = ("tests/vm/vm_acceptance/provisioning.py", "tests/vm/vm_acceptance/account_session.py")
_TEST_MODULE = re.compile(r"#\[cfg\(test\)\]\s*(?:#\[[^\]]*\]\s*)*mod\s+\w+\s*\{")
_GATE = re.compile(r"#\[cfg\((?!.*\bnot\()(?:[^\]]*\bfeature\s*=\s*\"harness-clock\"|\s*test\s*\)|any\([^\]]*\btest\b)")
_ITEM = re.compile(r"^(\s*)(?:pub(?:\([^)]*\))?\s+)?(?:unsafe\s+)?(?:fn|mod|impl|struct|enum|trait|const|static)\b")


def _is_test_or_document(path: str) -> bool:
    """Tests and documentation, which may name and read anything they test or explain."""
    name = path.rsplit("/", 1)[-1]
    if path.endswith(".md") or path.startswith("docs/"):
        return True
    if name.startswith("test_") or name.endswith("_tests.rs"):
        return True
    return path.endswith(".rs") and "/tests/" in path


def _test_spans(code: str) -> list[tuple[int, int]]:
    return [(module.start(), rust_closing_brace(code, module.end() - 1)) for module in _TEST_MODULE.finditer(code)]


def _attributes_above(lines: list[str], index: int) -> str:
    """The attribute lines directly above line `index`."""
    attributes = []
    while index > 0 and lines[index - 1].strip().startswith(("#[", "///", "//")):
        index -= 1
        attributes.append(lines[index])
    return "\n".join(attributes)


def _gated(lines: list[str], index: int) -> bool:
    """Whether an item that encloses line `index` carries a harness-clock or test gate."""
    indentation = len(lines[index]) - len(lines[index].lstrip())
    for above in range(index - 1, -1, -1):
        match = _ITEM.match(lines[above])
        if match is None or len(match.group(1)) >= indentation:
            continue
        indentation = len(match.group(1))
        if _GATE.search(_attributes_above(lines, above)):
            return True
        if indentation == 0:
            break
    return False


_DECLARATION = re.compile(r"^\s*(?:pub(?:\([^)]*\))?\s+)?mod\s+(\w+)\s*;")
_PATH = re.compile(r'#\[path\s*=\s*"(?:[^"]*/)?([\w-]+)\.rs"\]')


def _crate(path: str) -> str:
    return path.split("/src/", 1)[0] if "/src/" in path else path.rsplit("/", 1)[0]


def settle(contents: Mapping[str, bytes]) -> dict:
    """What `findings` needs of the other files: every module a Rust crate declares under a harness-clock or test
    gate, as (crate, module name)."""
    gated = set()
    for path, content in contents.items():
        if not path.endswith(".rs") or b"mod " not in content:
            continue
        lines = content.decode("utf-8", "replace").splitlines()
        for index, line in enumerate(lines):
            declaration = _DECLARATION.match(line)
            if not declaration:
                continue
            attributes = _attributes_above(lines, index)
            if _GATE.search(attributes):
                # A `#[path]` names the file the module is read from.
                named = _PATH.search(attributes)
                gated.add((_crate(path), named.group(1) if named else declaration.group(1)))
    return {"gated_modules": frozenset(gated), "vectors": contents.get(VECTORS[0])}


def scanned(paths: Iterable[str]) -> list[str]:
    """The source and configuration files the rules read: tests and documentation may name anything."""
    return [path for path in paths if not _is_test_or_document(path)
            and (path.endswith(TEXT_SUFFIXES) or "." not in path.rsplit("/", 1)[-1])]


def findings(path: str, content: bytes, gated_modules: frozenset = frozenset(),
             vectors: bytes | None = None) -> list[tuple[str, str]]:
    """Every breach in one file, as (finding, the rule it breaks); `gated_modules` and `vectors` are what
    `settle` read."""
    try:
        source = content.decode("utf-8")
    except UnicodeDecodeError:
        return []
    found = []
    if path == VECTORS[1] and content != vectors:
        found.append((f"{path}: differs from {VECTORS[0]}",
                      "every test clock reader runs the same vectors: keep the two copies equal"))
    if path.endswith(".rs") and not path.startswith("root/"):
        for match in USER_LOGIN_WATCHDOG.finditer(source):
            number = source.count("\n", 0, match.start()) + 1
            found.append((f"{path}:{number}: {source.splitlines()[number - 1].strip()}",
                          "login.* names the root spawner's login waits; a user-space watchdog takes another name"))
    if path.endswith(".py") and path not in KEYS_ALLOWED + HARNESS_KEYS_ALLOWED:
        for number, text in _harness_key_uses(source):
            found.append((f"{path}:{number}: {text}",
                          "only the boot line's writer and the account helper take the test clock's keys"))
    if path not in KEYS_ALLOWED:
        for number, line in enumerate(source.splitlines(), 1):
            if any(key in line for key in KEYS):
                found.append((f"{path}:{number}: {line.strip()}",
                              "only the test clock's readers and its harness name its kernel word or its directory"))
    spans = _test_spans(source) if path.endswith(".rs") else []

    def in_test(offset: int) -> bool:
        return any(start <= offset <= end for start, end in spans)
    if path in READERS:
        for match in ENVIRONMENT.finditer(source):
            if not in_test(match.start()):
                number = source.count("\n", 0, match.start()) + 1
                found.append((f"{path}:{number}: {source.splitlines()[number - 1].strip()}",
                              "the test clock's readers read no environment"))
    if path.endswith(".rs"):
        lines = source.splitlines()
        for match in HARNESS_VARIABLE.finditer(source):
            if in_test(match.start()):
                continue
            index = source.count("\n", 0, match.start())
            module = (_crate(path), path.rsplit("/", 1)[-1].removesuffix(".rs"))
            if _gated(lines, index) or module in gated_modules:
                continue
            found.append((f"{path}:{index + 1}: {lines[index].strip()}",
                          "the harness clock's variable is read only under cfg(feature = \"harness-clock\") or test"))
    return found


def _harness_key_uses(source: str) -> list[tuple[int, str]]:
    """Every import that takes the harness module whole or one of its keys, over any number of lines,
    and every use of a key through the module: (line, what)."""
    try:
        tree = ast.parse(source)
    except (SyntaxError, ValueError) as error:
        # A file the rule cannot read is never passed: its imports are unknown.
        return [(getattr(error, "lineno", None) or 1, f"cannot be read as Python ({error.__class__.__name__})")]
    uses = []
    modules = set()
    for node in ast.walk(tree):
        if isinstance(node, ast.ImportFrom) and (node.module or "").split(".")[-1] == "held_clock":
            for alias in node.names:
                if alias.name in HARNESS_KEY_NAMES or alias.name == "*":
                    uses.append((node.lineno, f"from {node.module} import {alias.name}"))
        elif isinstance(node, ast.ImportFrom):
            for alias in node.names:
                if alias.name == "held_clock":
                    modules.add(alias.asname or alias.name)
        elif isinstance(node, ast.Import):
            for alias in node.names:
                if alias.name.split(".")[-1] == "held_clock":
                    modules.add(alias.asname or alias.name)
    for node in ast.walk(tree):
        if (isinstance(node, ast.Attribute) and node.attr in HARNESS_KEY_NAMES
                and ast.unparse(node.value) in modules):
            uses.append((node.lineno, ast.unparse(node)))
    return sorted(uses)


_DRIVER = TreeCheckRule(
    scanned, findings=findings, settle=settle, parallel=True, follow_symlinks=False, namespace=globals(),
)
tree_findings, working_tree_findings = _DRIVER.tree_entry_points()

if __name__ == "__main__":
    sys.exit(_DRIVER.cli())
