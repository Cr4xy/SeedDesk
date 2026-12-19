#!/usr/bin/env python3
"""Compile one runtime component exactly as its release build selects it.

`scripts/release-builds.py --component <name>` builds a root workspace
runtime component — its package, its executables, the features they ship
with — under the manifest's ThinLTO. That build's job, `build-runtime-<name>`,
is `built_when_needed`: it runs only where a VM job boots its outputs or a
gate hands them over. Its sources' compile check is this command instead, in
the job whose `checks_inputs_of` names it, so that a change to them never
waits for a VM job or a landing to learn that the production configuration
no longer compiles. No other job compiles that configuration: every Clippy
job and checked test build turns on the test-only features.

It runs `scripts/cargo.sh check --release` with the same package, the same
executables and the same features: the release profile's cfgs hold (no debug
assertions, `panic = "abort"`), and nothing is generated or linked, so a
failure only a link, ThinLTO or the scan of linked executables for test-only
features can show is left to the release build where it runs. The selection
is read from `release-builds.py` and the component lanes it runs, never
written out again here, and `tests/vm/test_release_builds.py` holds the two
together.
"""

from __future__ import annotations

import argparse
import importlib
import os
from pathlib import Path
import sys

ROOT = Path(__file__).resolve().parent.parent
SCRIPTS = ROOT / "scripts"
if os.fspath(SCRIPTS) not in sys.path:
    sys.path.insert(0, os.fspath(SCRIPTS))

#: Where each component's check compiles: a Cargo target of its own beside the
#: root workspace's other checked compilations, `root-production-<component>`
#: below `target/seeddesk-checked-tests`, so the checks run side by side
#: and none shares a build directory lock with a release build, a test build
#: or the Clippy jobs (`scripts/build_cache.py` declares that layout).
TARGET_DIRECTORY = "target/seeddesk-checked-tests"
TARGET_PREFIX = "root-production-"
#: The components whose release build runs through a lane script rather than
#: by package, and the package that script selects. Each lane builds every
#: executable of its package (`build -p "$PACKAGE" --release --locked --bins`).
LANE_PACKAGES = {"mutator": "seeddesk-mutator", "desktop": "seeddesk-desktop"}
LANE_SCRIPTS = {"mutator": "scripts/mutator-lane.sh", "desktop": "scripts/desktop-lane.sh"}


def release_builds():
    return importlib.import_module("release-builds")


def components() -> tuple[str, ...]:
    """Every runtime component the release builder knows, in its order."""

    return tuple(release_builds().COMPONENT_ARTIFACTS)


def selection(component: str) -> list[str]:
    """The package and executables `release-builds.py --component` builds."""

    builder = release_builds()
    if component not in builder.COMPONENT_ARTIFACTS:
        raise SystemExit(f"{component!r} is no runtime component; the release builder knows "
                         f"{', '.join(builder.COMPONENT_ARTIFACTS)}")
    if component in builder.COMPONENT_PACKAGES:
        package, _label = builder.COMPONENT_PACKAGES[component]
        arguments = ["-p", package]
        for name in builder.COMPONENT_ARTIFACTS[component]:
            arguments.extend(("--bin", name))
        return arguments
    return ["-p", LANE_PACKAGES[component], "--bins"]


def command(component: str, root: Path = ROOT) -> list[str]:
    """The exact Cargo invocation that checks `component`."""

    return [
        os.fspath(root / "scripts/cargo.sh"),
        "--target-dir",
        os.fspath(root / TARGET_DIRECTORY / f"{TARGET_PREFIX}{component}"),
        "check",
        "--release",
        *selection(component),
        "--locked",
    ]


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("component", help="the runtime component to check, as release-builds.py --component names it")
    parser.add_argument("--print", action="store_true", help="print the command instead of running it")
    arguments = parser.parse_args(argv)
    invocation = command(arguments.component)
    if arguments.print:
        print(" ".join(invocation))
        return 0
    print(f"Checking the {arguments.component} component's production configuration: "
          f"{' '.join(invocation[3:])}", flush=True)
    os.chdir(ROOT)
    os.execv(invocation[0], invocation)
    return 127  # not reached


if __name__ == "__main__":
    raise SystemExit(main())
