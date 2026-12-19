#!/usr/bin/env python3
"""QEMU per-connection entry point (guest socket on stdin/stdout) serving the host package store;
kept thin so external invocations find the same harness module.
"""

from pathlib import Path
import os
import sys

sys.path.insert(0, os.fspath(Path(__file__).resolve().parent))

from vm_acceptance.package_store import main  # noqa: E402

if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
