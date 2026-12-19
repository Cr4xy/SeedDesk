#!/usr/bin/env python3
"""Whether this checkout is ready for `make check`, read without running it.

`scripts/check.sh` asks it to enforce a Mutator candidate's exact clean
snapshot (`--require-exact-mutator-snapshot`) or a linked worktree's
(`--require-clean-worktree-commit`), and `make gate-info` asks it to
describe both authoritative front doors, `make check` and `make test-all`,
before it lists the Test Jobs the checkout makes pending
(`scripts/test_jobs.py pending`). Nothing here builds, tests, records, or
talks to a broker.
"""

from __future__ import annotations

import argparse
import json
import os
from pathlib import Path
import subprocess
import sys
from typing import Mapping, NamedTuple


# What the Mutator hands a chat so that its `make check` reaches the chat's
# authenticated build broker.
_BUILD_BROKER_ENVIRONMENT = (
    "SEEDDESK_MUTATOR_BUILD_SOCKET",
    "SEEDDESK_MUTATOR_BUILD_CREDENTIAL",
    "SEEDDESK_MUTATOR_BUILD_CLIENT",
)


class ReadinessError(RuntimeError):
    """The checkout could not be inspected without guessing."""


class CommandReadiness(NamedTuple):

    ready: bool
    reasons: tuple[str, ...]


class GateReadiness(NamedTuple):

    dirty: bool
    check: CommandReadiness
    test_all: CommandReadiness


def _git(root: Path, *arguments: str) -> bytes:
    environment = os.environ.copy()
    # Inspection must not refresh Git's index or take optional repository
    # locks. This does not change the content returned by these read commands.
    environment["GIT_OPTIONAL_LOCKS"] = "0"
    try:
        return subprocess.run(
            ["git", "-C", str(root), *arguments],
            check=True,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            env=environment,
        ).stdout
    except (OSError, subprocess.CalledProcessError) as error:
        detail = ""
        if isinstance(error, subprocess.CalledProcessError):
            detail = error.stderr.decode("utf-8", errors="replace").strip()
        suffix = f": {detail}" if detail else ""
        raise ReadinessError(f"git {' '.join(arguments)} failed{suffix}") from error


def _text(root: Path, *arguments: str) -> str:
    try:
        return _git(root, *arguments).decode("utf-8").strip()
    except UnicodeDecodeError as error:
        raise ReadinessError("Git returned a non-UTF-8 answer") from error


def worktree_is_dirty(root: Path) -> bool:
    """Return whether tracked, staged, or untracked files exist; gitignored files are skipped
    because the editor is trusted and gates read only committed tracked files.
    """

    return bool(_git(root, "status", "--porcelain", "--untracked-files=normal"))


def require_exact_mutator_snapshot(root: Path) -> bool:

    if worktree_is_dirty(root):
        print(
            "A Mutator candidate must be a clean committed snapshot. "
            "Commit every intended chat change before running make check.",
            file=sys.stderr,
        )
        return False
    return True


def require_clean_worktree_commit(root: Path) -> bool:

    if worktree_is_dirty(root):
        print(
            "A linked worktree's make check gates its exact commit, so the checkout must be a clean committed "
            "snapshot. Commit every intended change, then run make check again.",
            file=sys.stderr,
        )
        return False
    return True


def inspect(
    root: Path,
    *,
    worktree: Path | None,
    environment: Mapping[str, str],
    effective_uid: int | None = None,
) -> GateReadiness:
    """Inspect command preconditions without opening a broker or gate resource."""

    root = root.resolve()
    dirty = worktree_is_dirty(root)
    check_reasons: list[str] = []
    test_all_reasons: list[str] = []
    uid = os.geteuid() if effective_uid is None else effective_uid
    if uid == 0:
        check_reasons.append("make check must run as the desktop account, never as root")
        test_all_reasons.append(
            "make test-all must run as the desktop account, never as root"
        )

    if worktree is not None:
        declared = worktree.resolve()
        if declared != root:
            reason = (
                "SEEDDESK_MUTATOR_WORKTREE does not name this exact checkout "
                f"({root})"
            )
            check_reasons.append(reason)
            test_all_reasons.append(reason)

        active = environment.get("SEEDDESK_MUTATOR_BUILD_BROKER_ACTIVE", "")
        if not active:
            if any(not environment.get(name) for name in _BUILD_BROKER_ENVIRONMENT):
                check_reasons.append(
                    "the authenticated Mutator build broker environment is incomplete"
                )
        elif active == "1":
            broker_variables_present = any(
                name in environment for name in _BUILD_BROKER_ENVIRONMENT
            )
            if (
                environment.get("SEEDDESK_ISOLATED_VALIDATION") != "1"
                or broker_variables_present
            ):
                check_reasons.append(
                    "the internal Mutator build broker environment is inconsistent"
                )
        else:
            check_reasons.append(
                "the internal Mutator build broker marker has an invalid value"
            )

        if dirty:
            check_reasons.append(
                "the Mutator candidate has tracked, staged, or untracked changes; "
                "make check requires a clean committed snapshot"
            )
    else:
        git_directory = _text(root, "rev-parse", "--absolute-git-dir")
        common_directory = _text(
            root, "rev-parse", "--path-format=absolute", "--git-common-dir"
        )
        if git_directory != common_directory:
            if environment.get("SEEDDESK_GATE_BASE_OID") or (
                environment.get("SEEDDESK_ISOLATED_VALIDATION") == "1"
            ):
                check_reasons.append(
                    "a validation in a linked Git worktree names that worktree in "
                    "SEEDDESK_MUTATOR_WORKTREE"
                )
            elif dirty:
                # A linked worktree's own make check runs a private gate
                # (scripts/check.sh): it accepts an exact commit and stages
                # nothing, so it gates committed work only.
                check_reasons.append(
                    "a linked worktree's make check accepts a clean committed "
                    "snapshot; commit every intended change first"
                )

    return GateReadiness(
        dirty=dirty,
        check=CommandReadiness(not check_reasons, tuple(check_reasons)),
        test_all=CommandReadiness(not test_all_reasons, tuple(test_all_reasons)),
    )


