#!/usr/bin/env python3
"""Refuse a focused command line that would fail the moment it started.

`make focused CMD='…'` and a check, Clippy or test `scripts/cargo.sh` hands to
a Mutator chat's build broker are queued for the Test Worker Pool, which may
take hours to admit them. Some lines fail in their first second whatever the
pool does, because the rule that refuses them reads nothing but the line and
the checkout's tracked files. This module applies those rules before the line
is submitted, so its author learns of the mistake at once and can queue a
corrected line instead:

- `scripts/cargo.sh test` selecting a shared app crate with dev dependencies
  beside other packages, or with features outside that crate's own test
  workspace, or without the test lockfile it needs (`app_api.test_manifest`,
  the rule the wrapper itself applies);
- `scripts/cargo.sh` given an unsupported Cargo command, a `--manifest-path`
  whose target `scripts/cargo.sh` would refuse (for example a root workspace
  member such as `crates/<name>/Cargo.toml`, a disallowed command or missing
  `Cargo.lock` on `crates/apps/<name>/Cargo.toml`, an undeclared native
  program, or an unconfigured external manifest), or a `--manifest-path` after
  the Cargo command (the wrapper names the manifest to Cargo itself, so Cargo
  then refuses the second one);
- `root/tests/run.py` run without `--case` or `--list`, or with a `--case`
  outside its test directory: the outer runner runs exactly one case;
- `scripts/cargo.sh test` of the root package with a filter naming the
  HeadlessSession scenarios (`headless::…`) while nothing earlier in the line
  builds the desktop generation's fault executables those scenarios run:
  without them each fails after the whole compile, and ones an earlier run
  left need not match the source. `scripts/headless_test.py` builds them and
  runs the named scenarios;
- `make style-gallery CHECK_ONLY=1` or `scripts/style_gallery.py --check-only`
  without an earlier command in the same line rendering `THEME=probe` or
  staging `.artifacts/style-gallery/probe/`: each focused worker starts from a
  Git snapshot without `.artifacts/`, while `CHECK_ONLY=1` compiles and renders
  nothing and runs directly in the checkout on the exported probe gallery;
- `scripts/performance.py run` or `command` with `--require-quiet-host` and no
  explicit `--performance-directory`: Test Worker Pool job sandboxes do not
  mount the broker's host performance record (`SEEDDESK_PERFORMANCE` is unset
  and `/var/lib/seeddesk/performance/current.json` is absent), so that request
  would refuse the moment it started;
- `scripts/cargo.sh` (`--manifest-path` or `--app-directory`) or `make` (`-C` /
  `--directory`) pointing outside the checkout to a configured asset
  repository's app (for example `../<repo>/<app>`): the runner checks out
  SeedDesk in its own directory and links configured asset repositories below
  `app-repositories/<repo>`, so workspace sibling paths do not exist there;
- an `EXPORT` (`--export`) that is not exactly one folder below `.artifacts/`:
  the pool brings that folder back whole, and SDScheduler refuses any other;
- a command reading a file of this checkout that Git ignores, such as a script
  below `.artifacts/`: the worker starts from a Git snapshot, which takes
  untracked files along but no ignored one. Only a file that exists here and
  that no earlier command in the line may write is judged, and no output
  option's value, file a worker keeps itself (`target/`) or diagnostic input.

A line is judged only where its meaning is certain. A word the shell would
expand (`$`, a glob, a command substitution), a subshell, a here-document or
a directory change to an unknown place leaves the affected commands to run
and fail on their own; this check never stands in for them.

The rules a placed job alone can answer stay with the job: whether a Rust
test job's executable record exists, for one, depends on the runner's own
target directory, which SDScheduler keeps per workspace on the runner and
never takes from this checkout.

    focused_admission.py --root ROOT [--caller NAME] [--export FOLDER] -- LINE

exits 0 and prints nothing when the line may be submitted, and 1 with the
reasons and a corrected line when it may not.
"""

from __future__ import annotations

import argparse
from collections.abc import Mapping
from dataclasses import dataclass
import json
import os
from pathlib import Path
import posixpath
import re
import shlex
import subprocess
import sys
import tomllib

sys.path.insert(0, str(Path(__file__).resolve().parent))

import app_api  # noqa: E402
import app_location  # noqa: E402
import native_programs  # noqa: E402


# scripts/cargo.sh's own options, read before the Cargo command
# (its option loop), and the Cargo commands it accepts after them.
CARGO_VALUE_OPTIONS = frozenset((
    "--manifest-path", "--target-dir", "--build-id", "--app-directory", "--app-cargo-jobs",
    "--native-test-workers", "--app-format-receipt-fd", "--app-format-receipt-path",
    "--app-shared-test-receipt-fd", "--app-shared-test-receipt-path",
    "--rust-coverage-profile-dir", "--relocatable-root", "--clippy-configuration",
))
CARGO_FLAG_OPTIONS = frozenset(("--fault-executables",))
CARGO_COMMANDS = frozenset((
    "build", "build-app-catalog", "check", "clean", "clippy", "fmt", "install-toolchain", "lock",
    "metadata", "test", "tree", "version",
))
# The commands the wrapper ends by running `cargo COMMAND --manifest-path …`.
CARGO_MANIFEST_COMMANDS = frozenset((
    "build", "check", "clean", "clippy", "fmt", "metadata", "test", "tree",
))
# Commands allowed on shared application crate manifests (`crates/apps/*/Cargo.toml`).
CARGO_SHARED_APP_COMMANDS = frozenset(("fmt", "metadata", "tree", "lock", "test", "clippy"))
CARGO_SHARED_APP_LOCKED_COMMANDS = frozenset(("test", "clippy"))
# Commands that accept `-p <package>` against SeedDesk's root workspace manifest.
CARGO_PACKAGE_COMMANDS = frozenset(("build", "check", "clean", "clippy", "fmt", "test", "tree"))
CARGO_FOOTAGE_COMMAND = "build"
CARGO_FEATURE_OPTIONS = ("--features", "-F", "--all-features", "--no-default-features")

# Independent copy of root/tests/run.py's argparse contract (which accepts unique prefixes) per the
# root/user-space privilege boundary (DESIGN_PHILOSOPHY.md); keep in sync with it.
RUN_PY_OPTIONS = ("--pattern", "--list", "--case", "--help")
ROOT_TESTS = "root/tests"
# The programs a line may run, named by their parts: the line runs them, this
# module does not, and tests/vm/gate_script_fixture.py copies into a fixture
# every script a whole string literal names.
CARGO_WRAPPER = "scripts/cargo" + ".sh"
ROOT_TEST_RUNNER = ROOT_TESTS + "/run" + ".py"
CHECKPOINT_RUNNER = "scripts/checkpoint_unittest" + ".py"
HEADLESS_HELPER = "scripts/headless_test" + ".py"
PERFORMANCE_RUNNER = "scripts/performance" + ".py"
RUNTIME_COMPONENTS = "scripts/runtime_components" + ".py"
STYLE_GALLERY = "scripts/style_gallery" + ".py"
JOB_DEFINITIONS = "TestJobDefinitions.json"
PERFORMANCE_VALUE_OPTIONS = frozenset((
    "--select", "--samples", "--seconds", "--jobs", "--build-timeout", "--timeout",
    "--performance-directory", "--output", "--name", "--component", "--warmup",
    "--repeats", "--cwd", "--output-tree",
))

# The HeadlessSession scenarios: the root library's module that runs the
# fault build of the desktop generation, which this job publishes.
HEADLESS_PACKAGE = "seeddesk"
HEADLESS_FILTER = re.compile(r"(?:^|::)headless(?:::|$)")
GENERATION_JOB = "build-rust-desktop-all-features"
LIBTEST_VALUE_OPTIONS = frozenset((
    "--skip", "--test-threads", "--logfile", "--color", "--format", "-Z", "--shuffle-seed",
))

ASSIGNMENT = re.compile(r"[A-Za-z_][A-Za-z0-9_]*=")
MAKE_ASSIGNMENT = re.compile(r"^([A-Za-z_][A-Za-z0-9_]*)\s*(::=|:=|\?=|\+=|=)(.*)$", re.DOTALL)
MAKE_DRY_RUN_FLAGS = frozenset((
    "-n", "--just-print", "--dry-run", "--recon",
    "-q", "--question", "-v", "--version", "-h", "--help",
))
MAKE_NO_VALUE_FLAGS = frozenset((
    "-b", "-B", "-d", "-e", "-i", "-k", "-L", "-m", "-p", "-r", "-R", "-s", "-S", "-t", "-w",
    "--always-make", "--environment-overrides", "--ignore-errors", "--keep-going",
    "--check-symlink-times", "--print-data-base", "--no-builtin-rules", "--no-builtin-variables",
    "--silent", "--quiet", "--no-keep-going", "--stop", "--touch", "--print-directory",
    "--no-print-directory", "--warn-undefined-variables", "--trace",
))
MAKE_VALUE_FLAGS = frozenset((
    "-C", "--directory", "-f", "--file", "--makefile", "-I", "--include-dir",
    "-o", "--old-file", "--assume-old", "-W", "--what-if", "--new-file", "--assume-new",
    "-E", "--eval",
))
MAKE_OPTIONAL_VALUE_FLAGS = frozenset((
    "-j", "--jobs", "-l", "--load-average", "-O", "--output-sync", "--debug", "--shuffle",
))
STYLE_GALLERY_VALUE_OPTIONS = frozenset((
    "--theme", "--theme-file", "--theme-candidates", "--against", "--area", "--app",
))
PYTHON = re.compile(r"python3?(\.[0-9]+)?")
SHELLS = frozenset(("sh", "bash", "dash"))
# Interpreter options that take no value; -X and -W take one.
PYTHON_FLAGS = frozenset("bBdEhiIOPqsSuvx")
SEPARATORS = frozenset(("&&", "||", ";", ";;", "&", "|", "\n"))
# Reserved words that may open a command without changing what it runs.
LEADING_RESERVED = frozenset(("if", "then", "else", "elif", "do", "while", "until", "!", "{"))
CLOSING_RESERVED = frozenset(("fi", "done", "esac", "}"))


