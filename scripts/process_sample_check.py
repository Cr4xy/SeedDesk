"""A verdict about guest processes comes from one guest sample: a `make tree-check` rule.

vm-desktop-application-shortcuts failed by chance in two full gates with "the live producer lost its retained owning
shell". `OwnedProcessSource._status` sampled the producer in one guest call and the shell it was started from in a
second one. The desktop-entry client publishes `closed` and ends, and its shell, which only waits for it
(`wait "$!"`), ends with it; on a loaded guest that end fell between the two calls, so a producer sampled live was
paired with a shell sampled gone. Whether two samples straddle a process's own end is the guest's scheduling, never
the case's input, so a verdict drawn from them is decided by load. The guest's own primitives answer several
processes from one look: `native_process_status` takes several births and samples them together, and the
`PORTAL_PROCESS_OWNERSHIP` helper walks the producer's whole ancestry under its pidfd and names the parent as that
walk saw it (`owned_process._producer_status`). `make tree-check`, which runs first in every gate, the Flake Gate and
the flake hunt, runs this check (`scripts/test_jobs.py check`); `tests/vm/test_process_sample_check.py` tests it and
holds the repository to it.

What it refuses
===============

In the VM harness (`tests/vm/vm_acceptance/`), a second guest process sample in one function (or lambda, or a
module's top level). A sample is:

* a call of `_process_status`, `_producer_status`, `native_process_status` or `process_status`, by its bare name or
  as an attribute;
* a reference to the guest program `PORTAL_PROCESS_OWNERSHIP` or `NATIVE_PROCESS_BATCH`, from which a guest command
  is built (importing or defining the program is no sample).

Every sample after a function's first one is refused, unless a comment carrying `process sample: exempt <reason>` (a
reason is required) stands on its line or in the comment lines directly above it. A call in a loop is one sample, and
a function defined inside another one answers for its own samples.

What to do instead
==================

Take every process the verdict needs from one call: pass every birth to one `native_process_status`, or let the
ownership helper name the parent from its own walk (`_producer_status`). Where the samples are really independent
(processes whose ends cannot change one verdict, or a cleanup that signals and then proves the end), say why with the
mark.

What it cannot see
==================

It counts sample sites by name, one function at a time. These pass:

* samples split across functions: a caller combining two helpers that each sample once (two calls of
  `OwnedProcessSource.status`, `PortalSource.read` and then `PortalSource._process`), or a nested function sampling
  beside the function that defines it;
* a sampler under another name: an alias (`look = _process_status`), `getattr`, `functools.partial`, or a wrapper not
  named above (`PortalSource._process`);
* process reads through other guest commands: `cat /proc/<pid>/stat`, `ps`, `pgrep`, `kill -0`,
  `test -d /proc/<pid>`, a systemd or D-Bus query;
* one call in a loop whose turns sample different processes and combine what they saw;
* a guest program copied as text rather than named;
* code outside `tests/vm/vm_acceptance/`: the guest stage tool, the unit-test doubles under `tests/vm/` and the
  programs the guest runs.

It cannot check the reason given.
"""

from __future__ import annotations

import ast
import os
from pathlib import Path
import sys
from typing import Iterable

if os.fspath(Path(__file__).resolve().parent) not in sys.path:
    sys.path.insert(0, os.fspath(Path(__file__).resolve().parent))
from counted_wait_check import _comments, _exempt  # noqa: E402
from tree_check_rule import TreeCheckRule, call_name, own_nodes  # noqa: E402

MARKER = "process sample: exempt"
#: The harness's calls that sample guest processes, each in one guest call.
SAMPLERS = ("_process_status", "_producer_status", "native_process_status", "process_status")
#: The guest programs a sample's command is built from.
PROGRAMS = ("PORTAL_PROCESS_OWNERSHIP", "NATIVE_PROCESS_BATCH")
HARNESS = "tests/vm/vm_acceptance/"
RULE = ("a verdict about guest processes drawn from separate guest samples is decided by whether a process ends "
        "between them, which the guest's load decides: take every process the verdict needs from one call "
        "(`native_process_status` takes several births; the ownership helper names the parent from its own walk, "
        f"`owned_process._producer_status`), or say why the samples are independent with `# {MARKER} <reason>` on "
        "the sample's line or the comment lines directly above it (scripts/process_sample_check.py)")

__all__ = ["HARNESS", "MARKER", "PROGRAMS", "RULE", "SAMPLERS", "findings", "python_findings", "scanned",
           "tree_findings", "working_tree_findings"]

_SCOPES = (ast.FunctionDef, ast.AsyncFunctionDef, ast.Lambda, ast.Module)


def scanned(paths: Iterable[str]) -> list[str]:
    """The VM harness's Python files."""
    return [path for path in paths if path.startswith(HARNESS) and path.endswith(".py")]


def _own(scope: ast.AST) -> Iterable[ast.AST]:
    """The nodes of `scope`'s own body, without those of the functions and lambdas defined in it."""
    return own_nodes(scope, stop=_SCOPES)


def _named(node: ast.AST) -> str | None:
    return call_name(node) or None


def _sample(node: ast.AST) -> bool:
    """Whether `node` is a guest process sample: a sampler's call, or a reference to a guest program."""
    if isinstance(node, ast.Call):
        return _named(node.func) in SAMPLERS
    return isinstance(node, (ast.Name, ast.Attribute)) and isinstance(node.ctx, ast.Load) and _named(node) in PROGRAMS


def _scope_name(scope: ast.AST) -> str:
    if isinstance(scope, (ast.FunctionDef, ast.AsyncFunctionDef)):
        return scope.name
    return "a lambda" if isinstance(scope, ast.Lambda) else "the module's top level"


def sites(source: str, path: str = "<source>") -> list[tuple[int, str, int]]:
    """Each sample after its function's first one: (its line, the function, the first sample's line)."""
    found = []
    for scope in ast.walk(ast.parse(source, filename=path)):
        if not isinstance(scope, _SCOPES):
            continue
        samples = sorted((node.lineno, node.col_offset) for node in _own(scope) if _sample(node))
        found.extend((line, _scope_name(scope), samples[0][0]) for line, _column in samples[1:])
    return sorted(found)


def python_findings(path: str, source: str) -> list[tuple[str, str]]:
    """Every unmarked second sample in one harness source, as (finding, rule)."""
    found = sites(source, path)
    if not found:
        return []
    lines = source.splitlines()
    marked, preamble = _comments(source, MARKER)
    return [(f"{path}:{line}: {function} samples guest processes again after line {first}: "
             f"{lines[line - 1].strip()}", RULE)
            for line, function, first in found if not _exempt(line, marked, preamble)]


_DRIVER = TreeCheckRule(
    scanned, analyze=python_findings, unreadable="its process samples cannot be read",
    precheck=lambda content: any(name.encode() in content for name in (*SAMPLERS, *PROGRAMS)), pathspecs=(HARNESS,),
    namespace=globals(),
)
findings, tree_findings, working_tree_findings = _DRIVER.entry_points()

if __name__ == "__main__":
    sys.exit(_DRIVER.cli())
