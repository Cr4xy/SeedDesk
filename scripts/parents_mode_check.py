"""A mode given with `parents=True` reaches the parents too: a `make tree-check` rule.

`Path.mkdir(mode=0o700, parents=True)` and `os.makedirs(path, mode=0o700)`
give that mode only to the last directory. Every parent they make takes the
file mask of whoever started the program instead: 0755 under a gate job's
022, 0775 under a shell's usual 002. The Rust test runtime made each test's
`<home>/.local/share` so, and under 002 the parent `.local` was
group-writable; the Mutator's account runtime refuses such a home, and
`guardian::tests::conditional_retirement_fences_new_work_and_releases_a_failed_host`
failed in every run started from a shell with that mask while every gate job
passed it. A directory meant to be private, made this way, is private only
for some callers. `make tree-check`, which runs first in every gate, the Flake
Gate and the flake hunt, runs this check (`scripts/test_jobs.py check`);
`tests/vm/test_parents_mode_check.py` tests it and holds the repository to it.

What it refuses
===============

In every Python file (`scanned` says which), a `mkdir` call (not `os.mkdir`)
with `parents` set and a `mode`, and an `os.makedirs` (or `makedirs`) call with
a `mode`, unless a comment carrying `parents mode: <reason>` (a reason is
required) stands on the call's first line or in the comment lines directly
above it. Files that held such calls when the rule began are listed in
`LISTED` with how many each holds: a listed file may have fewer, and then the
check asks for its count to be lowered (or the entry removed), so the list
only shrinks; it may never have more, and a file not listed may have none.

In test code (`_test_code`: `tests/`, the scenario and fresh-install test
tools, and the tests' own machinery `TEST_MACHINERY`) every such call is
refused outright: no count, no mark. A file outside `tests/` and `tools/` (all
of `src/`, `crates/`, `root/` and `apps/`, test fixtures included) changes
only with an install and keeps the falling per-file count of product code. There
it also reads shell files, command lists such as `["mkdir", "-p", "-m", …]`,
`install -d -m` beside `mkdir -p -m`, and the programs a test sends as text
(string constants and f-strings, read as Python or shell, however deeply
carried). Text that builds a guest image (`image_functions`: the `-> str`
functions the image's cache key function `cache_identity` reaches, not the
host-side code on the way) is not read: it runs inside the
guest under the image's own mask, the same in every run, so a mode that misses
a parent there fails every time or never and is no chance; and changing it
rebuilds every machine's provisioned image. Every copy of the tests' helper in
a program that runs alone is held to its text (`COPIES`).

What to do instead
==================

In test code: `private_directories.private_directory(path, mode)`, its shell
form `private_directory_command(...)` or, for a program sent as text,
`private_directory_program()`.

Make each directory that has to be private yourself and give it its mode
explicitly (`mkdir()` then `chmod(mode)`), or leave `mode` out where the
parents' mask is what you mean. Where a parent always exists already, say so
with the mark.

What it cannot see
==================

It reads calls by name: `parents` or `mode` passed through `**arguments` or
by position (`x.mkdir(0o700, flag)` with the parents flag in a variable), or a
`mkdir` reached under another name, passes. It reads Python, shell and the text
they carry, never Rust: Rust tests' fixtures are listed for the person and
change with an install. In a guest recipe a `-> str` function that the image's
cache key reaches through the recipe's own methods is taken for image text even
if the host runs it. It cannot check the reason given.
"""

from __future__ import annotations

import ast
import os
from pathlib import Path
import re
import shlex
import sys
import textwrap
import tokenize
from typing import Iterable, Mapping

if os.fspath(Path(__file__).resolve().parent) not in sys.path:
    sys.path.insert(0, os.fspath(Path(__file__).resolve().parent))
from counted_wait_check import _comments, _exempt  # noqa: E402
from tree_check_rule import TreeCheckRule, call_name as _name, shrinking_list_deficit  # noqa: E402