# Commands whose arguments name no file they read, or only files they write.
READS_NO_ARGUMENT = frozenset((
    ":", "[", "echo", "false", "git", "gmake", "make", "mkdir", "printf", "rm", "rmdir", "tee", "test",
    "touch", "true",
))
# Commands whose last argument is where they write.
WRITES_LAST_ARGUMENT = frozenset(("cp", "install", "ln", "mv", "rsync"))
# Commands that write no file, so a file a later command reads must be there already.
WRITES_NOTHING = frozenset((
    ":", "[", "cat", "chmod", "cmp", "diff", "echo", "export", "false", "grep", "head", "ls", "printf", "pwd",
    "set", "sleep", "stat", "tail", "test", "true", "wc",
))
# An option one of whose words is here names where a command writes.
OUTPUT_OPTION_WORDS = frozenset((
    "o", "out", "output", "outfile", "outdir", "dest", "destination", "dir", "directory", "export", "json",
    "junit", "log", "logfile", "profile", "record", "records", "report", "result", "results", "save", "trace",
    "write",
))
# Ignored places a worker fills itself.
WORKER_OWNED = ("app-repositories/", "tests/vm/cache/")
# scripts/focused.sh runs a line naming one of these in the checkout itself.
RUN_IN_THE_CHECKOUT = ("scripts/test_job_gate" + ".py", "scripts/quick_check" + ".py")


class Unparsed(Exception):
    """The line holds shell syntax this module does not judge."""


@dataclass(frozen=True)
class Word:
    text: str
    # The shell would change it: a parameter, a glob or a leading tilde.
    dynamic: bool
    raw: str = ""


@dataclass(frozen=True)
class Refusal:
    command: str
    reason: str
    instead: str | None = None


@dataclass(frozen=True)
class _ManifestRefusal:
    reason: str
    workspace_package: str | None = None
    omit_manifest: bool = False


def _tokens(line: str) -> list[Word | str]:
    """The line's words and operators, as /bin/sh would split them.

    An operator is returned as a plain string; a redirection's file and an
    I/O number before it are dropped, since neither is an argument."""

    tokens: list[Word | str] = []
    index = 0
    length = len(line)
    while index < length:
        character = line[index]
        if character in " \t":
            index += 1
            continue
        if character == "\n":
            tokens.append("\n")
            index += 1
            continue
        if character == "#":
            while index < length and line[index] != "\n":
                index += 1
            continue
        if character in "()":
            raise Unparsed("subshell")
        if character in ";&|":
            pair = line[index:index + 2]
            if pair in ("&&", "||", ";;"):
                tokens.append(pair)
                index += 2
            else:
                tokens.append(character)
                index += 1
            continue
        if character in "<>":
            index = _redirection(line, index, tokens)
            continue
        start = index
        text: list[str] = []
        dynamic = character == "~"
        while index < length and line[index] not in " \t\n;&|()<>":
            character = line[index]
            if character == "'":
                end = line.find("'", index + 1)
                if end < 0:
                    raise Unparsed("unterminated quote")
                text.append(line[index + 1:end])
                index = end + 1
            elif character == '"':
                index += 1
                while True:
                    if index >= length:
                        raise Unparsed("unterminated quote")
                    character = line[index]
                    if character == '"':
                        index += 1
                        break
                    if character == "`" or line.startswith("$(", index):
                        raise Unparsed("command substitution")
                    if character == "$":
                        dynamic = True
                    if character == "\\" and index + 1 < length and line[index + 1] in '$`"\\\n':
                        if line[index + 1] != "\n":
                            text.append(line[index + 1])
                        index += 2
                        continue
                    text.append(character)
                    index += 1
            elif character == "\\":
                if index + 1 < length and line[index + 1] != "\n":
                    text.append(line[index + 1])
                index += 2
            elif character == "`" or line.startswith("$(", index):
                raise Unparsed("command substitution")
            else:
                if character in "$*?[":
                    dynamic = True
                text.append(character)
                index += 1
        word = "".join(text)
        raw = line[start:index]
        if index < length and line[index] in "<>" and word.isdigit() and not dynamic:
            index = _redirection(line, index, tokens)
            continue
        tokens.append(Word(word, dynamic, raw))
    return tokens


def _redirection(line: str, index: int, tokens: list[Word | str]) -> int:

    for operator in ("<<", ">>", "<&", ">&", "<>", ">|", "<", ">"):
        if line.startswith(operator, index):
            if operator == "<<":
                raise Unparsed("here-document")
            tokens.append("redirect")
            return index + len(operator)
    raise AssertionError("not a redirection")


def _commands(line: str) -> list[list[Word]]:

    commands: list[list[Word]] = [[]]
    tokens = _tokens(line)
    index = 0
    while index < len(tokens):
        token = tokens[index]
        if token == "redirect":
            index += 2
            continue
        if isinstance(token, str):
            if token in SEPARATORS and commands[-1]:
                commands.append([])
            index += 1
            continue
        commands[-1].append(token)
        index += 1
    return [command for command in commands if command]


