"""Module fixture providing an isolated private_checker copy so concurrent gate jobs writing to the
shared checkout (e.g., tests/vm/ image caches) cannot invalidate tree_check_memo keys during
kept-pass tests. Enforces no shared-checkout keys or checks (SharedCheckout) unless wrapped in
standing (restricted by scripts/kept_pass_checker_check.py); shared test cases call require first.
"""

from __future__ import annotations

import atexit
import contextlib
import inspect
import os
from pathlib import Path
import shlex
import shutil
import subprocess
import sys
import tempfile
from typing import Iterator
import unittest
from unittest import mock

ROOT = Path(__file__).resolve().parents[2]
if os.fspath(ROOT / "scripts") not in sys.path:
    sys.path.insert(0, os.fspath(ROOT / "scripts"))
import atomic_file  # noqa: E402
import tree_check_memo  # noqa: E402

CHECKER_DATA = ("src/locations.conf", "config/rustup-selector.json")
FIXTURE_FILE = "tests/vm/kept_pass_fixture.py"
#: The options that make a tree check read a key: `--kept STORE` or `--kept=STORE` names the store, and `--take-only`
#: comes only with it (`scripts/test_jobs.py check`).
STORE_OPTIONS = ("--kept", "--take-only")


class SharedCheckout(BaseException):
    """A key read, or a check started, with the job's own checkout as its checker or as the tree it checks. No handler
    of the check takes it for a key that cannot be read (`KeptPasses.keep` keeps nothing on any `Exception`): the test
    fails where the key was read or the program started. Raised in a class's fixture (`setUpClass`, `tearDownClass`) it
    would pass unittest's handlers there and end the whole run of the job's tests: read keys and start checks in
    tests."""


def copy_checker(checker: Path) -> Path:
    listed = subprocess.run(["git", "-C", os.fspath(ROOT), "ls-files", "-z", "scripts", *CHECKER_DATA],
                            check=True, capture_output=True).stdout
    for raw in filter(None, listed.split(b"\0")):
        path = raw.decode()
        source = ROOT / path
        if not source.is_file():
            continue
        target = checker / path
        target.parent.mkdir(parents=True, exist_ok=True)
        atomic_file.write_bytes(target, source.read_bytes())
        target.chmod(source.stat().st_mode & 0o777)
    subprocess.run(["git", "-C", os.fspath(checker), "init", "-q"], check=True)
    return checker


_PRIVATE_CHECKER: list[Path] = []


def private_checker() -> Path:
    """The checker every check of a module with this fixture runs: one copy of this repository's scripts and the data
    they read per process, where no other process writes. Made by the module fixture, outside the temporary directory
    the test runner gives each test and removes after it; made again where it has gone."""
    if not _PRIVATE_CHECKER or not (_PRIVATE_CHECKER[0] / "scripts/test_jobs.py").is_file():
        directory = Path(tempfile.mkdtemp(prefix="kept-pass-checker-"))
        atexit.register(shutil.rmtree, directory, True)
        _PRIVATE_CHECKER[:] = [copy_checker(directory / "checker")]
    return _PRIVATE_CHECKER[0]


_STARTED: list = []
#: Every key read and check started with the job's own checkout since the module began, in case a handler took
#: `SharedCheckout`.
_SHARED: list[str] = []
#: Why the program started now checks the job's own checkout on purpose (`standing`), innermost last.
_STANDING: list[str] = []


def _refused(what: str) -> SharedCheckout:
    message = (f"{what}, which the gate's other jobs write while this test runs: check a fixture tree with the private "
               f"checker ({FIXTURE_FILE})")
    _SHARED.append(message)
    return SharedCheckout(message)


def _refusing(original):
    own = os.path.realpath(ROOT)

    def key(root, tree, *, checker=None, **options):
        reads = {"its checker": os.path.realpath(tree_check_memo.SCRIPTS.parent if checker is None else checker),
                 "the tree it checks": os.path.realpath(root)}
        for what, path in reads.items():
            if path == own:
                raise _refused(f"a tree check's key read the job's own checkout {own} as {what}")
        return original(root, tree, checker=checker, **options)

    return key


#: The options of the check's parsers (`scripts/test_jobs.py`: `--root` before the command, the rest after `check`),
#: each with whether a word follows it as its value. argparse takes any prefix that names one option alone.
CHECK_OPTIONS = {"--root": True, "--all": False, "--under": True, "--kept": True, "--kept-by": True,
                 "--take-only": False}