MARKER = "parents mode:"
RULE = ("a mode given with parents=True reaches only the last directory: every parent it makes takes the caller's "
        "file mask (group-writable under a shell's 002), so make each directory that must be private yourself and "
        "chmod it, leave the mode out, or say why the parents already exist with "
        f"`# {MARKER} <reason>` on the call's first line or the comment lines directly above it "
        "(scripts/parents_mode_check.py)")
#: This rule and its tests, whose text names the refused calls. The tests' presence says a tree is the repository,
#: so a listed copy absent from it has left (`copy_findings`).
TESTS = "tests/vm/test_parents_mode_check.py"
OWN_FILES = ("scripts/parents_mode_check.py", TESTS)
TEST_RULE = ("test code gives a mode only to directories it makes level by level: a test whose parents take the file "
             "mask of whoever started it passes in a gate job and fails from a terminal; use "
             "private_directories.private_directory(path, mode), private_directory_command(...) in shell sent as text, "
             "or begin a program sent as text with private_directory_program() (scripts/parents_mode_check.py)")
#: The tests' own machinery outside `tests/`: code that runs only when tests run.
TEST_MACHINERY = ("scripts/rust_test_runtime.py", "scripts/checkpoint_unittest.py", "scripts/private_directories.py")
#: The test tools: they exist only to run tests in guests.
TEST_TOOLS = ("tools/fresh-install/",)
SHELL_SUFFIXES = (".sh", ".bash", ".mk")
#: The tests' helper, and every test file that carries a word-for-word copy of it because it runs where `scripts/` is
#: not installed: a program that runs alone in a guest, a sandbox or beside a headless session.
HELPER = "scripts/private_directories.py"
COPIES = ("tests/vm/fake_mcp.py", "tests/vm/fake_provider_timing.py")
COPY_RULE = ("every copy of private_directories.private_directory holds its text word for word, so the copies cannot "
             "drift apart: copy scripts/private_directories.py's function again (scripts/parents_mode_check.py COPIES)")
# Every such call when the rule began, by file. Lower a count when a call no longer gives the parents a mode it does
# not reach, and remove the entry when none is left; never raise one or add a file.
LISTED: dict[str, int] = {
    "root/package/ddc/access.py": 1,
    "root/scripts/dependency_security.py": 1,
    "root/tests/test_host_root_helper_build.py": 1,
    "root/tests/test_root_setup.py": 1,
    "scripts/benchmark-release-builds.py": 1,
    "scripts/cargo_cache_view.py": 2,
    "scripts/compiler_cache.py": 1,
    "scripts/dependency_security.py": 1,
    "scripts/dependency_updates.py": 1,
    "scripts/feature_coverage.py": 1,
    "scripts/incremental_guard.py": 1,
    "scripts/install_report.py": 1,
    "scripts/release-builds.py": 1,
    "scripts/release_signatures.py": 1,
    "scripts/test_job_runner.py": 1,
    "scripts/third_party_notices.py": 1,
    "src/compositor/headless/printing_services.py": 1,
}


def _test_code(path: str) -> bool:
    """Whether `path` is test code: `tests/`, the test tools and the tests' own machinery in `scripts/` (there
    `test_jobs.py`, `test_job_runner.py` and the like are the gate's programs, product code). A test file or fixture
    under `src/`, `crates/`, `root/` or `apps/` changes only with an install and keeps its listed count until then."""
    return path.startswith("tests/") or path.startswith(TEST_TOOLS) or path in TEST_MACHINERY


def _shell(path: str) -> bool:
    return path.endswith(SHELL_SUFFIXES) or path.rsplit("/", 1)[-1] == "Makefile"


def scanned(paths: Iterable[str]) -> list[str]:
    """Every Python file but this rule's own, and test code's shell files; the rule's tests are read for the copies
    check alone (`copy_findings`)."""
    return [path for path in paths if path.endswith(".py") and path not in OWN_FILES
            or _shell(path) and _test_code(path) or path == TESTS]