class Line:

    def __init__(self, root: Path, *, environment: Mapping[str, str] | None = None) -> None:
        self.root = root
        self.environment = environment
        # The directory the next command runs in, or None once unknown.
        self.directory: str | None = str(root)
        # Whether an earlier command builds the desktop generation's fault
        # executables, which HeadlessSession scenarios run.
        self.generation_built = False
        # Whether an earlier command in this line renders THEME=probe or may
        # populate .artifacts/style-gallery/probe/ in the worker workspace.
        self.probe_gallery_ready = False
        self._generation_jobs: frozenset[str] | None = None
        self._repositories: tuple[app_location.HostRepository, ...] | None = None
        self._workspace_members: dict[str, Path] | None = None
        self._locked_manifests: set[str] = set()
        self._locked_all = False

    def refusals(self, line: str) -> list[Refusal]:
        try:
            commands = _commands(line)
        except Unparsed:
            return []
        refusals: list[Refusal] = []
        for words in commands:
            refusals.extend(self._command(words))
        return refusals

    def _command(self, words: list[Word]) -> list[Refusal]:
        original_words = words
        while words and not words[0].dynamic and words[0].text in LEADING_RESERVED:
            words = words[1:]
        if not words or (len(words) == 1 and words[0].text in CLOSING_RESERVED):
            return []
        if words[0].dynamic:
            self.probe_gallery_ready = True
            return []
        if words[0].text in ("for", "case", "function"):
            # A loop or a choice may run anything anywhere.
            self.directory = None
            self.probe_gallery_ready = True
            return []
        prefix: list[Word] = []
        while words and ASSIGNMENT.match(words[0].text):
            prefix.append(words[0])
            words = words[1:]
        while words and not words[0].dynamic and words[0].text in ("exec", "env", "/usr/bin/env"):
            if words[0].text != "exec":
                prefix.append(words[0])
            words = words[1:]
            while words and ASSIGNMENT.match(words[0].text):
                prefix.append(words[0])
                words = words[1:]
        if not words or words[0].dynamic:
            if _may_populate_probe_gallery(original_words):
                self.probe_gallery_ready = True
            return []
        program = words[0].text
        if program == "cd":
            self._change_directory(words[1:])
            return []
        if os.path.basename(program) in SHELLS and len(words) > 1 \
                and not words[1].dynamic and not words[1].text.startswith("-"):
            prefix.append(words[0])
            words = words[1:]
            program = words[0].text
        via_python = False
        if PYTHON.fullmatch(os.path.basename(program)):
            interpreter: list[Word] = [words[0]]
            words = words[1:]
            while words and not words[0].dynamic and words[0].text.startswith("-") and words[0].text != "-":
                option = words[0].text
                if option in ("-m", "-c") or option.startswith("--"):
                    if _may_populate_probe_gallery(original_words):
                        self.probe_gallery_ready = True
                    return []
                interpreter.append(words[0])
                words = words[1:]
                if option in ("-X", "-W"):
                    if not words:
                        return []
                    interpreter.append(words[0])
                    words = words[1:]
                elif not set(option[1:]) <= PYTHON_FLAGS:
                    if _may_populate_probe_gallery(original_words):
                        self.probe_gallery_ready = True
                    return []
            if not words or words[0].dynamic:
                if _may_populate_probe_gallery(original_words):
                    self.probe_gallery_ready = True
                return []
            prefix.extend(interpreter)
            program = words[0].text
            via_python = True
        if os.path.basename(program) in ("make", "gmake"):
            refusal = self._make_sibling_repository_app(prefix, words[0], words[1:])
            if refusal is not None:
                return [refusal]
        if self._names(program, CARGO_WRAPPER):
            refusal = self._cargo_sibling_repository_app(prefix, words[0], words[1:])
            if refusal is not None:
                return [refusal]
        if any(word.dynamic for word in words[1:]):
            if _may_populate_probe_gallery(original_words):
                self.probe_gallery_ready = True
            return []
        arguments = [word.text for word in words[1:]]
        shown = _join([word.text for word in prefix], [program] + arguments)
        if self._builds_generation(program, arguments):
            self.generation_built = True
            if os.path.basename(program) not in ("make", "gmake") or "style-gallery" not in arguments:
                return []
        if os.path.basename(program) in ("make", "gmake"):
            handled, found = self._style_gallery_make(shown, prefix, arguments)
            if handled:
                return found
        if self._names(program, STYLE_GALLERY, allow_bare=via_python):
            return self._style_gallery_script(shown, [word.text for word in prefix], arguments)
        if self._names(program, CARGO_WRAPPER):
            return self._cargo(shown, [word.text for word in prefix], program, arguments)
        if self._names(program, ROOT_TEST_RUNNER):
            return self._root_tests(shown, [word.text for word in prefix], program, arguments)
        if self._names(program, PERFORMANCE_RUNNER):
            return self._performance(shown, [word.text for word in prefix], program, arguments)
        if _may_populate_probe_gallery(original_words):
            self.probe_gallery_ready = True
        return []

    def _builds_generation(self, program: str, arguments: list[str]) -> bool:
        """Whether the command publishes the desktop generation's fault
        executables: its build job or a job after it, the publication step
        itself, or the HeadlessSession helper."""

        if self._names(program, HEADLESS_HELPER):
            return True
        if self._names(program, RUNTIME_COMPONENTS):
            return arguments[:2] == ["fault", GENERATION_JOB]
        if os.path.basename(program) != "make" or "job" not in arguments:
            return False
        jobs = self.generation_jobs()
        return any(argument.startswith("ID=") and argument[3:] in jobs for argument in arguments)

    def generation_jobs(self) -> frozenset[str]:

        if self._generation_jobs is None:
            try:
                definitions = json.loads((self.root / JOB_DEFINITIONS).read_text(encoding="utf-8"))
                needs = {job["id"]: set(job.get("depends_on", ())) for job in definitions["jobs"]}
            except (OSError, ValueError, KeyError, TypeError):
                needs = {}
            found = {GENERATION_JOB}
            while True:
                more = {job for job, depends in needs.items() if depends & found} - found
                if not more:
                    break
                found |= more
            self._generation_jobs = frozenset(found)
        return self._generation_jobs

    def _change_directory(self, arguments: list[Word]) -> None:
        if arguments and arguments[0].text == "--" and not arguments[0].dynamic:
            arguments = arguments[1:]
        if len(arguments) != 1 or arguments[0].dynamic or arguments[0].text in ("", "-") \
                or self.directory is None and not arguments[0].text.startswith("/"):
            self.directory = None
            return
        self.directory = posixpath.normpath(posixpath.join(self.directory or "/", arguments[0].text))

    def _names(self, program: str, script: str, *, allow_bare: bool = False) -> bool:

        if "/" not in program and not allow_bare:
            return False
        if self.directory is None:
            return program == script or program.endswith("/" + script)
        return posixpath.normpath(posixpath.join(self.directory, program)) == str(self.root / script)

    def _relative(self, path: Path) -> str:
        if self.directory is None:
            return str(path)
        return os.path.relpath(path, self.directory)

    def _host_repositories(self) -> tuple[app_location.HostRepository, ...]:
        if self._repositories is None:
            try:
                self._repositories = app_location.host_repositories(self.environment)
            except (app_location.HostInputError, OSError):
                self._repositories = ()
        return self._repositories

    def _sibling_repository_app(self, directory: Path) -> app_location.AppLocation | None:
        repositories = self._host_repositories()
        if not repositories:
            return None
        return app_location.suggested_runner_app(self.root, directory, repositories)

    def _sibling_manifest_app(self, manifest: Word) -> app_location.AppLocation | None:
        resolved = self._join_known_word(self.directory, manifest)
        if resolved is None or posixpath.basename(resolved) != "Cargo.toml":
            return None
        return self._sibling_repository_app(Path(posixpath.dirname(resolved)))

    def _join_known_word(self, base: str | None, word: Word) -> str | None:
        if not word.dynamic:
            return _join_directory(base, word.text)
        if self.directory is None:
            return None
        for prefix in ("$PWD/", "${PWD}/"):
            if word.text.startswith(prefix):
                rest = word.text[len(prefix):]
                if rest and not any(ch in "$*?[" for ch in rest):
                    return _join_directory(self.directory, rest)
        return None

    def _sibling_reason(self, written_path: str, suggested: app_location.AppLocation) -> str:
        example = app_location.runner_app_example(suggested.path)
        return (
            f"{written_path} points outside the checkout, where a Test Worker Pool runner does not "
            f"mount sibling repositories. Configured asset repositories are linked below "
            f"{app_location.REPOSITORIES_DIRECTORY}/ in the runner checkout: use {suggested.path} "
            f"(for example: {example})."
        )

    def _make_sibling_repository_app(
        self, prefix: list[Word], program_word: Word, arg_words: list[Word]
    ) -> Refusal | None:
        """Refuse `make -C ../<repo>/<app>` (or `cd ../<repo>/<app> && make …`)
        when it points outside the checkout to a configured repository app."""

        directory = self.directory
        dir_spans: list[tuple[int, int, str, str]] = []
        has_seeddesk_root = any(word.text.partition("=")[0] == "SEEDDESK_ROOT" for word in prefix)
        options_ended = False
        first_non_option: int | None = None
        index = 0
        while index < len(arg_words):
            word = arg_words[index]
            if not options_ended and not word.dynamic and word.text == "--":
                options_ended = True
                if first_non_option is None:
                    first_non_option = index
                index += 1
                continue
            if not options_ended and word.dynamic:
                if word.text.startswith(("--directory=", "-C=")):
                    option, _, value = word.text.partition("=")
                    directory = self._join_known_word(directory, Word(value, True))
                    dir_spans.append((index, index + 1, option + "=", value))
                    index += 1
                    continue
                if word.text.startswith("-C") and len(word.text) > 2:
                    attached = word.text[2:]
                    directory = self._join_known_word(directory, Word(attached, True))
                    dir_spans.append((index, index + 1, "-C", attached))
                    index += 1
                    continue
                if (match := MAKE_ASSIGNMENT.match(word.text)):
                    if first_non_option is None:
                        first_non_option = index
                    if match.group(1) == "SEEDDESK_ROOT":
                        has_seeddesk_root = True
                    index += 1
                    continue
                return None
            if not options_ended and word.text.startswith("-") and word.text != "-":
                argument = word.text
                option, equals, value = argument.partition("=")
                if option in ("-h", "--help", "-v", "--version"):
                    return None
                if equals:
                    if option in ("-C", "--directory"):
                        directory = _join_directory(directory, value)
                        dir_spans.append((index, index + 1, option + "=", value))
                    elif option not in MAKE_VALUE_FLAGS | MAKE_OPTIONAL_VALUE_FLAGS:
                        return None
                    index += 1
                    continue
                if len(argument) > 2 and argument[:2] in ("-C", "-f", "-I", "-o", "-W", "-E", "-j", "-l", "-O"):
                    flag, attached = argument[:2], argument[2:]
                    if flag == "-C":
                        directory = _join_directory(directory, attached)
                        dir_spans.append((index, index + 1, "-C", attached))
                    index += 1
                    continue
                if argument in MAKE_VALUE_FLAGS:
                    if index + 1 >= len(arg_words):
                        return None
                    value_word = arg_words[index + 1]
                    if argument in ("-C", "--directory"):
                        directory = self._join_known_word(directory, value_word)
                        dir_spans.append((index, index + 2, argument, value_word.text))
                    index += 2
                    continue
                if argument in MAKE_OPTIONAL_VALUE_FLAGS:
                    if argument in ("-j", "--jobs", "-l", "--load-average") \
                            and index + 1 < len(arg_words) and not arg_words[index + 1].dynamic \
                            and re.fullmatch(r"[0-9]+(?:\.[0-9]+)?", arg_words[index + 1].text):
                        index += 2
                    else:
                        index += 1
                    continue
                if argument in MAKE_NO_VALUE_FLAGS | MAKE_DRY_RUN_FLAGS:
                    index += 1
                    continue
                if not argument.startswith("--") and len(argument) > 2 \
                        and all(f"-{ch}" in MAKE_NO_VALUE_FLAGS | MAKE_DRY_RUN_FLAGS for ch in argument[1:]):
                    if any(f"-{ch}" in ("-h", "-v") for ch in argument[1:]):
                        return None
                    index += 1
                    continue
                return None
            if first_non_option is None:
                first_non_option = index
            if (match := MAKE_ASSIGNMENT.match(word.text)) and match.group(1) == "SEEDDESK_ROOT":
                has_seeddesk_root = True
            index += 1
        if directory is None:
            return None
        suggested = self._sibling_repository_app(Path(directory))
        if suggested is None:
            return None
        shown = _join_words(prefix, [program_word, *arg_words])
        written_path = dir_spans[0][3] if len(dir_spans) == 1 else directory
        instead: str | None = None
        if dir_spans and (has_seeddesk_root or self.directory == str(self.root)):
            runner_dir = self._relative(self.root / suggested.path)
            first_start, first_end, form, _ = dir_spans[0]
            dropped = {pos for start, end, _, _ in dir_spans[1:] for pos in range(start, end)}
            rewritten: list[Word | str] = []
            insert_at = first_non_option if first_non_option is not None else len(arg_words)
            inserted_root = has_seeddesk_root
            pos = 0
            while pos < len(arg_words):
                if not inserted_root and pos >= insert_at:
                    rewritten.append(Word("SEEDDESK_ROOT=$PWD", True, 'SEEDDESK_ROOT="$PWD"'))
                    inserted_root = True
                if pos == first_start:
                    if form == "--directory=":
                        rewritten.append(f"--directory={runner_dir}")
                    elif form == "--directory":
                        rewritten.extend(("--directory", runner_dir))
                    else:
                        rewritten.extend(("-C", runner_dir))
                    pos = first_end
                    continue
                if pos in dropped:
                    pos += 1
                    continue
                rewritten.append(arg_words[pos])
                pos += 1
            if not inserted_root:
                rewritten.append(Word("SEEDDESK_ROOT=$PWD", True, 'SEEDDESK_ROOT="$PWD"'))
            instead = _join_words(prefix, [program_word, *rewritten])
        return Refusal(shown, self._sibling_reason(written_path, suggested), instead)

    def _cargo_sibling_repository_app(
        self, prefix: list[Word], program_word: Word, arg_words: list[Word]
    ) -> Refusal | None:
        """Refuse `scripts/cargo.sh` naming a configured repository app outside
        the checkout (via `--manifest-path` or `--app-directory`)."""

        manifest_opt: tuple[int, Word] | None = None
        app_dir_opt: tuple[int, Word] | None = None
        index = 0
        while index < len(arg_words):
            word = arg_words[index]
            if word.dynamic:
                break
            argument = word.text
            if argument in CARGO_VALUE_OPTIONS:
                if index + 1 >= len(arg_words):
                    return None
                if argument == "--manifest-path":
                    manifest_opt = (index + 1, arg_words[index + 1])
                elif argument == "--app-directory":
                    app_dir_opt = (index + 1, arg_words[index + 1])
                index += 2
            elif argument in CARGO_FLAG_OPTIONS:
                index += 1
            elif argument == "--":
                index += 1
                break
            else:
                break
        if app_dir_opt is not None:
            value_index, value_word = app_dir_opt
            resolved = self._join_known_word(self.directory, value_word)
            if resolved is not None:
                suggested = self._sibling_repository_app(Path(resolved))
                if suggested is not None:
                    shown = _join_words(prefix, [program_word, *arg_words])
                    rewritten: list[Word | str] = list(arg_words)
                    rewritten[value_index] = self._relative(self.root / suggested.path)
                    instead = _join_words(prefix, [program_word, *rewritten])
                    return Refusal(shown, self._sibling_reason(value_word.text, suggested), instead)
        if manifest_opt is not None:
            value_index, value_word = manifest_opt
            suggested = self._sibling_manifest_app(value_word)
            if suggested is not None:
                shown = _join_words(prefix, [program_word, *arg_words])
                rewritten = list(arg_words)
                rewritten[value_index] = self._relative(self.root / suggested.path / "Cargo.toml")
                instead = _join_words(prefix, [program_word, *rewritten])
                return Refusal(shown, self._sibling_reason(value_word.text, suggested), instead)
        return None

    def _cargo(self, shown: str, prefix: list[str], program: str, arguments: list[str]) -> list[Refusal]:
        options, manifest, has_app_directory, index = _parse_cargo_options(arguments)
        if has_app_directory or index < 0 or index >= len(arguments):
            return []
        command, rest = arguments[index], arguments[index + 1:]
        if command not in CARGO_COMMANDS:
            reason = f"Unsupported trusted Cargo command: {command}"
            name, equals, value = command.partition("=")
            if not (equals and name in CARGO_VALUE_OPTIONS and rest):
                return [Refusal(shown, reason)]
            reason += f". scripts/cargo.sh takes its own {name} as two words, before the Cargo command."
            if name == "--app-directory":
                resolved = self._join_known_word(self.directory, Word(value, False))
                suggested = self._sibling_repository_app(Path(resolved)) if resolved is not None else None
                if suggested is not None:
                    reason += " " + self._sibling_reason(value, suggested)
                    value = self._relative(self.root / suggested.path)
                instead = _join(prefix, [program] + options + [name, value] + rest)
                return [Refusal(shown, reason, instead)]
            if name == "--manifest-path":
                suggested = self._sibling_manifest_app(Word(value, False))
                if suggested is not None:
                    reason += " " + self._sibling_reason(value, suggested)
                    value = self._relative(self.root / suggested.path / "Cargo.toml")
            more_options, later_manifest, rest_app_directory, next_index = _parse_cargo_options(rest)
            if rest_app_directory or next_index < 0 or next_index >= len(rest):
                return [Refusal(shown, reason)]
            actual_command, actual_rest = rest[next_index], rest[next_index + 1:]
            if actual_command not in CARGO_COMMANDS:
                return [Refusal(shown, reason)]
            combined_options = options + [name, value] + more_options
            effective_manifest = later_manifest if later_manifest is not None else (
                value if name == "--manifest-path" else manifest
            )
            if effective_manifest is not None:
                manifest_refusal = self._validate_manifest(effective_manifest, actual_command, prefix)
                if manifest_refusal is not None:
                    return [self._manifest_refusal_response(
                        shown, prefix, program, combined_options, actual_command, actual_rest,
                        manifest_refusal, lead_reason=reason,
                    )]
            return [self._refine_cargo_suggestion(
                shown, prefix, program, combined_options, effective_manifest, actual_command, actual_rest, reason
            )]
        if command in CARGO_MANIFEST_COMMANDS:
            refusal = self._late_manifest(shown, prefix, program, options, manifest, command, rest)
            if refusal is not None:
                return [refusal]
        if manifest is not None:
            manifest_refusal = self._validate_manifest(manifest, command, prefix)
            if manifest_refusal is not None:
                return [self._manifest_refusal_response(
                    shown, prefix, program, options, command, rest, manifest_refusal,
                )]
        if command == "lock" and "--check" not in rest:
            if "--all" in rest:
                self._locked_all = True
            elif manifest is not None and (manifest_str := self._manifest_string(manifest)) is not None:
                self._locked_manifests.add(manifest_str)
        if command == "test":
            found = self._cargo_test(shown, prefix, program, options, manifest, rest)
            return found or self._headless(shown, prefix, program, options, manifest, rest)
        return []

    def _late_manifest(self, shown: str, prefix: list[str], program: str, options: list[str],
                       manifest: str | None, command: str, rest: list[str]) -> Refusal | None:
        cargo_arguments = rest[:rest.index("--")] if "--" in rest else rest
        late = [index for index, argument in enumerate(cargo_arguments)
                if argument == "--manifest-path" or argument.startswith("--manifest-path=")]
        if not late:
            return None
        base_reason = (
            "scripts/cargo.sh hands Cargo the manifest itself, so Cargo refuses another "
            "--manifest-path after the Cargo command (\"the argument '--manifest-path <PATH>' "
            "cannot be used multiple times\")."
        )
        first = late[0]
        if manifest is not None or len(late) != 1:
            return Refusal(shown, f"{base_reason} Give it before the command.")
        if cargo_arguments[first] == "--manifest-path":
            if first + 1 >= len(cargo_arguments):
                return Refusal(shown, f"{base_reason} Give it before the command.")
            path = cargo_arguments[first + 1]
            remaining = rest[:first] + rest[first + 2:]
        else:
            path = cargo_arguments[first].partition("=")[2]
            remaining = rest[:first] + rest[first + 1:]
        suggested = self._sibling_manifest_app(Word(path, False))
        if suggested is not None:
            base_reason += " " + self._sibling_reason(path, suggested)
            path = self._relative(self.root / suggested.path / "Cargo.toml")
        manifest_refusal = self._validate_manifest(path, command, prefix)
        if manifest_refusal is not None:
            return self._manifest_refusal_response(
                shown, prefix, program, options, command, remaining, manifest_refusal,
                lead_reason=base_reason,
            )
        reason = f"{base_reason} Give it before the command."
        return self._refine_cargo_suggestion(
            shown, prefix, program, options + ["--manifest-path", path], path, command, remaining, reason,
        )

    def _manifest_string(self, manifest: str) -> str | None:
        """The exact manifest string `scripts/cargo.sh` matches in its `case`
        block, or `None` once the working directory is unknown."""

        if self.directory is None:
            return None
        if manifest.startswith("/"):
            return manifest
        return f"{self.directory}/{manifest.removeprefix('./')}"

    def _cargo_environment(self, prefix: list[str]) -> tuple[Mapping[str, str] | None, bool]:
        override: str | None = None
        for word in prefix:
            name, equals, value = word.partition("=")
            if equals and name == app_location.HOST_REPOSITORIES_ENVIRONMENT:
                override = value
        if override is None:
            return self.environment, False
        base = dict(os.environ if self.environment is None else self.environment)
        base[app_location.HOST_REPOSITORIES_ENVIRONMENT] = override
        return base, True

    def _root_workspace_members(self) -> dict[str, Path]:
        if self._workspace_members is not None:
            return self._workspace_members
        members_map: dict[str, Path] = {}
        root_manifest = self.root / "Cargo.toml"
        try:
            if not root_manifest.is_symlink() and root_manifest.is_file():
                document = tomllib.loads(root_manifest.read_text(encoding="utf-8"))
            else:
                document = {}
        except (OSError, ValueError):
            document = {}
        workspace = document.get("workspace")
        if isinstance(workspace, dict):
            excluded: set[str] = set()
            raw_exclude = workspace.get("exclude")
            if isinstance(raw_exclude, list):
                for entry in raw_exclude:
                    if not isinstance(entry, str) or entry.startswith("/") or ".." in entry.split("/"):
                        continue
                    if any(ch in "*?[" for ch in entry):
                        for candidate in self.root.glob(entry):
                            excluded.add(posixpath.normpath(str(candidate)))
                    else:
                        excluded.add(posixpath.normpath(str(self.root / entry)))
            raw_members = workspace.get("members")
            if isinstance(raw_members, list):
                root_dir = posixpath.normpath(str(self.root))
                for entry in raw_members:
                    if not isinstance(entry, str) or entry.startswith("/") or ".." in entry.split("/"):
                        continue
                    if any(ch in "*?[" for ch in entry):
                        directories = sorted(path for path in self.root.glob(entry) if path.is_dir())
                    else:
                        directories = [self.root / entry]
                    for directory in directories:
                        normalized_dir = posixpath.normpath(str(directory))
                        if normalized_dir == root_dir or normalized_dir in excluded:
                            continue
                        member_manifest = f"{normalized_dir}/Cargo.toml"
                        members_map[member_manifest] = Path(member_manifest)
        self._workspace_members = members_map
        return members_map

    def _workspace_member_package(self, manifest_str: str) -> str | None:
        normalized = posixpath.normpath(manifest_str)
        member_path = self._root_workspace_members().get(normalized)
        if member_path is None or member_path.is_symlink() or not member_path.is_file():
            return None
        try:
            document = tomllib.loads(member_path.read_text(encoding="utf-8"))
        except (OSError, ValueError):
            return None
        package = document.get("package")
        name = package.get("name") if isinstance(package, dict) else None
        return name if isinstance(name, str) and name else None

    def _validate_manifest(
        self, manifest: str, command: str, prefix: list[str]
    ) -> _ManifestRefusal | None:
        """Mirror `scripts/cargo.sh`'s manifest trust rule. Returns `None` when
        the manifest is accepted or cannot be judged statically."""

        manifest_str = self._manifest_string(manifest)
        if manifest_str is None:
            return None
        root_str = str(self.root)
        apps_prefix = f"{root_str}/{app_location.APPS_DIRECTORY}/"
        footage_prefix = f"{root_str}/target/footage-changes/"
        shared_prefix = f"{root_str}/crates/apps/"
        host_prefix = f"{root_str}/host/"
        cargo_suffix = "/Cargo.toml"

        if manifest_str == f"{root_str}/Cargo.toml":
            path = Path(manifest_str)
            if path.is_symlink() or not path.is_file():
                return _ManifestRefusal(f"The trusted Cargo manifest must be a real regular file: {manifest_str}")
            return None

        if manifest_str == f"{root_str}/root/Cargo.toml" or (
            manifest_str.startswith(host_prefix)
            and manifest_str.endswith(cargo_suffix)
            and len(manifest_str) >= len(host_prefix) + len(cargo_suffix)
        ):
            path = Path(manifest_str)
            try:
                program = native_programs.for_manifest(self.root, path)
            except (ValueError, OSError) as error:
                return _ManifestRefusal(f"Native program refused: {error}")
            if program is None:
                return _ManifestRefusal("Native program refused: this manifest is not a declared native program")
            if path.is_symlink() or not path.is_file():
                return _ManifestRefusal(f"The trusted Cargo manifest must be a real regular file: {manifest_str}")
            return None

        if (
            manifest_str.startswith(apps_prefix)
            and manifest_str.endswith(cargo_suffix)
            and len(manifest_str) >= len(apps_prefix) + len(cargo_suffix)
        ):
            app_directory = manifest_str[len(apps_prefix):-len(cargo_suffix)]
            if not app_directory or "/" in app_directory:
                return _ManifestRefusal(
                    f"A trusted app Cargo manifest must stand directly below "
                    f"{app_location.APPS_DIRECTORY}/: {manifest_str}"
                )
            directory_path = self.root / app_location.APPS_DIRECTORY / app_directory
            if directory_path.is_symlink() or not directory_path.is_dir():
                return _ManifestRefusal(
                    f"A trusted app package directory must be a real directory: {directory_path}"
                )
            path = Path(manifest_str)
            if path.is_symlink() or not path.is_file():
                return _ManifestRefusal(f"The trusted Cargo manifest must be a real regular file: {manifest_str}")
            return None

        if (
            manifest_str.startswith(footage_prefix)
            and manifest_str.endswith(cargo_suffix)
            and len(manifest_str) >= len(footage_prefix) + len(cargo_suffix)
        ):
            if command != CARGO_FOOTAGE_COMMAND:
                return _ManifestRefusal(f"A footage change of an app is only built: {manifest_str}")
            footage_directory = manifest_str[len(footage_prefix):-len(cargo_suffix)]
            if not footage_directory or "/" in footage_directory:
                return _ManifestRefusal(
                    f"A footage change of an app must stand directly below target/footage-changes/: {manifest_str}"
                )
            # target/ is untracked and may be populated earlier in the focused line.
            return None

        if (
            manifest_str.startswith(shared_prefix)
            and manifest_str.endswith(cargo_suffix)
            and len(manifest_str) >= len(shared_prefix) + len(cargo_suffix)
        ):
            if command not in CARGO_SHARED_APP_COMMANDS:
                return _ManifestRefusal(
                    "A shared application crate manifest may only be used for formatting, checked "
                    f"dependency metadata, its own lockfile, its locked tests, or Clippy: {manifest_str}"
                )
            path = Path(manifest_str)
            try:
                resolved = path.resolve(strict=True)
            except OSError:
                return _ManifestRefusal(f"A shared application crate manifest is unavailable: {manifest_str}")
            if str(resolved) != manifest_str or path.is_symlink() or not path.is_file():
                return _ManifestRefusal(
                    f"A shared application crate manifest must be a real canonical file below "
                    f"{root_str}/crates/apps: {manifest_str}"
                )
            if (
                command in CARGO_SHARED_APP_LOCKED_COMMANDS
                and not self._locked_all
                and manifest_str not in self._locked_manifests
            ):
                lockfile = path.with_name("Cargo.lock")
                if lockfile.is_symlink() or not lockfile.is_file():
                    relative = self._relative(path)
                    return _ManifestRefusal(
                        "A shared package's own tests or Clippy need its own regular lockfile. "
                        f"Write it with: ./scripts/cargo.sh --manifest-path {relative} lock"
                    )
            return None

        if manifest_str.endswith(cargo_suffix):
            environment, env_overridden = self._cargo_environment(prefix)
            try:
                location, _settings = app_location.admitted_repository_app(
                    self.root, Path(posixpath.dirname(manifest_str)), environment=environment,
                )
            except (app_location.HostInputError, OSError):
                if env_overridden and environment is not None:
                    override_path = environment.get(app_location.HOST_REPOSITORIES_ENVIRONMENT, "")
                    if override_path and not Path(override_path).exists():
                        return None
            else:
                actual_manifest = location.directory / "Cargo.toml"
                if actual_manifest.is_symlink() or not actual_manifest.is_file():
                    return _ManifestRefusal(f"The trusted Cargo manifest must be a real regular file: {manifest_str}")
                return None

        reason = (
            f"The trusted Cargo manifest must be SeedDesk's root manifest or one direct repository app: "
            f"{manifest_str}"
        )
        package = self._workspace_member_package(manifest_str)
        if package is not None:
            return _ManifestRefusal(
                f"{reason}. {manifest} is a member of SeedDesk's root workspace (package {package}).",
                workspace_package=package,
                omit_manifest=True,
            )
        root_manifest = self.root / "Cargo.toml"
        if (
            posixpath.normpath(manifest_str) == f"{root_str}/Cargo.toml"
            and not root_manifest.is_symlink()
            and root_manifest.is_file()
        ):
            return _ManifestRefusal(f"{reason}.", omit_manifest=True)
        return _ManifestRefusal(reason)

    def _manifest_refusal_response(
        self,
        shown: str,
        prefix: list[str],
        program: str,
        options: list[str],
        command: str,
        rest: list[str],
        manifest_refusal: _ManifestRefusal,
        *,
        lead_reason: str | None = None,
    ) -> Refusal:
        reason = manifest_refusal.reason
        if not manifest_refusal.omit_manifest:
            full_reason = f"{lead_reason} {reason}" if lead_reason else reason
            return Refusal(shown, full_reason)
        cargo_arguments = rest[:rest.index("--")] if "--" in rest else rest
        add_package = (
            manifest_refusal.workspace_package is not None
            and command in CARGO_PACKAGE_COMMANDS
            and not _has_package_selector(cargo_arguments)
        )
        if add_package and manifest_refusal.workspace_package is not None:
            reason += (
                f" Omit --manifest-path and select package {manifest_refusal.workspace_package} "
                f"with -p {manifest_refusal.workspace_package}."
            )
        else:
            reason += " Omit --manifest-path to use SeedDesk's root manifest."
        full_reason = f"{lead_reason} {reason}" if lead_reason else reason
        clean_options = _without_manifest(options)
        rewritten_rest = (
            ["-p", manifest_refusal.workspace_package, *rest]
            if add_package and manifest_refusal.workspace_package is not None
            else list(rest)
        )
        return self._refine_cargo_suggestion(
            shown, prefix, program, clean_options, None, command, rewritten_rest, full_reason,
        )

    def _refine_cargo_suggestion(
        self,
        shown: str,
        prefix: list[str],
        program: str,
        options: list[str],
        manifest: str | None,
        command: str,
        rest: list[str],
        reason: str,
    ) -> Refusal:
        """Ensure a rewritten `scripts/cargo.sh` suggestion itself satisfies
        all remaining Cargo admission rules."""

        if command in CARGO_MANIFEST_COMMANDS:
            cargo_arguments = rest[:rest.index("--")] if "--" in rest else rest
            if any(arg == "--manifest-path" or arg.startswith("--manifest-path=") for arg in cargo_arguments):
                return Refusal(shown, reason)
        if command == "test":
            extra = self._cargo_test(shown, prefix, program, options, manifest, rest)
            if not extra:
                extra = self._headless(shown, prefix, program, options, manifest, rest)
            if extra:
                return Refusal(shown, f"{reason} {extra[0].reason}", extra[0].instead)
        instead = _join(prefix, [program] + options + [command] + rest)
        return Refusal(shown, reason, instead)

    def _manifest(self, manifest: str | None) -> Path | None:
        """The manifest scripts/cargo.sh would read, as it spells it."""

        if manifest is None:
            return self.root / "Cargo.toml"
        if manifest.startswith("/"):
            return Path(manifest)
        if self.directory is None:
            return None
        return Path(f"{self.directory}/{manifest.removeprefix('./')}")

    def _test_scope(self, manifest: Path, arguments: list[str]) -> str | None:

        try:
            app_api.test_manifest(self.root, manifest, arguments)
        except (app_api.InterfaceError, OSError) as error:
            return f"SeedDesk's app interface: {error}"
        return None

    def _cargo_test(self, shown: str, prefix: list[str], program: str, options: list[str],
                    manifest: str | None, rest: list[str]) -> list[Refusal]:
        path = self._manifest(manifest)
        if path is None:
            return []
        reason = self._test_scope(path, rest)
        if reason is None:
            return []
        return [Refusal(shown, reason, self._split(prefix, program, options, path, rest))]

    def _split(self, prefix: list[str], program: str, options: list[str], manifest: Path,
               rest: list[str]) -> str | None:
        """One command per shared package and one for the rest, when each
        of them passes the rule the original failed."""

        separator = rest.index("--") if "--" in rest else len(rest)
        selection, trailing = rest[:separator], rest[separator:]
        packages: list[str] = []
        others: list[str] = []
        index = 0
        while index < len(selection):
            argument = selection[index]
            if argument in ("-p", "--package") and index + 1 < len(selection):
                packages.append(selection[index + 1])
                index += 2
                continue
            if argument in ("--workspace", "--all"):
                return None
            if argument.startswith("--package="):
                packages.append(argument.partition("=")[2])
            elif argument.startswith("-p") and len(argument) > 2:
                packages.append(argument[2:])
            else:
                others.append(argument)
            index += 1
        shared: list[tuple[str, Path]] = []
        plain: list[str] = []
        for package in packages:
            try:
                own = app_api.standalone_test_manifest(self.root, package)
            except (app_api.InterfaceError, OSError):
                return None
            if own is None:
                plain.append(package)
            else:
                shared.append((package, own))
        if not shared or len(packages) < 2:
            return None
        features = any(argument in CARGO_FEATURE_OPTIONS or argument.startswith(("--features=", "-F"))
                       for argument in others)
        lines: list[str] = []
        if plain:
            selected = [word for package in plain for word in ("-p", package)]
            if self._test_scope(manifest, selected + others + trailing) is not None:
                return None
            lines.append(_join(prefix, [program] + options + ["test"] + selected + others + trailing))
        for package, own in shared:
            scope = list(options)
            scope_manifest = manifest
            if features and manifest != own:
                scope = _without_manifest(options) + ["--manifest-path", self._relative(own)]
                scope_manifest = own
            arguments = ["-p", package] + others + trailing
            if self._test_scope(scope_manifest, arguments) is not None:
                return None
            lines.append(_join(prefix, [program] + scope + ["test"] + arguments))
        return " && ".join(lines)

    def _headless(self, shown: str, prefix: list[str], program: str, options: list[str],
                  manifest: str | None, rest: list[str]) -> list[Refusal]:
        """Refuse HeadlessSession scenarios selected without the generation
        they run, offering scripts/headless_test.py for them."""

        if self.generation_built or "--" not in rest:
            return []
        separator = rest.index("--")
        selection, libtest = rest[:separator], rest[separator + 1:]
        if HEADLESS_PACKAGE not in self._test_packages(manifest, selection):
            return []
        headless: list[str] = []
        # What the line keeps for its other tests, and the libtest options
        # the helper is given for the HeadlessSession ones.
        kept: list[str] = []
        passed: list[str] = []
        others = False
        index = 0
        while index < len(libtest):
            argument = libtest[index]
            if argument in LIBTEST_VALUE_OPTIONS:
                kept.extend(libtest[index:index + 2])
                passed.extend(libtest[index:index + 2])
                index += 2
                continue
            index += 1
            if argument.startswith("-"):
                kept.append(argument)
                if argument != "--exact":
                    passed.append(argument)
            elif HEADLESS_FILTER.search(argument):
                headless.append(argument)
            else:
                others = True
                kept.append(argument)
        if not headless:
            return []
        helper = posixpath.relpath(str(self.root / HEADLESS_HELPER), self.directory) \
            if self.directory is not None else HEADLESS_HELPER
        interpreter = [word for word in prefix if PYTHON.fullmatch(os.path.basename(word))][:1] or ["python3"]
        helper_line = shlex.join(interpreter + ["-B", helper] + headless + (["--", *passed] if passed else []))
        lines = [_join(prefix, [program] + options + ["test"] + selection + ["--"] + kept)] if others else []
        reason = ("HeadlessSession tests (compositor::headless) run the fault-injection build of the desktop "
                  "generation (.artifacts/fault-target/release/seeddesk-desktop) and SeedDesk's Xwayland, which "
                  "nothing earlier in this line builds: where the runner has none, each fails after the whole "
                  "compile, and one left by an earlier run need not match this source. "
                  f"{HEADLESS_HELPER} builds both and runs the named tests.")
        return [Refusal(shown, reason, " && ".join(lines + [helper_line]))]

    def _test_packages(self, manifest: str | None, selection: list[str]) -> set[str]:
        """The packages a `cargo test` selection names, or the manifest's own
        package when it names none; `*` for the whole workspace."""

        packages: set[str] = set()
        index = 0
        while index < len(selection):
            argument = selection[index]
            if argument in ("-p", "--package") and index + 1 < len(selection):
                packages.add(selection[index + 1])
                index += 2
                continue
            if argument in ("--workspace", "--all"):
                return {HEADLESS_PACKAGE}
            if argument.startswith("--package="):
                packages.add(argument.partition("=")[2])
            elif argument.startswith("-p") and len(argument) > 2:
                packages.add(argument[2:])
            index += 1
        if packages:
            return packages
        path = self._manifest(manifest)
        if path is None:
            return set()
        try:
            name = tomllib.loads(path.read_text(encoding="utf-8")).get("package", {}).get("name")
        except (OSError, ValueError):
            return set()
        return {name} if isinstance(name, str) else set()


    def _root_tests(self, shown: str, prefix: list[str], program: str, arguments: list[str]) -> list[Refusal]:
        patterns: list[str] = []
        case: str | None = None
        listing = False
        index = 0
        while index < len(arguments):
            argument = arguments[index]
            if argument == "-h":
                return []
            name, equals, value = argument.partition("=")
            matches = [option for option in RUN_PY_OPTIONS if option.startswith(name)] \
                if name.startswith("--") and len(name) > 2 else []
            if len(matches) != 1:
                # Not an option run.py knows: argparse answers that itself.
                return []
            option = matches[0]
            if option == "--help":
                return []
            if option == "--list":
                if equals:
                    return []
                listing = True
                index += 1
                continue
            if not equals:
                if index + 1 >= len(arguments):
                    return []
                value = arguments[index + 1]
                index += 1
            index += 1
            if option == "--pattern":
                patterns.append(value)
            else:
                case = value
        if case is not None:
            module = case.split(".", 1)[0]
            directory = self.root / ROOT_TESTS
            if not module.startswith("test_") or not module.isidentifier() \
                    or not (directory / (module + ".py")).is_file():
                return [Refusal(shown, "run.py: error: the case must belong to this component's test "
                                       f"directory ({ROOT_TESTS}/test_*.py)")]
            return []
        if listing:
            return []
        selected = [word for pattern in patterns for word in ("--pattern", pattern)]
        runner = posixpath.relpath(str(self.root / ROOT_TEST_RUNNER), self.directory) \
            if self.directory is not None else program
        start = posixpath.relpath(str(self.root / ROOT_TESTS), self.directory) \
            if self.directory is not None else posixpath.dirname(program)
        checkpoint = posixpath.relpath(str(self.root / CHECKPOINT_RUNNER), self.directory) \
            if self.directory is not None else CHECKPOINT_RUNNER
        interpreter = [word for word in prefix if PYTHON.fullmatch(os.path.basename(word))][:1] or ["python3"]
        instead = shlex.join(interpreter + ["-B", checkpoint, "--start-directory", start,
                                            "--process-runner", runner] + selected)
        return [Refusal(
            shown,
            "run.py: error: the outer test runner must select exactly one case. It runs one --case "
            "per call (--list names them); scripts/checkpoint_unittest.py runs every case of its "
            "patterns through it, as the root component test job does.",
            instead)]


    def _check_only_refusal(self, shown: str, direct: str) -> Refusal:
        reason = (
            "Each focused worker starts from a Git snapshot without .artifacts/style-gallery/probe/. "
            "CHECK_ONLY=1 compiles and renders nothing: run it directly in your checkout "
            f"(without make focused) on the probe gallery exported by THEME=probe: `{direct}`. "
            "THEME=probe already runs the colour check, so rechecking is only needed after editing "
            "scripts/style_gallery_content.json or crates/seeddesk-appearance/themes/original.json."
        )
        return Refusal(shown, reason)

    def _style_gallery_make(
        self, shown: str, prefix: list[Word], arguments: list[str]
    ) -> tuple[bool, list[Refusal]]:
        """Handle `make style-gallery`: track THEME=probe renders and refuse
        standalone CHECK_ONLY=1 before it waits in the pool."""

        directory = self.directory
        makefiles: list[str] = []
        goals: list[str] = []
        variables: dict[str, str] = {}
        dynamic_prefix = any(word.dynamic for word in prefix)
        for word in prefix:
            if not word.dynamic and ASSIGNMENT.match(word.text):
                name, _, value = word.text.partition("=")
                variables[name] = value
        options_ended = False
        direct_args: list[str] = []
        index = 0
        while index < len(arguments):
            argument = arguments[index]
            if not options_ended and argument == "--":
                options_ended = True
                index += 1
                continue
            if not options_ended and argument.startswith("-") and argument != "-":
                option, equals, value = argument.partition("=")
                if option in MAKE_DRY_RUN_FLAGS:
                    return True, []
                if equals:
                    if option in ("-C", "--directory"):
                        directory = _join_directory(directory, value)
                    elif option in ("-f", "--file", "--makefile"):
                        makefiles.append(value)
                        direct_args.append(argument)
                    elif option in MAKE_VALUE_FLAGS | MAKE_OPTIONAL_VALUE_FLAGS:
                        direct_args.append(argument)
                    else:
                        return False, []
                    index += 1
                    continue
                if len(argument) > 2 and argument[:2] in ("-C", "-f", "-I", "-o", "-W", "-E", "-j", "-l", "-O"):
                    flag, attached = argument[:2], argument[2:]
                    if flag == "-C":
                        directory = _join_directory(directory, attached)
                    elif flag == "-f":
                        makefiles.append(attached)
                        direct_args.append(argument)
                    else:
                        direct_args.append(argument)
                    index += 1
                    continue
                if argument in MAKE_VALUE_FLAGS:
                    if index + 1 >= len(arguments):
                        return False, []
                    value = arguments[index + 1]
                    if argument in ("-C", "--directory"):
                        directory = _join_directory(directory, value)
                    elif argument in ("-f", "--file", "--makefile"):
                        makefiles.append(value)
                        direct_args.extend((argument, value))
                    else:
                        direct_args.extend((argument, value))
                    index += 2
                    continue
                if argument in MAKE_OPTIONAL_VALUE_FLAGS:
                    direct_args.append(argument)
                    if argument in ("-j", "--jobs", "-l", "--load-average") \
                            and index + 1 < len(arguments) \
                            and re.fullmatch(r"[0-9]+(?:\.[0-9]+)?", arguments[index + 1]):
                        direct_args.append(arguments[index + 1])
                        index += 2
                    else:
                        index += 1
                    continue
                if argument in MAKE_NO_VALUE_FLAGS:
                    direct_args.append(argument)
                    index += 1
                    continue
                if not argument.startswith("--") and len(argument) > 2 \
                        and all(f"-{ch}" in MAKE_NO_VALUE_FLAGS | MAKE_DRY_RUN_FLAGS for ch in argument[1:]):
                    if any(f"-{ch}" in MAKE_DRY_RUN_FLAGS for ch in argument[1:]):
                        return True, []
                    direct_args.append(argument)
                    index += 1
                    continue
                return False, []
            match = MAKE_ASSIGNMENT.match(argument)
            if match:
                name, operator, value = match.group(1), match.group(2), match.group(3)
                if operator != "?=" or name not in variables:
                    variables[name] = value
                direct_args.append(argument)
                index += 1
                continue
            goals.append(argument)
            direct_args.append(argument)
            index += 1

        if "style-gallery" not in goals:
            return False, []
        if directory != str(self.root):
            return True, []
        allowed_makefiles = {str(self.root / "Makefile"), str(self.root / "scripts/account.mk")}
        for makefile in makefiles:
            resolved = _join_directory(directory, makefile)
            if resolved not in allowed_makefiles:
                return False, []
        if dynamic_prefix:
            self.probe_gallery_ready = True
            return True, []
        if not variables.get("CHECK_ONLY"):
            if variables.get("THEME", "").lower() == "probe" and not variables.get("THEME_FILE"):
                self.probe_gallery_ready = True
            return True, []
        if self.probe_gallery_ready:
            return True, []
        direct = shown if self.directory == str(self.root) else _join([word.text for word in prefix], ["make"] + direct_args)
        return True, [self._check_only_refusal(shown, direct)]

    def _style_gallery_script(self, shown: str, prefix: list[str], arguments: list[str]) -> list[Refusal]:
        """Handle `scripts/style_gallery.py`: track `--theme probe` renders and
        refuse standalone `--check-only` before it waits in the pool."""

        check_only = False
        theme: str | None = None
        has_draft_or_candidates = False
        index = 0
        while index < len(arguments):
            argument = arguments[index]
            if argument == "--":
                break
            if argument in ("-h", "--help"):
                return []
            option, equals, value = argument.partition("=")
            if option == "--check-only" or (option.startswith("--check") and "--check-only".startswith(option)):
                if equals:
                    return []
                check_only = True
                index += 1
                continue
            if option in STYLE_GALLERY_VALUE_OPTIONS:
                if not equals:
                    if index + 1 >= len(arguments):
                        return []
                    value = arguments[index + 1]
                    index += 2
                else:
                    index += 1
                if option == "--theme":
                    theme = value
                elif option in ("--theme-file", "--theme-candidates"):
                    has_draft_or_candidates = True
                continue
            index += 1
        if not check_only:
            if theme is not None and theme.lower() == "probe" and not has_draft_or_candidates:
                self.probe_gallery_ready = True
            return []
        if self.probe_gallery_ready:
            return []
        direct = shown if self.directory == str(self.root) else _join(prefix, [STYLE_GALLERY] + arguments)
        return [self._check_only_refusal(shown, direct)]


    def _performance(self, shown: str, prefix: list[str], program: str, arguments: list[str]) -> list[Refusal]:
        """Refuse `--require-quiet-host` in a Test Worker Pool job without an
        explicit `--performance-directory`: pool sandboxes never mount the
        broker's host performance record, so it would refuse at once."""

        if not arguments or arguments[0] not in ("run", "command"):
            return []
        operation, rest = arguments[0], arguments[1:]
        separator = rest.index("--") if "--" in rest else len(rest)
        options, trailing = rest[:separator], rest[separator:]
        require_indices: list[int] = []
        has_exploratory = False
        has_performance_directory = any(word.startswith("SEEDDESK_PERFORMANCE=") for word in prefix)
        index = 0
        while index < len(options):
            argument = options[index]
            if argument in ("-h", "--help"):
                return []
            if argument == "--require-quiet-host":
                require_indices.append(index)
                index += 1
                continue
            if argument == "--exploratory":
                has_exploratory = True
                index += 1
                continue
            if argument == "--performance-directory" or argument.startswith("--performance-directory="):
                has_performance_directory = True
                index += 2 if argument == "--performance-directory" else 1
                continue
            if argument == "--scales":
                index += 1
                while index < len(options) and not options[index].startswith("-"):
                    index += 1
                continue
            if argument in PERFORMANCE_VALUE_OPTIONS:
                index += 2
                continue
            index += 1
        if not require_indices or has_performance_directory:
            return []
        rewritten: list[str] = []
        replaced = has_exploratory
        for position, argument in enumerate(options):
            if position in require_indices:
                if not replaced:
                    rewritten.append("--exploratory")
                    replaced = True
                continue
            rewritten.append(argument)
        instead = _join(prefix, [program, operation] + rewritten + trailing)
        reason = (
            "Test Worker Pool job sandboxes do not mount the broker's host performance record "
            "(SEEDDESK_PERFORMANCE is unset and /var/lib/seeddesk/performance/current.json is absent), "
            "so --require-quiet-host always refuses once placed. Comparable quiet-host measurements "
            "require a quiet host outside a pool job sandbox; pass --exploratory for exploratory "
            "counts or timings in make focused."
        )
        return [Refusal(shown, reason, instead)]


