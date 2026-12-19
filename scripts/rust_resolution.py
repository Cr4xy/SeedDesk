#!/usr/bin/env python3
"""Prove that a root workspace package resolves under one feature selection.

    rust_resolution.py --package NAME [--no-default-features] [--features LIST ...]

Some feature selections compile nothing: every target of the package requires
a feature the selection leaves off. What such a selection can still break is
resolution -- the package's `[features]`, its dependencies, and the root
`Cargo.lock` -- so this check resolves it and compiles nothing.

It asks `scripts/cargo.sh` two questions, neither of which takes a Cargo
target's build-directory lock. `cargo tree --locked` resolves the package's
dependencies with the selection, failing when a feature or a dependency no
longer resolves or `Cargo.lock` would have to change, and reports the features
the selection enables on the package. `cargo metadata --no-deps` lists the
package's targets with their `required-features`. A target whose required
features the selection all enables would be compiled, and since this check
compiles nothing it could not prove that target builds: it fails, naming the
target, rather than pass without the check its job used to make.
"""

from __future__ import annotations

import argparse
import json
import os
from pathlib import Path
import subprocess
import sys

ROOT = Path(__file__).resolve().parents[1]
SCRIPTS = ROOT / "scripts"
if os.fspath(SCRIPTS) not in sys.path:
    sys.path.insert(0, os.fspath(SCRIPTS))
from process_scope import command_main  # noqa: E402

#: Prefixes the one line `cargo tree` prints for the package, so it is found
#: among the wrapper's own lines on standard output.
FEATURES_MARKER = "seeddesk-resolved-features:"


class ResolutionError(RuntimeError):
    """The selection did not resolve, or would compile something."""


def cargo(root: Path, arguments: list[str]) -> str:
    """Standard output of one `scripts/cargo.sh` command; its errors pass through."""

    completed = subprocess.run(
        [os.fspath(root / "scripts" / "cargo.sh"), *arguments],
        cwd=root, stdout=subprocess.PIPE, text=True, check=False,
    )
    if completed.returncode:
        raise ResolutionError(f"cargo {arguments[0]} failed with exit status {completed.returncode}")
    return completed.stdout


def selection_arguments(no_default_features: bool, features: list[str]) -> list[str]:
    arguments = ["--no-default-features"] if no_default_features else []
    for value in features:
        arguments += ["--features", value]
    return arguments


def describe(no_default_features: bool, features: list[str]) -> str:
    parts = ["default features off"] if no_default_features else ["default features on"]
    if features:
        parts.append("features " + ", ".join(features))
    return " and ".join(parts)


def resolved_features(output: str, package: str) -> set[str]:
    lines = [line for line in output.splitlines() if line.startswith(FEATURES_MARKER)]
    if len(lines) != 1:
        raise ResolutionError(f"cargo tree reported {len(lines)} feature lines for {package}, not one")
    return {name for name in lines[0][len(FEATURES_MARKER):].split(",") if name}


def package_targets(output: str, package: str) -> list[dict]:
    documents = [line for line in output.splitlines() if line.startswith("{")]
    if len(documents) != 1:
        raise ResolutionError(f"cargo metadata printed {len(documents)} documents, not one")
    try:
        metadata = json.loads(documents[0])
    except ValueError as error:
        raise ResolutionError(f"cargo metadata printed an unreadable document: {error}") from error
    matches = [entry for entry in metadata.get("packages", ()) if entry.get("name") == package]
    if len(matches) != 1:
        raise ResolutionError(f"the workspace has {len(matches)} packages named {package}, not one")
    targets = matches[0].get("targets")
    if not isinstance(targets, list) or not targets:
        raise ResolutionError(f"cargo metadata lists no targets of {package}")
    return targets


def compiled_targets(targets: list[dict], enabled: set[str]) -> list[str]:
    """Targets a build with enabled would compile. Excludes standalone build scripts, which Cargo
    lists as targets but compiles only when building another package target.
    """

    return [
        f"{'/'.join(target.get('kind', ['?']))} target {target.get('name')!r}"
        for target in targets
        if target.get("kind") != ["custom-build"]
        and set(target.get("required-features") or ()) <= enabled
    ]


def check(root: Path, package: str, no_default_features: bool, features: list[str]) -> None:
    selection = selection_arguments(no_default_features, features)
    tree = cargo(root, [
        "tree", "--locked", "--package", package, *selection,
        "--depth", "0", "--prefix", "none", "--format", FEATURES_MARKER + "{f}",
    ])
    enabled = resolved_features(tree, package)
    targets = package_targets(cargo(root, ["metadata", "--locked", "--no-deps", "--format-version", "1"]), package)
    compiled = compiled_targets(targets, enabled)
    if compiled:
        raise ResolutionError(
            f"with {describe(no_default_features, features)}, {package} would compile its "
            + ", ".join(compiled)
            + ". This check only resolves dependencies and cannot prove that builds: give the target"
            " the required feature it is meant to need, or a job that compiles that selection."
        )
    print(
        f"{package} resolves with {describe(no_default_features, features)}; enabled features: "
        f"{', '.join(sorted(enabled)) or 'none'}. None of its {len(targets)} targets builds with that "
        "selection, so it has nothing to compile.",
        flush=True,
    )


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--root", type=Path, default=ROOT, help="the checkout to resolve (default: this one)")
    parser.add_argument("--package", required=True)
    parser.add_argument("--no-default-features", action="store_true")
    parser.add_argument("--features", action="append", default=[])
    arguments = parser.parse_args(argv)
    try:
        check(arguments.root.resolve(), arguments.package, arguments.no_default_features, arguments.features)
    except ResolutionError as error:
        print(f"Resolution check: {error}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    raise SystemExit(command_main(main))