def _refused(call: ast.Call) -> bool:
    """Whether `call` gives a mode to directories it makes with their parents."""
    keywords = {item.arg: item.value for item in call.keywords if item.arg is not None}
    name = _name(call.func)
    if name == "makedirs":
        return "mode" in keywords or len(call.args) > 1
    if name != "mkdir" or (isinstance(call.func, ast.Attribute) and isinstance(call.func.value, ast.Name)
                           and call.func.value.id == "os"):
        return False
    parents = keywords.get("parents", call.args[1] if len(call.args) > 1 else None)
    if parents is None or isinstance(parents, ast.Constant) and not parents.value:
        return False
    return "mode" in keywords or bool(call.args)


def sites(source: str) -> list[int]:
    """The first lines of the unmarked calls of `source` that give their parents a mode they do not reach."""
    tree = ast.parse(source)
    marked, preamble = _comments(source, MARKER)
    return sorted(node.lineno for node in ast.walk(tree)
                  if isinstance(node, ast.Call) and _refused(node) and not _exempt(node.lineno, marked, preamble))


def findings(path: str, content: bytes) -> list[tuple[str, str]]:
    """Every refused call of one file, as (finding, the rule it breaks): in test code every call (`test_findings`);
    elsewhere the calls beyond the file's listed count, as when the rule began."""
    if path in OWN_FILES:
        return []
    if _test_code(path):
        return test_findings(path, content)
    allowed = LISTED.get(path, 0)
    if b"mkdir" not in content and b"makedirs" not in content and not allowed:
        return []
    try:
        found = sites(content.decode("utf-8"))
    except (UnicodeDecodeError, SyntaxError, ValueError, tokenize.TokenError) as error:
        return [(f"{path}: cannot be read ({error})", "its directory modes cannot be checked")]
    if len(found) > allowed:
        return [(f"{path}:{line}: gives its parents a mode they do not take", RULE) for line in found]
    if len(found) < allowed:
        return [shrinking_list_deficit(path, len(found), allowed, "such calls", "scripts/parents_mode_check.py")]
    return []



def test_findings(path: str, content: bytes) -> list[tuple[str, str]]:
    """Every refused call of a test-code file: no count, no exemption. Programs it sends as text are read too."""
    found = []
    if path in LISTED:
        found.append((f"{path}: test code has no listed count", "remove its entry from LISTED: in test code every "
                      "call is refused (scripts/parents_mode_check.py)"))
    if not any(word in content for word in (b"mkdir", b"makedirs", b"install")):
        return found
    try:
        source = content.decode("utf-8")
        calls = shell_sites(path, source) if _shell(path) else test_python_sites(path, source)
    except (UnicodeDecodeError, SyntaxError, ValueError, tokenize.TokenError) as error:
        return found + [(f"{path}: cannot be read ({error})", "its directory modes cannot be checked")]
    return found + [(f"{path}:{line}: gives its parents a mode they do not take", TEST_RULE) for line, _key in calls]


def _os_names(tree: ast.AST) -> tuple[set[str], set[str]]:
    """The names the module binds to `os` (`import os`, `import os as x`, `import os.path`), and those it binds to
    `os.makedirs`."""
    modules, makedirs = set(), set()
    for node in ast.walk(tree):
        if isinstance(node, ast.Import):
            for alias in node.names:
                if alias.name == "os" or alias.name.startswith("os.") and alias.asname is None:
                    modules.add(alias.asname or "os")
        elif isinstance(node, ast.ImportFrom) and node.module == "os":
            makedirs.update(alias.asname or alias.name for alias in node.names if alias.name == "makedirs")
    return modules, makedirs