def _join_directory(base: str | None, target: str) -> str | None:
    if not target:
        return None
    if target.startswith("/"):
        return posixpath.normpath(target)
    if base is None:
        return None
    return posixpath.normpath(posixpath.join(base, target))


def _may_populate_probe_gallery(words: list[Word]) -> bool:
    """Whether an otherwise unclassified command could create or unpack
    .artifacts/style-gallery/probe/ earlier in the same focused line."""

    for word in words:
        text = word.text
        if "style-gallery" in text or "style_gallery" in text:
            return True
        if "SEEDDESK_DIAGNOSTIC_INPUTS" in text or "/tmp/seeddesk-diagnostic-inputs" in text:
            return True
        if text in (".artifacts", "./.artifacts", ".artifacts/", "./.artifacts/") \
                or text.endswith(("/.artifacts", "/.artifacts/")):
            return True
    return False


def _join(prefix: list[str], words: list[str]) -> str:
    """A command line the shell splits back into `prefix` and `words`,
    keeping each leading assignment an assignment (`NAME='a b'`)."""

    quoted = [match.group(0) + shlex.quote(word[match.end():])
              if (match := ASSIGNMENT.match(word)) else shlex.quote(word)
              for word in prefix]
    return " ".join(quoted + [shlex.quote(word) for word in words])


