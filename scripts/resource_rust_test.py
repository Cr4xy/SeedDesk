#!/usr/bin/env python3
"""
Cargo's test runner for foreground launch or restart builds: always runs
scripts/rust_test_runtime.py under scripts/resource_scheduler.py, capped to available CPUs.
Observers compose inside the test runtime so enabling one never inserts a different child reaper or
descriptor bridge.
"""
import os
import sys

from resource_scheduler import run
import rust_test_runtime


def main() -> int:
    command = [sys.executable, rust_test_runtime.__file__, *sys.argv[1:]]
    ceiling = int(os.environ.get("SEEDDESK_NATIVE_TEST_CEILING", "1"))
    requested = os.environ.get("SEEDDESK_NATIVE_TEST_WORKERS")
    if requested and "--list" not in sys.argv[1:]:
        workers = int(requested)
        if not 1 <= workers <= 64:
            raise ValueError("the native test worker request must be from 1 through 64")
        ceiling = min(ceiling, workers)
    return run(command, ceiling=ceiling)


if __name__ == "__main__":
    from process_scope import command_main
    raise SystemExit(command_main(main))
