"""No test waits for a broker worker's answer itself, and none registers a launch completion past the harness: a
`make tree-check` rule.

The broker hands work that may block to worker threads of its own: a launch's preparation, the registry image
reconciliation and a helper's start run on `seeddesk-launch` workers (`Runtime::launch_worker`), whose answers it
counts in `pending_launch_completions`, and pictures are encoded by the capture encoder (`capture_encoder.occupied()`).
Each answers into a channel the loop reads, whenever the machine runs it, and the broker records the result at that
turn. `HeadlessSession::settle`, which ends every action of the harness, waits for every such answer, so what a test
reads after an action is the broker's whole answer to it. A test that waits for these answers itself is the opt-in
form that settle replaced: each place a test can forget, and a forgotten one judges a launch, an image or a picture at
a moment the worker has not answered yet. The Start menu's Enter in the footage recorder was judged that way, and
`compositor::footage_client_tests::recorded_calculator_helper` found "Enter in the Start menu launched nothing for
Calculator" on a loaded machine while Calculator's launch was still on its worker.

`make tree-check`, which runs first in every gate, the Flake Gate and the flake hunt, runs this check
(`scripts/test_jobs.py check`). `tests/vm/test_worker_answer_check.py` tests it and holds the repository to it.

What it refuses
===============

In the broker's test code (every file `src/compositor.rs` or a file below `src/compositor/` declares as a module under
`#[cfg(test)]`, the modules those declare, and every `#[cfg(test)]` item or block of the other files there):

* a wait whose condition reads the broker's own bookkeeping of its workers' answers (`pending_launch_completions`,
  `registry_images_ready_for_change`, `registry_image_lifecycle`, `capture_encoder.occupied`) or the harness's ledger
  of them (`held_launch_completions`, `worker_answers_owed`): a `wait*(…)` call whose arguments read it, a `while`
  whose condition reads it, or a `loop` or `for` whose body reads it and leaves early (`break`, `return`);
* a call of `register_launch_completion`;
* in headless scenarios, a keyboard or pointer input after publishing sleep preparation without first observing
  the power transition. The service can acknowledge publication before the broker receives the signal.

The two owners are the design, not exceptions to it: `HeadlessSession::settle` waits for the answers, and
`HeadlessSession::hold_launch_completion` registers a completion whose answer the test sends itself, which settle
leaves alone (both in `src/compositor/headless/mod.rs`). A read that is not a wait, such as an assertion that a
completion is still pending, is not refused.

It judges a wait by its shape, not by what it means, so three forms that wait for nothing are refused as
well: a `wait*(…)` whose closure only asserts on the bookkeeping, a `while let … = ….pop()` that drains it,
and a `loop` or `for` that searches it in its body and returns early. Read the bookkeeping before or after
such a form instead. A `for` that reads it only in its header (`for token in ….pending_launch_completions.iter()`)
is not refused, whatever its body does.

What to do instead
==================

Act through the harness, whose every action ends in `settle`, or call `settle` after a direct runtime call. A new kind
of broker worker gets its answer counted in `HeadlessSession::worker_answers_owed`, so settle waits for it everywhere.
A completion the test answers itself is registered with `hold_launch_completion`.

What it cannot see
==================

It reads one file at a time, by its text. It does not see the bookkeeping read through a name of the test's own, a
wait built from a helper defined elsewhere, a module declared under a `cfg` other than plain `test`, nor test code
outside the broker's sources.
"""

from __future__ import annotations

import os
from pathlib import Path, PurePosixPath
import re
import sys
from typing import Iterable, Mapping

if os.fspath(Path(__file__).resolve().parent) not in sys.path:
    sys.path.insert(0, os.fspath(Path(__file__).resolve().parent))
from sleep_check import rust_tokens  # noqa: E402
from tree_check_rule import TreeCheckRule, rust_function_bodies  # noqa: E402

#: The harness file whose two functions own the waits and the registrations.
HARNESS = "src/compositor/headless/mod.rs"
WAIT_OWNER = "settle"
REGISTRATION_OWNER = "hold_launch_completion"

WAIT_RULE = ("a broker worker answers whenever the machine runs it, and HeadlessSession::settle, which ends every "
             "action of the harness, already waits for every answer the broker's workers owe: act through the harness "
             "or call settle, and count a new kind of worker in HeadlessSession::worker_answers_owed, rather than "
             "waiting on the broker's bookkeeping of its workers in a test")
REGISTRATION_RULE = ("a launch completion a test registers past the harness looks to settle like a worker's answer "
                     "still owed: register it with HeadlessSession::hold_launch_completion, which settle leaves to "
                     "the test")

_BOOKKEEPING = re.compile(r"\b(?:pending_launch_completions|registry_images_ready_for_change|registry_image_lifecycle"
                          r"|held_launch_completions|worker_answers_owed)\b|\bcapture_encoder\s*\.\s*occupied\b")