def _join_words(prefix: list[Word], words: list[Word | str]) -> str:
    """Format a command line for display or suggestion, keeping raw shell
    syntax for dynamic words (such as `SEEDDESK_ROOT="$PWD"`)."""

    rendered_prefix: list[str] = []
    for word in prefix:
        if word.dynamic and word.raw:
            rendered_prefix.append(word.raw)
        elif (match := ASSIGNMENT.match(word.text)):
            rendered_prefix.append(match.group(0) + shlex.quote(word.text[match.end():]))
        else:
            rendered_prefix.append(shlex.quote(word.text))
    rendered_words: list[str] = []
    for item in words:
        if isinstance(item, Word):
            if item.dynamic and item.raw:
                rendered_words.append(item.raw)
            else:
                rendered_words.append(shlex.quote(item.text))
        else:
            rendered_words.append(shlex.quote(item))
    return " ".join(rendered_prefix + rendered_words)


def _parse_cargo_options(arguments: list[str]) -> tuple[list[str], str | None, bool, int]:
    """Parse `scripts/cargo.sh` options preceding the Cargo command.

    Returns `(options, manifest, has_app_directory, command_index)`. A missing
    option value returns `command_index == -1`.
    """

    options: list[str] = []
    manifest: str | None = None
    has_app_directory = False
    index = 0
    while index < len(arguments):
        argument = arguments[index]
        if argument in CARGO_VALUE_OPTIONS:
            if index + 1 >= len(arguments):
                return options, manifest, has_app_directory, -1
            if argument == "--app-directory":
                has_app_directory = True
            elif argument == "--manifest-path":
                manifest = arguments[index + 1]
            options.extend(arguments[index:index + 2])
            index += 2
        elif argument in CARGO_FLAG_OPTIONS:
            options.append(argument)
            index += 1
        elif argument == "--":
            index += 1
            break
        else:
            break
    return options, manifest, has_app_directory, index