def _test_refused(call: ast.Call, modules: set[str], makedirs: set[str]) -> bool:
    """Whether `call` is a `Path.mkdir` given its parents and a mode, an `os.makedirs` given a mode, or a command
    list (`["mkdir", "-p", "-m", …]`) that a `subprocess` call is given."""
    function = call.func
    keywords = {item.arg: item.value for item in call.keywords if item.arg is not None}
    if (isinstance(function, ast.Attribute) and function.attr == "makedirs" and isinstance(function.value, ast.Name)
            and function.value.id in modules) or (isinstance(function, ast.Name) and function.id in makedirs):
        return "mode" in keywords or (len(call.args) > 1 and not isinstance(call.args[1], ast.Starred))
    if not isinstance(function, ast.Attribute) or function.attr != "mkdir":
        return False
    owner = function.value
    if isinstance(owner, ast.Name) and owner.id in modules:
        return False
    arguments = list(call.args)
    if isinstance(owner, ast.Name) and owner.id == "Path" or isinstance(owner, ast.Attribute) and owner.attr == "Path":
        arguments = arguments[1:]  # The unbound `Path.mkdir(path, …)`.
    parents = keywords.get("parents")
    if parents is None and len(arguments) > 1 and isinstance(arguments[1], ast.Constant) \
            and arguments[1].value is True:
        parents = arguments[1]
    if parents is None or isinstance(parents, ast.Constant) and not parents.value:
        return False
    return "mode" in keywords or bool(arguments) and not isinstance(arguments[0], ast.Starred)


def _command_list(node: ast.AST) -> list[str] | None:
    """The words of a list or tuple of string constants, as a program's argument vector; None for anything else."""
    if not isinstance(node, (ast.List, ast.Tuple)) or not node.elts:
        return None
    words = [element.value for element in node.elts if isinstance(element, ast.Constant) and isinstance(element.value, str)]
    return words if words and _command(words[0]) in _COMMANDS else None


def _text(source: str, node: ast.AST) -> str:
    return " ".join((ast.get_source_segment(source, node) or "").split())


_CARRIES = re.compile(r"\bmkdir\b|\bmakedirs\b|\binstall\b")


#: What an f-string's interpolated values stand as when its text is read as a program.
_VALUE = "_value_"


def _string_text(node: ast.AST) -> str | None:
    """The text a string constant holds, or an f-string's with each interpolated value standing as `_VALUE`."""
    if isinstance(node, ast.Constant) and isinstance(node.value, str):
        return node.value
    if isinstance(node, ast.JoinedStr):
        return "".join(part.value if isinstance(part, ast.Constant) else _VALUE for part in node.values)
    return None


#: The function that names a guest image's identity: the provisioned image's cache key hashes what it returns
#: (tests/vm/vm_acceptance/provisioning.py `cache_identity`, each guest recipe's `cache_identity`).
IMAGE_KEY_FUNCTION = "cache_identity"


def _returns_text(function: ast.AST) -> bool:
    return isinstance(function.returns, ast.Name) and function.returns.id == "str"


def image_functions(tree: ast.Module) -> set[str]:
    """The functions of a module whose text builds a guest image, by their qualified names: the `-> str` functions
    that `IMAGE_KEY_FUNCTION` reaches. From it the walk follows the recipe's own methods (`self.name(…)`) and any text
    function (`name(…)` or `self.name(…)` returning `str`); inside text it follows only more text. A module function
    that is not text (`capture_host`, `pinned_download`, `refresh_updates_pin`) is the host's: it is read, and
    nothing it calls is taken for image text. Text there runs inside the guest under the image's own mask, the same in
    every run of that image, so a mode that does not reach a parent fails there every time or never; and changing
    that text rebuilds every machine's provisioned image, which is why the rule does not read it."""
    functions: dict[str, ast.AST] = {}
    classes: dict[str, str] = {}
    for node in tree.body:
        if isinstance(node, (ast.FunctionDef, ast.AsyncFunctionDef)):
            functions[node.name] = node
        elif isinstance(node, ast.ClassDef):
            for item in node.body:
                if isinstance(item, (ast.FunctionDef, ast.AsyncFunctionDef)):
                    functions[f"{node.name}.{item.name}"] = item
                    classes[f"{node.name}.{item.name}"] = node.name
    pending = [name for name in functions if name.rsplit(".", 1)[-1] == IMAGE_KEY_FUNCTION]
    reached: set[str] = set()
    while pending:
        name = pending.pop()
        if name in reached:
            continue
        reached.add(name)
        text = _returns_text(functions[name])
        for call in ast.walk(functions[name]):
            if not isinstance(call, ast.Call):
                continue
            target = call.func
            if isinstance(target, ast.Name) and target.id in functions:
                callee, method = target.id, False
            elif (isinstance(target, ast.Attribute) and isinstance(target.value, ast.Name)
                  and target.value.id == "self" and name in classes
                  and f"{classes[name]}.{target.attr}" in functions):
                callee, method = f"{classes[name]}.{target.attr}", True
            else:
                continue
            if _returns_text(functions[callee]) or (method and not text):
                pending.append(callee)
    return {name for name in reached if _returns_text(functions[name])}