_REGISTRATION = re.compile(r"\bregister_launch_completion\b(?=\s*(?:::\s*<[^;{}]*?>\s*)?\()")
_WAIT_CALL = re.compile(r"\bwait\w*\s*(?:::\s*<[^;{}]*?>\s*)?\(")
#: A loop: `while`, `loop`, or a `for` with its `in` (not an `impl … for` or a `for<'a>` bound).
_LOOP = re.compile(r"\b(while|loop|for)\b")
_FOR_LOOP = re.compile(r"[^{};]*\bin\b")
_EARLY_EXIT = re.compile(r"\b(?:break|return)\b")
_TEST_GATE = re.compile(r"#\[\s*cfg\s*\(\s*(?:test|all\s*\(\s*test\b[^\]]*\))\s*\)\s*\]")
_ATTRIBUTE = re.compile(r"#!?\[")
_DECLARATION = re.compile(r"\bmod\s+(\w+)\s*;")
_PATH = re.compile(r'#\[\s*path\s*=\s*"([^"]+)"\s*\]')


def scanned(paths: Iterable[str]) -> list[str]:
    """The broker's Rust sources: `src/compositor.rs` and every Rust file below `src/compositor/`."""
    return [path for path in paths
            if path == "src/compositor.rs" or (path.startswith("src/compositor/") and path.endswith(".rs"))]


def _closing(code: str, opening: int) -> int:
    """The offset of the bracket that closes the one at `opening`, or the end of the code."""
    pairs = {"(": ")", "[": "]", "{": "}"}
    stack = [pairs[code[opening]]]
    at = opening + 1
    while at < len(code) and stack:
        character = code[at]
        if character in pairs:
            stack.append(pairs[character])
        elif character in ")]}":
            stack.pop()
        at += 1
    return at - 1


def _attributes_end(code: str, at: int) -> int:
    """Past every attribute that starts at or after `at` (with the space between them)."""
    while True:
        while at < len(code) and code[at].isspace():
            at += 1
        attribute = _ATTRIBUTE.match(code, at)
        if attribute is None:
            return at
        at = _closing(code, attribute.end() - 1) + 1


def _item_end(code: str, at: int) -> int:
    """The end of the item, statement or field that starts at `at`: its first `;` or `,` outside brackets, the end of
    its first block, or the bracket that closes what holds it."""
    depth = 0
    while at < len(code):
        character = code[at]
        if character in "([":
            depth += 1
        elif character in ")]":
            if depth == 0:
                return at
            depth -= 1
        elif character == "}" and depth == 0:
            return at
        elif character == "{" and depth == 0:
            return _closing(code, at)
        elif character in ";," and depth == 0:
            return at
        at += 1
    return at


def _test_spans(code: str) -> list[tuple[int, int]]:
    """The (start, end) offsets of every item or block a `#[cfg(test)]` gates."""
    return [(gate.start(), _item_end(code, _attributes_end(code, gate.end()))) for gate in _TEST_GATE.finditer(code)]


def _declared(path: str, source: str) -> list[tuple[bool, list[str]]]:
    """Every out-of-line module `path` declares, as (whether `#[cfg(test)]` gates it, the files it may be read from)."""
    code, literals, _comments = rust_tokens(source)
    spans = _test_spans(code)
    directory = PurePosixPath(path).parent
    own = PurePosixPath(path)
    beside = directory if own.name in ("mod.rs", "lib.rs", "main.rs") else directory / own.stem
    lines = source.split("\n")
    declared = []
    for declaration in _DECLARATION.finditer(code):
        start = declaration.start()
        gated = any(begin <= start <= end for begin, end in spans)
        # The attribute lines directly above the declaration, read from the source: `#[path]` names a literal.
        line = code.count("\n", 0, start)
        attributes = []
        above = line - 1
        while above >= 0 and lines[above].strip().startswith(("#[", "//")):
            attributes.append(lines[above])
            above -= 1
        attributes.append(lines[line][:len(lines[line]) - len(lines[line].lstrip())] + lines[line].strip())
        named = _PATH.search("\n".join(attributes))
        name = declaration.group(1)
        if named:
            candidates = [os.path.normpath(os.fspath(directory / named.group(1)))]
        else:
            candidates = [os.fspath(beside / f"{name}.rs"), os.fspath(beside / name / "mod.rs")]
        declared.append((gated, candidates))
    return declared


def settle(contents: Mapping[str, bytes]) -> dict:
    """What `findings` needs of the other files: every file that is wholly test code, because a `#[cfg(test)]`
    declaration (or a module of such a file) reads it."""
    modules = {}
    for path, content in contents.items():
        try:
            modules[path] = _declared(path, content.decode("utf-8"))
        except UnicodeDecodeError:
            modules[path] = []
    tests = {candidate for declared in modules.values() for gated, candidates in declared if gated
             for candidate in candidates if candidate in contents}
    pending = list(tests)
    while pending:
        for _gated, candidates in modules.get(pending.pop(), []):
            for candidate in candidates:
                if candidate in contents and candidate not in tests:
                    tests.add(candidate)
                    pending.append(candidate)
    return {"test_files": frozenset(tests)}