def _has_package_selector(cargo_arguments: list[str]) -> bool:
    return any(
        argument in ("-p", "--package", "--workspace", "--all")
        or argument.startswith("--package=")
        or (argument.startswith("-p") and len(argument) > 2)
        for argument in cargo_arguments
    )


def _without_manifest(options: list[str]) -> list[str]:
    kept: list[str] = []
    index = 0
    while index < len(options):
        if options[index] == "--manifest-path":
            index += 2
            continue
        kept.append(options[index])
        index += 1
    return kept


def _names_an_output(option: str) -> bool:
    return not OUTPUT_OPTION_WORDS.isdisjoint(option.lstrip("-").lower().replace("_", "-").split("-"))


def _input_words(words: list[Word]) -> list[Word]:
    """The words of one command that may name a file it reads, its program included."""

    program = os.path.basename(words[0].text)
    if program in READS_NO_ARGUMENT:
        return [words[0]]
    found: list[Word] = []
    output = False
    for word in words:
        option, equals, value = word.text.partition("=")
        if output:
            output = False
        elif not option.startswith("-"):
            found.append(word)
        elif not equals:
            output = _names_an_output(option)
        elif not _names_an_output(option):
            found.append(Word(value, word.dynamic))
    return found[:-1] if program in WRITES_LAST_ARGUMENT else found


