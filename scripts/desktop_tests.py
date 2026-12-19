#!/usr/bin/env python3
"""Compile one Desktop configuration and execute only its explicit test list."""

from __future__ import annotations

import argparse
import json
from pathlib import Path
import re
import sys
import tomllib

from process_scope import command_main, supervise


class TestListError(ValueError):
    """An invalid registration, never a reason to run an unselected test."""


def read_list(path: Path) -> list[dict]:
    return parse_list(path.read_text(encoding="utf-8"), path)


def parse_list(content: str, path: Path | str) -> list[dict]:
    """Read registrations from either the filesystem or a gate's tree snapshot."""

    document = tomllib.loads(content)
    targets = document.get("target", [])
    if set(document) - {"target"} or not isinstance(targets, list):
        raise TestListError(f"{path}: expected [[target]] tables")
    seen = set()
    for target in targets:
        if not isinstance(target, dict) or set(target) != {"kind", "name", "tests"}:
            raise TestListError(f"{path}: each target needs kind, name and tests")
        kind, name, tests = target["kind"], target["name"], target["tests"]
        if (
            kind not in ("lib", "bin", "test", "example", "bench")
            or not isinstance(name, str)
            or re.fullmatch(r"[A-Za-z0-9_][A-Za-z0-9_-]*", name) is None
        ):
            raise TestListError(f"{path}: invalid target kind or name")
        identity = (kind, name)
        if identity in seen:
            raise TestListError(f"{path}: duplicate target {kind}:{name}")
        seen.add(identity)
        if not isinstance(tests, list) or any(
            not isinstance(test, str)
            or re.fullmatch(r"[A-Za-z_][A-Za-z0-9_:]*", test) is None
            for test in tests
        ):
            raise TestListError(f"{path}: {kind}:{name} needs exact Rust test names")
        if len(set(tests)) != len(tests):
            raise TestListError(f"{path}: duplicate test in {kind}:{name}")
    return targets


def run(root: Path, target_directory: Path, configuration: str, path: Path) -> int:
    targets = read_list(path)
    cargo = [
        str(root / "scripts/cargo.sh"), "--target-dir", str(target_directory),
        "test", "--release", f"--{configuration}", "--locked",
    ]
    packages = {"seeddesk-desktop"} | {
        target["name"].replace("_", "-") for target in targets if target["kind"] == "lib"
    }
    # Compile the whole family even when this configuration executes no tests.
    family = root / "crates/seeddesk-desktop/family.json"
    if family.is_file():
        packages.update(json.loads(family.read_text(encoding="utf-8"))["packages"])
    selected = [word for package in sorted(packages) for word in ("-p", package)]
    print(f"Compiling every Desktop test target with --{configuration}.", flush=True)
    executables = {}

    def artifact(line: str) -> None:
        try:
            record = json.loads(line)
        except ValueError:
            print(line, end="", flush=True)
            return
        if not isinstance(record, dict):
            return
        if record.get("reason") == "compiler-message":
            if rendered := record.get("message", {}).get("rendered"):
                print(rendered, end="", file=sys.stderr, flush=True)
            return
        if record.get("reason") != "compiler-artifact":
            return
        if record.get("profile", {}).get("test") and record.get("executable"):
            target = record["target"]
            for kind in target["kind"]:
                executables[(kind, target["name"])] = record["executable"]

    status = supervise(
        [*cargo, *selected, "--all-targets", "--no-run", "--message-format=json-render-diagnostics"],
        cwd=root, output=artifact,
    ).exit_code
    if status:
        return status
    count = sum(len(target["tests"]) for target in targets)
    print(f"Desktop --{configuration}: {count} tests registered in {path.name}.", flush=True)
    for target in targets:
        if not target["tests"]:
            continue  # An empty libtest filter would run the entire target.
        print(f"Validating {len(target['tests'])} registered tests in "
              f"{target['kind']}:{target['name']}.", flush=True)
        executable = executables.get((target["kind"], target["name"]))
        if executable is None:
            raise TestListError(
                f"{path}: no compiled test target {target['kind']}:{target['name']} "
                f"under --{configuration}"
            )
        package = target["name"].replace("_", "-") if target["kind"] == "lib" else "seeddesk-desktop"
        selector = ["--lib"] if target["kind"] == "lib" else [f"--{target['kind']}", target["name"]]
        command = [
            *cargo, "-p", package, *selector,
            "--", "--exact", *target["tests"],
        ]
        output: list[str] = []
        # Listing never executes a test. Read the exact compiled target directly:
        # ordinary gate observers intentionally hide libtest discovery events,
        # and re-entering Cargo just to list would repeat wrapper/build setup.
        status = supervise(
            [executable, "--list"], cwd=root, output=output.append, merge_stderr=True,
        ).exit_code
        if status:
            print("".join(output), end="", file=sys.stderr)
            return status
        available = {line[:-6] for line in "".join(output).splitlines() if line.endswith(": test")}
        missing = set(target["tests"]) - available
        if missing:
            raise TestListError(
                f"{path}: {target['kind']}:{target['name']} has no test named "
                + ", ".join(sorted(missing))
                + f" under --{configuration}"
            )
        # Keep Cargo's resource, checkpoint, timing and profiling runners. One
        # native harness gets the whole target's selection and worker budget.
        status = supervise(command, cwd=root).exit_code
        if status:
            return status
    return 0


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--target-dir", type=Path, required=True)
    parser.add_argument("--configuration", choices=("all-features", "no-default-features"), required=True)
    parser.add_argument("--list", type=Path, required=True)
    arguments = parser.parse_args()
    try:
        return run(Path(__file__).resolve().parent.parent, arguments.target_dir,
                   arguments.configuration, arguments.list)
    except (OSError, ValueError) as error:
        print(f"Could not run the Desktop test list: {error}", file=sys.stderr)
        return 2


if __name__ == "__main__":
    raise SystemExit(command_main(main))