def _functions(code: str) -> list[tuple[int, int, str]]:
    """The (start, end, name) of every function body in comment- and literal-free Rust code."""
    return rust_function_bodies(code, closer=_closing)


_SLEEP_START = re.compile(r"\.\s*prepare_for_sleep\s*\(\s*true\s*\)")
_INPUT_OR_OBSERVATION = re.compile(
    r"\.\s*(tap|chord|key(?:_on|_unanswered(?:_on)?)?|post_key_on|click|type_text|move_pointer(?:_by)?|"
    r"wait_for|wait_for_the_power_thread|poll_power)\s*\(")
_SLEEP_RULE = ("sleep preparation and input arrive from different sources: observe the broker's sleep transition "
               "before the next input, or hand the required input exchange over before publishing sleep")


def _unordered_sleep_inputs(code, functions):
    for start, end, _ in functions:
        for publication in _SLEEP_START.finditer(code, start, end):
            published = False
            for call in _INPUT_OR_OBSERVATION.finditer(code, publication.end(), end):
                method = call.group(1)
                if method == "poll_power":
                    if published:
                        break
                elif method in ("wait_for", "wait_for_the_power_thread"):
                    args = code[call.end():_closing(code, call.end() - 1)]
                    # Match the positive observation at the start of the predicate. A read
                    # of !preparing or an alternative that succeeds earlier orders nothing.
                    receiver = r"\|(\w+)\|\s*\{?\s*\1\s*\.\s*"
                    transition = r"(?:preparing|resume_serial\s*==\s*[1-9]\d*)\s*(?:&&|\}?\s*$)"
                    if "||" in args:
                        continue
                    if method == "wait_for_the_power_thread":
                        published = bool(re.search(receiver + r"preparing\s*\}?\s*$", args))
                    elif re.search(receiver + r"power\s*\(\s*\)\s*\.\s*" + transition, args):
                        break
                else:
                    yield call.start()
                    break


def _waits(code: str) -> list[int]:
    """The offset of every wait whose condition reads the workers' bookkeeping."""
    found = []
    for call in _WAIT_CALL.finditer(code):
        if _BOOKKEEPING.search(code, call.end(), _closing(code, call.end() - 1)):
            found.append(call.start())
    for loop in _LOOP.finditer(code):
        body = code.find("{", loop.end())
        if body < 0:
            continue
        if loop.group(1) == "while":
            if _BOOKKEEPING.search(code, loop.end(), body):
                found.append(loop.start())
            continue
        if loop.group(1) == "loop" and code[loop.end():body].strip():
            continue
        if loop.group(1) == "for" and not _FOR_LOOP.match(code, loop.end(), body):
            continue
        end = _closing(code, body)
        if _BOOKKEEPING.search(code, body, end) and _EARLY_EXIT.search(code, body, end):
            found.append(loop.start())
    return found


def findings(path: str, content: bytes, test_files: frozenset = frozenset()) -> list[tuple[str, str]]:
    """Every refused wait or registration in one file, as (finding, the rule it breaks); `test_files` is what `settle`
    read."""
    try:
        source = content.decode("utf-8")
    except UnicodeDecodeError as error:
        return [(f"{path}: is not UTF-8 text ({error.reason})", "its waits for broker workers cannot be checked")]
    sleep_input = path.startswith("src/compositor/headless/") and "prepare_for_sleep" in source
    if not (sleep_input or _BOOKKEEPING.search(source) or "register_launch_completion" in source):
        return []
    code, _literals, _comments = rust_tokens(source)
    whole = path in test_files
    spans = [] if whole else _test_spans(code)
    functions = _functions(code)

    def in_test(offset: int) -> bool:
        return whole or any(start <= offset <= end for start, end in spans)

    def owned_by(offset: int, owner: str) -> bool:
        containing = [(start, end, name) for start, end, name in functions if start < offset < end]
        return path == HARNESS and bool(containing) and max(containing)[2] == owner

    rows = source.split("\n")
    found = {}
    if sleep_input:
        for offset in _unordered_sleep_inputs(code, functions):
            found[code.count("\n", 0, offset) + 1] = _SLEEP_RULE
    for offset in _waits(code):
        if in_test(offset) and not owned_by(offset, WAIT_OWNER):
            line = code.count("\n", 0, offset) + 1
            found.setdefault(line, WAIT_RULE)
    for call in _REGISTRATION.finditer(code):
        if code[max(0, call.start() - 8):call.start()].rstrip().endswith("fn"):
            continue
        if in_test(call.start()) and not owned_by(call.start(), REGISTRATION_OWNER):
            line = code.count("\n", 0, call.start()) + 1
            found.setdefault(line, REGISTRATION_RULE)
    return [(f"{path}:{line}: {rows[line - 1].strip()}", rule) for line, rule in sorted(found.items())]


_DRIVER = TreeCheckRule(scanned, findings=findings, settle=settle, follow_symlinks=False, namespace=globals())
tree_findings, working_tree_findings = _DRIVER.tree_entry_points()

if __name__ == "__main__":
    sys.exit(_DRIVER.cli())