def test_python_sites(path: str, source: str, *, first_line: int = 1, depth: int = 0) -> list[tuple[int, str]]:
    """The refused calls of a Python source, as (first line, key): its own calls and command lists, and those of
    every program a string constant in it holds, Python or shell, however deeply carried; except the text of the
    functions that build a guest image (`image_functions`)."""
    tree = ast.parse(source)
    modules, makedirs = _os_names(tree)
    image = image_functions(tree) if depth == 0 else set()
    found = []

    def visit(node: ast.AST, prefix: str, owner: str, in_image: bool = False) -> None:
        for child in ast.iter_child_nodes(node):
            if isinstance(child, ast.ClassDef):
                visit(child, prefix + child.name + ".", owner, in_image)
            elif isinstance(child, (ast.FunctionDef, ast.AsyncFunctionDef)):
                visit(child, prefix + child.name + ".", prefix + child.name, in_image or prefix + child.name in image)
            else:
                line = first_line + getattr(child, "lineno", 1) - 1
                place = f"{path}::{owner or '<module>'}"
                if isinstance(child, ast.Call) and _test_refused(child, modules, makedirs):
                    found.append((line, f"{place}::{_text(source, child)}"))
                words = _command_list(child)
                if words is not None and _parents_and_mode(words):
                    found.append((line, f"{place}::{' '.join(words)}"))
                text = None if in_image else _string_text(child)
                if text is not None and _CARRIES.search(text) and depth < 3:
                    found.extend((at, f"{place}::{key.split('::', 1)[1]}")
                                 for at, key in carried_sites(path, text, first_line=line, depth=depth + 1))
                if not isinstance(child, ast.JoinedStr):
                    visit(child, prefix, owner, in_image)

    visit(tree, "", "")
    return sorted(set(found))


def carried_sites(path: str, text: str, *, first_line: int, depth: int) -> list[tuple[int, str]]:
    """The refused calls of a program a string holds: Python when it reads as Python, shell otherwise."""
    program = textwrap.dedent(text)
    try:
        return test_python_sites(path, program, first_line=first_line, depth=depth)
    except (SyntaxError, ValueError, RecursionError):
        return shell_sites(path, text, first_line=first_line)


_SEPARATORS = frozenset(";&|()<>`")


#: The commands that make directories with their parents: `mkdir -p` and `install -d`, each with a mode.
_COMMANDS = {"mkdir": ("p", "parents"), "install": ("d", "directory")}


#: Short options of `install` that take a value, so that its value is never read as more options.
_INSTALL_VALUES = frozenset("gmoSt")


def _command(word: str) -> str:
    return word.lstrip("@-").rsplit("/", 1)[-1]


def _logical_lines(source: str) -> list[tuple[int, str]]:
    """Each command line of a shell source with its continuations joined, from its first line."""
    lines, start, parts = [], None, []
    for number, line in enumerate(source.splitlines(), 1):
        if start is None:
            start = number
        if line.endswith("\\"):
            parts.append(line[:-1])
            continue
        parts.append(line)
        lines.append((start, " ".join(parts)))
        start, parts = None, []
    if parts:
        lines.append((start, " ".join(parts)))
    return lines