def _option(word: str, abbreviated: bool = True) -> tuple[str | None, str | None]:
    """The check's option `word` names, by its name or, where a prefix counts (`abbreviated`: among a check's own
    words), by a prefix argparse takes for it, and the value it carries (`--name=value`), or (None, None)."""
    if not word.startswith("--") or len(word) < 3:
        return None, None
    name, equals, value = word.partition("=")
    named = ([name] if name in CHECK_OPTIONS
             else [option for option in CHECK_OPTIONS if option.startswith(name)] if abbreviated else [])
    return (named[0], value if equals else None) if len(named) == 1 else (None, None)


def _text(word) -> str:
    return os.fsdecode(os.fspath(word)) if isinstance(word, (str, bytes, os.PathLike)) else str(word)


#: What separates or groups a shell line's commands, or sends what one says elsewhere. A shell reads each as a word of
#: its own, however it is spaced (`cd DIR;`, `(cd DIR && ...)`, `cd DIR&&...`); so does a line's end.
SHELL_PUNCTUATION = "();<>|&\n"


def _shell_words(line: str) -> list[str]:
    lexer = shlex.shlex(line, posix=True, punctuation_chars=SHELL_PUNCTUATION)
    lexer.whitespace = " \t\r"
    lexer.whitespace_split = True
    lexer.commenters = ""
    try:
        return list(lexer)
    except ValueError:
        return line.split()


def _sequences(arguments, shell: bool) -> list[tuple[list[str], bool]]:
    """The word sequences a started program is judged by, each with whether it is a shell line: its own words, and
    each shell line among them as the shell splits it (the whole of a shell's start, `shell=True`, whose line is its
    first word; any word holding whitespace, as `sh -c LINE` hands one)."""
    if isinstance(arguments, (str, bytes, os.PathLike)):
        arguments = [arguments]
    words = [_text(word) for word in arguments]
    sequences = [(words, False)]
    for at, word in enumerate(words):
        if (shell and at == 0) or any(character.isspace() for character in word):
            sequences.append((_shell_words(word), True))
    return sequences


def _command(words: list[str], where: str) -> tuple[str | None, str]:
    """How one command started in `where` reads a key of the job's own checkout, or None, and the directory the
    commands after it start in (`cd` moves it; `env -C` moves this command alone)."""
    own = os.path.realpath(ROOT)
    scripts = os.path.join(own, "scripts")
    # argparse takes a prefix for the check's own options: another program's `--t` word names no store.
    abbreviated = "check" in words
    stored = any(_option(word, abbreviated)[0] in STORE_OPTIONS for word in words)

    def resolved(word: str, base: str) -> str | None:
        try:
            return os.path.realpath(os.path.join(base, word))
        except (ValueError, OSError):
            return None

    here = where
    tree = None
    after = None  # what the word before asks of this one: a directory to change into, or an option's value
    in_env = False
    for word in words:
        if after is not None:
            if after == "cd":
                where = here = resolved(word, here) or here
            elif after == "directory":
                here = resolved(word, here) or here
            elif after == "--root":
                tree = resolved(word, here)
            after = None
            continue
        name, value = _option(word, abbreviated)
        if name is not None:
            if name == "--root" and value is not None:
                tree = resolved(value, here)
            elif value is None and CHECK_OPTIONS[name]:
                after = name
            continue
        if in_env:
            if word in ("-C", "--chdir"):
                after = "directory"
                continue
            if word.startswith("--chdir="):
                here = resolved(word.split("=", 1)[1], here) or here
                continue
            if word in ("-u", "--unset", "-S", "--split-string"):
                after = "value"
                continue
            if word.startswith("-") or ("=" in word and not word.startswith("/")):
                continue
            in_env = False
        if word == "cd":
            after = "cd"
            continue
        if os.path.basename(word) == "env":
            in_env = True
            continue
        if not stored or not word or word.startswith("-") or "\n" in word:
            continue
        path = resolved(word, here)
        if path is not None and (path == scripts or path.startswith(scripts + os.sep)):
            return f"it runs {word} from the job's own checkout {own}", where
    if stored and (here if tree is None else tree) == own:
        return f"it checks the job's own checkout {own}", where
    return None, where