def _bounded_text(value: str, maximum_bytes: int) -> str:
    encoded = value.encode("utf-8")
    if len(encoded) <= maximum_bytes:
        return value
    marker = "…"
    prefix = encoded[: maximum_bytes - len(marker.encode("utf-8"))].decode(
        "utf-8", errors="ignore"
    )
    return prefix + marker


def machine_readiness(readiness: GateReadiness) -> dict[str, object]:
    """The readiness half of `make gate-info GATE_INFO_FORMAT=json`."""

    return {
        "schema_version": 3,
        "ready_to_gate": readiness.check.ready,
        "commands": {
            "check": {
                "ready": readiness.check.ready,
                "reasons": list(readiness.check.reasons),
            },
            "test_all": {
                "ready": readiness.test_all.ready,
                "reasons": list(readiness.test_all.reasons),
            },
        },
        "working_tree_dirty": readiness.dirty,
    }


def _print_readiness(label: str, readiness: CommandReadiness) -> None:
    print(f"{label}: {'yes' if readiness.ready else 'no'}")
    for reason in readiness.reasons:
        print(f"  - {reason}")


def print_human_readiness(readiness: GateReadiness) -> None:
    print("SeedDesk authoritative gate readiness")
    _print_readiness("Ready to gate with make check", readiness.check)
    _print_readiness("Ready to run make test-all directly", readiness.test_all)
    print(f"Working tree dirty: {'yes' if readiness.dirty else 'no'}")
    print(
        "Inspection only: no build, test, acceptance record, or broker action was performed."
    )


def _arguments() -> argparse.Namespace:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--root", type=Path, required=True)
    parser.add_argument("--worktree", type=Path)
    mode = parser.add_mutually_exclusive_group(required=True)
    mode.add_argument(
        "--describe",
        choices=("human", "json"),
        help="report whether make check and make test-all would get as far as their jobs",
    )
    mode.add_argument(
        "--require-exact-mutator-snapshot",
        action="store_true",
        help="refuse unless the checkout is a clean committed snapshot",
    )
    mode.add_argument(
        "--require-clean-worktree-commit",
        action="store_true",
        help="refuse a linked worktree's own make check unless the checkout is a clean committed snapshot",
    )
    return parser.parse_args()


def main() -> int:
    arguments = _arguments()
    try:
        if arguments.require_exact_mutator_snapshot:
            return 0 if require_exact_mutator_snapshot(arguments.root) else 1
        if arguments.require_clean_worktree_commit:
            return 0 if require_clean_worktree_commit(arguments.root) else 1
        worktree = arguments.worktree
        if worktree is None and os.environ.get("SEEDDESK_MUTATOR_WORKTREE"):
            worktree = Path(os.environ["SEEDDESK_MUTATOR_WORKTREE"])
        readiness = inspect(arguments.root, worktree=worktree, environment=os.environ)
    except ReadinessError as error:
        if arguments.describe == "json":
            print(json.dumps({"schema_version": 3, "ready_to_gate": False,
                              "readiness_error": _bounded_text(str(error), 4096)},
                             ensure_ascii=False, sort_keys=True, separators=(",", ":")))
        else:
            print(f"SeedDesk gate readiness: {error}", file=sys.stderr)
        return 1
    if arguments.describe == "json":
        print(json.dumps(machine_readiness(readiness), ensure_ascii=False, sort_keys=True,
                         separators=(",", ":")))
    else:
        print_human_readiness(readiness)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
