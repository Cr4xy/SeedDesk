#!/usr/bin/env python3
"""Serve one guest-forward connection from the exact Fedora package store."""

from pathlib import Path
import os
import sys

sys.path.insert(0, os.fspath(Path(__file__).resolve().parent))

from vm_acceptance.fedora_packages.store import main  # noqa: E402

if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