def _commands_until_one_writes(line: str) -> list[list[Word]]:
    """The line's commands up to and including the first that may write a file a later one reads."""

    commands: list[list[Word]] = []
    words: list[Word] = []
    redirected = False
    tokens = iter([*_tokens(line), "\n"])
    for token in tokens:
        if isinstance(token, Word):
            words.append(token)
        elif token == "redirect":
            target = next(tokens)
            redirected |= not (isinstance(target, Word) and (
                target.text in ("/dev/null", "-") or target.text.isdigit()))
        elif words:
            while words and words[0].text in LEADING_RESERVED:
                words = words[1:]
            while words and (words[0].text in ("exec", "env", "/usr/bin/env") or ASSIGNMENT.match(words[0].text)):
                words = words[1:]
            if words and (words[0].dynamic or words[0].text in ("for", "case", "function")):
                return commands
            if words:
                commands.append(words)
                program = os.path.basename(words[0].text)
                if redirected or program not in WRITES_NOTHING | {"cd"}:
                    return commands
            words, redirected = [], False
    return commands


def _ignored_input_refusals(line: Line, text: str, export: str) -> list[Refusal]:
    if any(script in text for script in RUN_IN_THE_CHECKOUT):
        return []
    try:
        commands = _commands_until_one_writes(text)
    except Unparsed:
        return []
    root = str(line.root)
    line.directory = root
    named: dict[str, list[Word]] = {}
    for words in commands:
        if words[0].text == "cd":
            line._change_directory(words[1:])
            continue
        for word in _input_words(words):
            path = line._join_known_word(line.directory, word)
            if path is None or not path.startswith(root + "/"):
                continue
            relative = path[len(root) + 1:]
            if "target" in relative.split("/")[:-1] or relative.startswith(WORKER_OWNED) \
                    or (export and relative.startswith(export + "/")):
                continue
            if os.path.isfile(path):
                named.setdefault(relative, words)
    if not named:
        return []
    try:
        answer = subprocess.run(
            ["/usr/bin/git", "--no-optional-locks", "-C", root, "check-ignore", "-z", "--stdin"],
            input=b"\0".join(os.fsencode(path) for path in named), stdout=subprocess.PIPE,
            stderr=subprocess.DEVNULL, timeout=10, check=False)
    except (OSError, subprocess.SubprocessError):
        return []
    if answer.returncode != 0:
        # 1: none is ignored. Anything else: Git could not say, so the line runs.
        return []
    return [
        Refusal(
            _join_words([], list(named[path])),
            f"{path} is ignored by Git, and git-ignored files are not sent to a gate runner server, so the "
            "command would not find it. Put it in an untracked file Git does not ignore, which is sent along "
            "uncommitted, or send it with INPUTS=.",
        )
        for path in map(os.fsdecode, answer.stdout.split(b"\0")) if path
    ]


