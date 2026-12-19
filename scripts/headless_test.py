#!/usr/bin/env python3
"""Run chosen HeadlessSession tests (src/compositor/headless/) as a diagnostic.

    make focused CMD='python3 -B scripts/headless_test.py NAME... [-- LIBTEST-ARGUMENT...]'

A HeadlessSession scenario runs the real broker against the fault-injection
build of the desktop generation (`.artifacts/fault-target/release/seeddesk-desktop`
and its session bus holder, stamped with this checkout's build identity) and,
for X clients, SeedDesk's own Xwayland (`target/release/Xwayland`). A plain
`scripts/cargo.sh test` builds neither, so every selected scenario fails after
the compile; the whole `tests-root-headless-session` job builds them but also
compiles every root package's release tests first.

This helper builds just what the scenarios need, in the order a gate would:

1. the desktop generation's fault executables, with the commands of
   `build-rust-desktop-all-features` (without its test registration check,
   which judges the desktop package's own tests, not these);
2. Xwayland, with the command of `build-xserver`, which reuses its cache when
   the pin is unchanged;
3. the root library's tests (`scripts/cargo.sh test -p seeddesk --lib
   --all-features`), which it lists, narrows to the named scenarios and runs
   by exact name.

Both build commands are read from `TestJobDefinitions.json`, so the helper
builds exactly what those jobs build. Each NAME is a test or module below
`compositor::headless`, written in full (`compositor::headless::time::NAME`),
below it (`time::NAME`, `time`) or by its trailing components (the test's own
name). Every NAME must match a test; one that matches none fails before any
test runs, with the closest full paths. Arguments after `--` go to libtest
(`--nocapture`, for one).

It is a diagnostic: it runs in the Test Worker Pool through `make focused`,
writes no proof and accepts nothing. Run by hand in a Mutator chat's shell, it
refuses and prints the `make focused` line, as nothing here may run beside the
pool.
"""

from __future__ import annotations

import argparse
import json
import os
from pathlib import Path
import shlex
import sys

SCRIPTS = Path(__file__).resolve().parent
sys.path.insert(0, str(SCRIPTS))

from only_suggestions import hints  # noqa: E402
from process_scope import command_main, supervise  # noqa: E402

ROOT = SCRIPTS.parent
MODULE = "compositor::headless"
GENERATION_JOB = "build-rust-desktop-all-features"
X_SERVER_JOB = "build-xserver"
# The part of the generation job that checks the desktop package's own test
# registration: an acceptance rule for that package, not a step these
# scenarios need.
REGISTRATION = "scripts/desktop_test_registration.py"
CARGO = ["./scripts/cargo.sh", "test", "-p", "seeddesk", "--lib", "--all-features"]


class HeadlessTestError(Exception):
    pass


def job_command(root: Path, job: str) -> str:
    definitions = json.loads((root / "TestJobDefinitions.json").read_text(encoding="utf-8"))
    for definition in definitions["jobs"]:
        if definition["id"] == job:
            return definition["command"]
    raise HeadlessTestError(f"TestJobDefinitions.json defines no job {job}")


def build_commands(root: Path) -> list[str]:

    generation = [part.strip() for part in job_command(root, GENERATION_JOB).split(" && ")]
    kept = [part for part in generation if REGISTRATION not in part]
    if len(kept) != len(generation) - 1:
        raise HeadlessTestError(f"{GENERATION_JOB} no longer has exactly one {REGISTRATION} step; "
                                "update scripts/headless_test.py with the job")
    return [" && ".join(kept), job_command(root, X_SERVER_JOB)]


def relative(entry: str) -> str:

    entry = entry.strip(":")
    for prefix in (MODULE, "headless"):
        if entry == prefix:
            return ""
        if entry.startswith(prefix + "::"):
            return entry[len(prefix) + 2:]
    return entry


def matches(name: str, entry: str) -> bool:
    below = name[len(MODULE) + 2:]
    rest = relative(entry)
    return rest == "" or below == rest or below.startswith(rest + "::") or below.endswith("::" + rest)


