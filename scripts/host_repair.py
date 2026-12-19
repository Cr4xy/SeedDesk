#!/usr/bin/env python3
"""Format native repair commands for neutral host needs; never install anything."""

from __future__ import annotations

import argparse
import os
from pathlib import Path
import sys

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import host_requirements  # noqa: E402


def repair(requirements: host_requirements.Requirements, needs: list[str] | tuple[str, ...], *, reinstall: bool = False) -> str:
    command = (requirements.reinstall_hint(needs) if reinstall
               else requirements.install_hint(needs))
    if not command:
        return ""
    return f"{command}. Verify packages: {requirements.verify_hint(needs)}"


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--root", type=Path, default=Path(__file__).resolve().parents[1])
    parser.add_argument("--os-release", type=Path, default=host_requirements.OS_RELEASE)
    parser.add_argument("--reinstall", action="store_true")
    parser.add_argument("needs", nargs="+")
    args = parser.parse_args()
    try:
        print(repair(host_requirements.load(args.root, os_release=args.os_release), args.needs,
                     reinstall=args.reinstall))
        return 0
    except host_requirements.RequirementsError as error:
        print(f"run python3 scripts/host_requirements.py check --tier development to resolve the host requirements ({error})")
        return 1


if __name__ == "__main__":
    sys.exit(main())
