#!/usr/bin/env python3
"""Supervise one step of a foreground launch or restart build.

Background work — every Test Job, and every build or test outside a gate —
starts through SDScheduler (`sdscheduler`), which decides when it may start and
how many CPUs it gets. A `sudo make run-fast` launch or a Restart SeedDesk
build is interactive work instead: a person is waiting for it, so it never waits
for the scheduler. This runs one of its steps — a Cargo command, a native test
executable, or an X server build step — with the CPUs this process may run on,
under process-tree cancellation.
"""

from __future__ import annotations

import argparse
import os
import sys

from process_scope import cancellation_boundary, command_main, supervise

#: A step names its worker count with this word, which is replaced by the
#: number of CPUs it is given.
WORKERS_PLACEHOLDER = "@SEEDDESK_WORKERS@"


def capacity() -> int:

    return max(1, len(os.sched_getaffinity(0)))


@cancellation_boundary
def run(command: list[str], *, ceiling: int) -> int:

    workers = max(1, min(ceiling, capacity()))
    environment = dict(os.environ, CARGO_BUILD_JOBS=str(workers), RUST_TEST_THREADS=str(workers))
    command = [str(workers) if part == WORKERS_PLACEHOLDER else part for part in command]
    return supervise(command, environment=environment, start_new_session=True).exit_code


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("kind", choices=("cargo", "native"))
    parser.add_argument("--ceiling", type=int, default=1)
    separator = sys.argv.index("--") if "--" in sys.argv else len(sys.argv)
    arguments = parser.parse_args(sys.argv[1:separator])
    command = sys.argv[separator + 1:]
    if not command:
        parser.error("a step requires a command")
    if arguments.ceiling < 1:
        parser.error("--ceiling must be at least 1")
    return run(command, ceiling=arguments.ceiling)


if __name__ == "__main__":
    raise SystemExit(command_main(main))