def select(listed: list[str], entries: list[str]) -> list[str]:

    scenarios = [name for name in listed if name.startswith(MODULE + "::")]
    unmatched = [entry for entry in entries if not any(matches(name, entry) for name in scenarios)]
    if unmatched:
        # only_suggestions opens with ONLY's own instructions; keep its
        # suggestions, which are full paths this helper accepts as they are.
        suggestions = hints(scenarios, unmatched, "::").split("\n")[2:]
        raise HeadlessTestError(
            f"{' '.join(unmatched)} {'names' if len(unmatched) == 1 else 'name'} no test below {MODULE}; "
            "give a full test path, a module prefix or a test's own name."
            + "".join(f"\n{line}" for line in suggestions))
    return [name for name in scenarios if any(matches(name, entry) for entry in entries)]


def would_hand_off(environment: dict[str, str], root: Path) -> bool:
    """Whether this is a Mutator chat's own shell rather than a placed run:
    the condition under which scripts/cargo.sh hands a test to the broker."""

    if not all(environment.get(name) for name in (
            "SEEDDESK_MUTATOR_BUILD_CLIENT", "SEEDDESK_MUTATOR_BUILD_SOCKET",
            "SEEDDESK_MUTATOR_BUILD_CREDENTIAL", "SEEDDESK_MUTATOR_WORKTREE")):
        return False
    if any(environment.get(name) for name in (
            "SEEDDESK_MUTATOR_BUILD_BROKER_ACTIVE", "SEEDDESK_GATE_RUNNER_PLACED",
            "SEEDDESK_TEST_WORKER_CPUS", "SEEDDESK_JOB_ID")):
        return False
    if environment.get("SEEDDESK_RESOURCE_CLASS", "background") == "foreground":
        return False
    return Path(environment["SEEDDESK_MUTATOR_WORKTREE"]).resolve() == root.resolve()


def focused_line(arguments: list[str]) -> str:
    inner = shlex.join(["python3", "-B", "scripts/headless_test.py", *arguments])
    return f"make focused CMD={shlex.quote(inner)}"


def shell(line: str, root: Path) -> int:
    print(f"$ {line}", flush=True)
    return supervise(["/bin/sh", "-c", line], cwd=root,
                     output=lambda text: print(text, end="", flush=True)).exit_code


def listed_tests(root: Path) -> list[str]:
    lines: list[str] = []
    command = [*CARGO, "--", "--list"]
    print(f"$ {shlex.join(command)}", flush=True)
    status = supervise(command, cwd=root, output=lines.append).exit_code
    if status != 0:
        sys.stdout.write("".join(lines))
        raise HeadlessTestError(f"the root library's tests could not be built or listed (exit status {status})")
    return [line[: -len(": test")] for line in "".join(lines).splitlines() if line.endswith(": test")]


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__.split("\n\n", 1)[0])
    parser.add_argument("--root", type=Path, default=ROOT, help=argparse.SUPPRESS)
    parser.add_argument("names", nargs="+", metavar="NAME",
                        help=f"a test or module below {MODULE}; arguments after -- go to libtest")
    raw = list(sys.argv[1:] if argv is None else argv)
    separator = raw.index("--") if "--" in raw else len(raw)
    arguments = parser.parse_args(raw[:separator])
    libtest = raw[separator + 1:]
    root = arguments.root.resolve()
    if would_hand_off(dict(os.environ), root):
        print("scripts/headless_test.py builds and runs tests, which happens only in the Test Worker "
              "Pool. Run it as a focused command:\n  " + focused_line(raw), file=sys.stderr)
        return 2
    try:
        for line in build_commands(root):
            status = shell(line, root)
            if status != 0:
                print(f"Building what HeadlessSession tests run failed (exit status {status}).", file=sys.stderr)
                return status
        selection = select(listed_tests(root), arguments.names)
    except HeadlessTestError as error:
        print(f"headless_test.py: {error}", file=sys.stderr)
        return 2
    print(f"Running {len(selection)} HeadlessSession {'test' if len(selection) == 1 else 'tests'}:", flush=True)
    for name in selection:
        print(f"  {name}", flush=True)
    command = [*CARGO, "--", "--exact", *selection, *libtest]
    print(f"$ {shlex.join(command)}", flush=True)
    return supervise(command, cwd=root, output=lambda text: print(text, end="", flush=True)).exit_code


if __name__ == "__main__":
    raise SystemExit(command_main(main))