def _judged(words: list[str], where: str, line: bool = False) -> str | None:
    """Judges a word sequence (or shell line's commands sequentially) from where: tracks cd across
    commands (scoping subshell (...) changes inside brackets) and never treats redirection targets
    as programs.
    """
    if not line:
        return _command(words, where)[0]
    outer: list[str] = []  # where the line stood before each subshell it is in
    command: list[str] = []
    redirected = False
    for word in [*words, "\n"]:
        if not word or word.strip(SHELL_PUNCTUATION):
            if redirected:
                redirected = False
            else:
                command.append(word)
            continue
        if "<" in word or ">" in word:
            redirected = True
            continue
        why, where = _command(command, where)
        if why is not None:
            return why
        command, redirected = [], False
        for bracket in word:
            if bracket == "(":
                outer.append(where)
            elif bracket == ")" and outer:
                where = outer.pop()
    return None


def on_the_checkout(arguments, *, shell: bool = False, cwd=None, executable=None) -> str | None:
    """Returns why arguments would read or check the job's own checkout (STORE_OPTIONS + own
    scripts, or --root/effective cwd after cd/env -C), or None; ignores option values and
    redirection targets, and does not see shell expansions ($CHECKOUT) or grandchild processes.
    """
    where = os.path.realpath(os.getcwd() if cwd is None else os.fsdecode(os.fspath(cwd)))
    program = [] if executable is None else [_text(executable)]
    for at, (words, line) in enumerate(_sequences(arguments, shell)):
        why = _judged(program + words if at == 0 else words, where, line)
        if why is not None:
            return why
    return None


def _refusing_starts(original):
    signature = inspect.signature(original)

    def __init__(self, *positional, **options):
        try:
            bound = signature.bind(self, *positional, **options)
        except TypeError:
            return original(self, *positional, **options)
        given = bound.arguments
        if "args" in given and not isinstance(given["args"], (str, bytes, os.PathLike, list, tuple)):
            # Arguments handed as an iterator are read once: here, and handed on whole.
            given["args"] = list(given["args"])
        if not _STANDING and "args" in given:
            why = on_the_checkout(given["args"], shell=bool(given.get("shell")), cwd=given.get("cwd"),
                                  executable=given.get("executable"))
            if why is not None:
                raise _refused(f"a program this test started names a store of kept passes and {why}")
        return original(*bound.args, **bound.kwargs)

    return __init__


@contextlib.contextmanager
def standing(why: str = "the check of this repository's own tree") -> Iterator[None]:
    """Programs started inside check the job's own checkout on purpose: the one test that checks it (`STANDING` in
    `scripts/kept_pass_checker_check.py` names it, and that rule refuses a call of this in any other test)."""
    _STANDING.append(why)
    try:
        yield
    finally:
        _STANDING.pop()


def provoking(test: unittest.TestCase) -> None:
    """For the fixture's own refusal tests: the refusals `test` provokes from here on are taken back as it ends,
    passed or failed, so that the module's end fails only for a refusal no test asked for."""
    count = len(_SHARED)

    def taken_back() -> None:
        del _SHARED[count:]

    test.addCleanup(taken_back)


def require(test: unittest.TestCase) -> None:
    """Fails `test` unless its module runs with this fixture: a test case these modules share, subclassed in a module
    without it, would key and check the job's own checkout. The shared test cases call it first in `setUp`."""
    if not _STARTED or not _PRIVATE_CHECKER or tree_check_memo.SCRIPTS != _PRIVATE_CHECKER[0] / "scripts":
        test.fail(f"{type(test).__module__} runs a kept-pass test without the private checker: take the module "
                  f"fixture of {FIXTURE_FILE} (`from kept_pass_fixture import setUpModule, tearDownModule`)")


def setUpModule() -> None:
    """The module's tests run their checks with the private checker, and a key of the job's checkout, or a started
    check of it, fails. Nothing more where the stand-ins are already in place (a test that ended them for a moment
    puts them back by this as its cleanup)."""
    checker = private_checker()
    if _STARTED:
        return
    _SHARED.clear()
    for stand_in in (mock.patch.object(tree_check_memo, "SCRIPTS", checker / "scripts"),
                     mock.patch.object(tree_check_memo, "key", _refusing(tree_check_memo.key)),
                     mock.patch.object(subprocess.Popen, "__init__", _refusing_starts(subprocess.Popen.__init__))):
        stand_in.start()
        _STARTED.append(stand_in)


def tearDownModule() -> None:
    """The module's stand-ins end; a key of the job's checkout that a handler took fails the module."""
    try:
        while _STARTED:
            _STARTED.pop().stop()
    finally:
        shared, _SHARED[:] = list(_SHARED), []
    if shared:
        raise AssertionError("\n".join(shared))