def _parents_and_mode(words: list[str]) -> bool:
    """Whether the command words hold a `mkdir` given both its parents and a mode, or an `install -d` given a mode."""
    for index, word in enumerate(words):
        command = _command(word)
        if command not in _COMMANDS:
            continue
        short, long = _COMMANDS[command]
        parents = mode = False
        position = index + 1
        while position < len(words):
            option = words[position]
            if option == "--" or set(option) <= _SEPARATORS:
                break  # GNU tools take options among their operands too, up to "--" or the command's end.
            if not option.startswith("-") or option == "-":
                pass
            elif option.startswith("--"):
                parents |= option == f"--{long}"
                if option.startswith("--mode"):
                    mode = True
                    position += option == "--mode"
                elif command == "install" and "=" not in option and option[2:] in ("group", "owner", "suffix", "target-directory", "strip-program"):
                    position += 1
            else:
                for at, letter in enumerate(option[1:], 1):
                    if letter == short:
                        parents = True
                    elif letter == "m" or command == "install" and letter in _INSTALL_VALUES:
                        mode |= letter == "m"
                        position += at == len(option) - 1  # Its value is the next word.
                        break
            position += 1
        if parents and mode:
            return True
    return False


_COMMAND_WORD = re.compile(r"(?:^|[\s;&|(`\"'=@+-])(?:\S*/)?(?:mkdir|install)(?:$|\s)")


def shell_sites(path: str, source: str, *, first_line: int = 1) -> list[tuple[int, str]]:
    """The refused `mkdir -p -m` and `install -d -m` commands of a shell source, as (first line, key)."""
    found = []
    for number, line in _logical_lines(source):
        command = line.strip()
        if not _COMMAND_WORD.search(command) or command.startswith("#"):
            continue
        if any(_parents_and_mode(words) for words in _words(command)):
            found.append((first_line + number - 1, f"{path}::{' '.join(command.split())}"))
    return found


def _split(text: str) -> list[str]:
    lexer = shlex.shlex(text, posix=True, punctuation_chars=";&|()<>")
    lexer.whitespace_split = True
    lexer.commenters = "#"
    return list(lexer)


def _words(command: str) -> list[list[str]]:
    """The words of a command line, or, when the whole line cannot be split (a quote another line closes), of each
    of its commands between `;`, `&` and `|` that can."""
    try:
        return [_split(command)]
    except ValueError:
        pieces = []
        for piece in re.split(r"[;&|]", command):
            try:
                pieces.append(_split(piece))
            except ValueError:
                continue
        return pieces


def _helper_text(source: str) -> str | None:
    for node in ast.parse(source).body:
        if isinstance(node, ast.FunctionDef) and node.name == "private_directory":
            return ast.get_source_segment(source, node)
    return None


def copy_findings(contents: Mapping[str, bytes]) -> list[tuple[str, str, str]]:
    """Every copy in `COPIES` whose `private_directory` differs from the helper's, or that is missing from the
    repository, as (path, finding, rule). A tree without the helper (a fixture tree) is not judged."""
    if HELPER not in contents:
        return []
    try:
        helper = _helper_text(contents[HELPER].decode("utf-8"))
    except (UnicodeDecodeError, SyntaxError, ValueError) as error:
        return [(HELPER, f"{HELPER}: cannot be read ({error})", COPY_RULE)]
    if helper is None:
        return [(HELPER, f"{HELPER}: defines no private_directory", COPY_RULE)]
    found = []
    for path in COPIES:
        if path not in contents:
            if TESTS in contents:
                found.append((path, f"{path}: the listed copy is not in the repository", COPY_RULE))
            continue
        try:
            copy = _helper_text(contents[path].decode("utf-8"))
        except (UnicodeDecodeError, SyntaxError, ValueError) as error:
            found.append((path, f"{path}: cannot be read ({error})", COPY_RULE))
            continue
        if copy != helper:
            state = "defines no private_directory" if copy is None else "its private_directory differs from the helper's"
            found.append((path, f"{path}: {state}", COPY_RULE))
    return found



def stale_findings(contents: Mapping[str, bytes]) -> list[tuple[str, str, str]]:
    """Every copy of the tests' helper that drifted or left (`copy_findings`), as (path, finding, rule)."""
    return copy_findings(contents)


_DRIVER = TreeCheckRule(scanned, findings=findings, stale_findings=stale_findings, parallel=True, namespace=globals())
tree_findings, working_tree_findings = _DRIVER.tree_entry_points()
working_tree_contents = _DRIVER.working_tree_contents
