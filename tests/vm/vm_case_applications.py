#!/usr/bin/env python3
"""Which repository applications one focused VM invocation has to compile.

`scripts/build-vm-runtime.sh` used to compile every directory below `apps/`
before any VM layer started, including a layer narrowed to one declared
diagnostic case. That preparation, not the checks, dominated focused
iteration. Each `VmCase` now names the applications it starts on the guest,
and this is what turns a selected case into the union over its whole
fixture-prerequisite closure.

The answer is deliberately conservative in three directions:

* an invocation with no selected case prepares the complete catalog, because
  it runs the mode's whole acceptance list;
* a closure containing one case that declared nothing prepares the complete
  catalog, because a union computed without it would silently omit whatever
  that case launches;
* the union always carries the mode's own fixed requirement from
  `vm_acceptance.vm_config`, which no single case declares.

`scripts/app_catalog.py` adds the applications every session starts by itself
— the background halves — because that is a property of the manifests rather
than of any case.

The exit status is the ordinary contract: a mode or case this repository does
not declare is refused here, before a build rather than after one.
"""

from __future__ import annotations

import argparse
import os
from pathlib import Path
import sys

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, os.fspath(ROOT / "scripts"))
sys.path.insert(0, os.fspath(Path(__file__).resolve().parent))

from vm_acceptance.registry import VM_SCENARIO_GRAPHS  # noqa: E402
from vm_acceptance.vm_config import (  # noqa: E402
    required_repository_applications,
)

#: What this prints instead of identifiers when the complete catalog is
#: required. It is a word no repository application identifier can be, because
#: an application directory may not contain an upper-case letter.
COMPLETE = "COMPLETE"


def focused_vm_applications(mode: str, case: str | None) -> tuple[str, ...] | None:
    """The union a focused invocation must compile, or `None` for all of them."""
    graph = VM_SCENARIO_GRAPHS[mode]
    if not case:
        return None
    plan = graph.plan(case)
    if plan.applications is None:
        return None
    return tuple(
        sorted(set(plan.applications) | set(required_repository_applications(mode)))
    )


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--mode", required=True, choices=tuple(VM_SCENARIO_GRAPHS))
    parser.add_argument("--case", default="")
    arguments = parser.parse_args()
    try:
        selection = focused_vm_applications(arguments.mode, arguments.case)
    except ValueError as error:
        print(f"SeedDesk focused VM case selection: {error}", file=sys.stderr)
        return 2
    # One line either way, so a shell reads the answer without splitting it:
    # the marker word, or the identifiers separated by single spaces, which is
    # empty for a case that starts no repository application at all.
    print(COMPLETE if selection is None else " ".join(selection))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