def refusals(root: Path, line: str, *, environment: Mapping[str, str] | None = None,
             export: str = "") -> list[Refusal]:
    """Every reason the line would fail at once, in the order it would run."""

    judged = Line(root.resolve(), environment=environment)
    return judged.refusals(line) + _ignored_input_refusals(judged, line, export)


#: make focused EXPORT=FOLDER folder below .artifacts/ returned whole; carried at the head of the
#: command line via scripts/focused.sh, so segments disallow shell-special characters and leading
#: dots.
EXPORT_FOLDER = re.compile(r"\.artifacts(?:/[A-Za-z0-9_][A-Za-z0-9._-]*)+")


def export_refusal(caller: str, export: str) -> str | None:

    if EXPORT_FOLDER.fullmatch(export):
        return None
    return (f"{caller}: this command was not submitted. EXPORT={export} must name one folder below "
            ".artifacts/, such as EXPORT=.artifacts/footage/take-1: letters, digits, '.', '_' and '-' in each "
            "part, no part starting with '.', and nothing else.")


def report(caller: str, found: list[Refusal]) -> str:
    lines = [f"{caller}: this command was not submitted. It would fail once it started, "
             "after its whole wait in the Test Worker Pool:"]
    for refusal in found:
        lines.append(f"  {refusal.command}")
        lines.append(f"    {refusal.reason}")
        if refusal.instead is not None:
            lines.append("    Run instead:")
            lines.append(f"    {refusal.instead}")
    return "\n".join(lines)


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__.split("\n\n", 1)[0])
    parser.add_argument("--root", type=Path, required=True, help="the checkout the line runs in")
    parser.add_argument("--caller", default="make focused", help="the command named in the refusal")
    parser.add_argument("--export", default="", help="the folder below .artifacts/ the result comes back in")
    parser.add_argument("line", nargs=argparse.REMAINDER)
    arguments = parser.parse_args()
    line = arguments.line[1:] if arguments.line[:1] == ["--"] else arguments.line
    if len(line) != 1:
        parser.error("give the command line as one argument after --")
    if arguments.export and (refused := export_refusal(arguments.caller, arguments.export)):
        print(refused, file=sys.stderr)
        return 1
    found = refusals(arguments.root, line[0], export=arguments.export)
    if not found:
        return 0
    print(report(arguments.caller, found), file=sys.stderr)
    return 1


if __name__ == "__main__":
    sys.exit(main())
