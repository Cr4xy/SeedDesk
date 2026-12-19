#!/usr/bin/env python3
"""Merge the exact advertised official SeedDesk commit and gate the result.

Formatting and the gates run the incoming tree's own code. The person reads
the incoming changes in the chat's Changes card before pressing Send, and
every failure stops for them: no model is started on unconfirmed code. A
change to AGENTS.md is named in the opening, before Send, rather than here.
Where the official commit simply extends this branch, it is taken as it is,
with no merge commit.
"""

from __future__ import annotations

import argparse
from pathlib import Path
import sys

_SCRIPTS_DIRECTORY = Path(__file__).resolve().parent
if str(_SCRIPTS_DIRECTORY) not in sys.path:
    sys.path.insert(0, str(_SCRIPTS_DIRECTORY))
import official_updates  # noqa: E402
import rust_toolchain  # noqa: E402
from scripted_turn_support import (  # noqa: E402
    Log, TurnFailure, commit_everything, git, run, run_the_gate, say, worktree_is_clean, write_result,
)


def prepare_moved_pin(log: Log, root: Path, base: str) -> None:
    """Install the merged tree's Rust release in this chat's own store when
    the update moved the pin. The host installed it for the account, which the
    Test Worker Pool plans with; the sandbox sees only canonical's release."""
    if not (root / rust_toolchain.PIN_FILE).is_file():
        return
    pin = rust_toolchain.read_pin(root)
    if pin == rust_toolchain.revision_pin(root, base):
        return
    environment = rust_toolchain.rustup_environment()
    say(f"Preparing Rust {pin.release}, the release this update pins, in this chat.")
    try:
        rust_toolchain.prepare_toolchain(pin, pin.release, environment,
            lambda step, command: run(log, step, command, cwd=Path("/"), environment=environment))
    except rust_toolchain.ToolchainError as error:
        raise TurnFailure(f"preparing Rust {pin.release}", "rustup", str(error)) from error


def perform(log: Log, root: Path, target: str, progress: dict) -> dict:
    if not official_updates.OID.fullmatch(target):
        raise ValueError("The update must name the exact official commit its warning offered.")
    if not worktree_is_clean(root):
        raise ValueError("This chat has uncommitted work. It was preserved; inspect it before continuing.")
    # Scanning retains the target in the shared object database. A chat may
    # outlive that observation, so fetch only its exact target if necessary.
    available = official_updates.git(root, "cat-file", "-e", f"{target}^{{commit}}", allow_failure=True)
    if available.returncode:
        say("Fetching the exact official commit this update offered.")
        log.write(f"Fetching official commit {target} from {official_updates.UPSTREAM}\n")
        official_updates.git(root, "fetch", "--no-tags", "--no-write-fetch-head",
            "--no-recurse-submodules", official_updates.UPSTREAM, target)
    base = git(root, "rev-parse", "HEAD").strip()
    if official_updates.is_ancestor(root, target, base):
        return {"outcome": "succeeded", "nothing_to_do": True,
                "summary": "This checkout already includes the advertised official update.", **progress}
    common = official_updates.git(root, "merge-base", base, target, allow_failure=True)
    if common.returncode:
        raise ValueError("This checkout and the official update have no readable shared history. No files were changed.")
    progress["applied_summary"] = f"Integrating official SeedDesk commit {target}."
    if official_updates.is_ancestor(root, base, target):
        say("This branch has no commits the official version lacks, so it moves to the official commit as it is.")
        run(log, "taking the official update", ["/usr/bin/git", "-c", "core.hooksPath=/dev/null",
            "merge", "--ff-only", "--no-autostash", target], cwd=root)
        progress["commits"].append(target)
        prepare_moved_pin(log, root, base)
        say("Formatting the official source; anything it changes is committed separately.")
        run(log, "formatting the official update", ["make", "fmt"], cwd=root)
        if not worktree_is_clean(root):
            progress["commits"].append(commit_everything(log, root, "committing the formatted official update",
                f"Format official SeedDesk update {target[:12]}\n"))
    else:
        say("Merging the advertised official changes into this checkout, keeping both histories.")
        run(log, "merging the official update", ["/usr/bin/git", "-c", "core.hooksPath=/dev/null",
            "merge", "--no-ff", "--no-commit", "--no-autostash", target], cwd=root)
        prepare_moved_pin(log, root, base)
        say("Formatting the combined source before committing the update.")
        run(log, "formatting the official update", ["make", "fmt"], cwd=root)
        progress["commits"].append(commit_everything(log, root, "committing the official update",
            f"Merge official SeedDesk update {target[:12]}\n"))
    if not official_updates.is_ancestor(root, target, git(root, "rev-parse", "HEAD").strip()):
        raise ValueError("The update did not retain official ancestry; it cannot be offered.")
    say("Checking changed tests for flakes before the authoritative gate.")
    run(log, "checking the official update's tests for flakes", ["make", "flake-gate"], cwd=root)
    run_the_gate(log, root, "Record files generated by the official SeedDesk update\n", progress["commits"])
    return {"outcome": "succeeded", "nothing_to_do": False,
            "summary": "The official changes were integrated into this checkout and the gate passed.", **progress}


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--root", required=True, type=Path)
    parser.add_argument("--log", required=True, type=Path)
    parser.add_argument("--result", required=True, type=Path)
    parser.add_argument("--upstream-commit", required=True)
    arguments = parser.parse_args()
    log = Log(arguments.log)
    progress = {"commits": [], "applied_summary": f"The prepared official target is {arguments.upstream_commit}."}
    try:
        document = perform(log, arguments.root.resolve(), arguments.upstream_commit, progress)
    except (TurnFailure, OSError, ValueError) as error:
        failure = error if isinstance(error, TurnFailure) else TurnFailure("integrating the official update", "official update", str(error))
        log.write(f"\nfailed while {failure.step}: {failure.detail}\n")
        document = {"outcome": "failed", "step": failure.step, "command": failure.command,
                    "output_tail": failure.detail, "hand_over": False, **progress}
        say(f"The official update stopped while {failure.step}. No model was started.")
    finally:
        log.close()
    write_result(arguments.result, {**document, "log": str(arguments.log)})
    return 0 if document["outcome"] == "succeeded" else 1


if __name__ == "__main__":
    raise SystemExit(main())
