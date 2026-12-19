#!/usr/bin/env python3
"""Upgrade SeedDesk's Rust toolchain and dependencies, then gate them together.

The ordinary update warning prepares this scripted first turn. Both upgrades
use their existing policy and publication machinery, with one final gate for
the combined clean commit. Every failure hands the exact evidence and retained
work to the chat's model. A release younger than 30 days enters only when the
person approves that exact release in a conversation with an agent.
"""

from __future__ import annotations

import argparse
from pathlib import Path
import sys

_SCRIPTS_DIRECTORY = Path(__file__).resolve().parent
if str(_SCRIPTS_DIRECTORY) not in sys.path:
    sys.path.insert(0, str(_SCRIPTS_DIRECTORY))
import dependency_upgrade_turn as dependencies  # noqa: E402
import rust_toolchain_upgrade_turn as rust  # noqa: E402
from scripted_turn_support import Log, TurnFailure, run_the_gate, say, write_result  # noqa: E402


class Progress:
    def __init__(self) -> None:
        self.rust = rust.Progress()
        self.dependencies = dependencies.Progress()
        self.commits: list[str] = []

    def document(self) -> dict[str, object]:
        dependency_progress = self.dependencies.document()
        return {
            **dependency_progress,
            "applied_summary": self.rust.applied_summary + "\n" + self.dependencies.applied_summary,
            "changed_paths": sorted(set(self.rust.changed_paths + self.dependencies.changed_paths)),
            "commits": list(dict.fromkeys(self.rust.commits + dependency_progress["commits"] + self.commits)),
        }


def perform(log: Log, root: Path, progress: Progress) -> dict[str, object]:
    rust_result = rust.perform(log, root, progress.rust, gate=False)
    dependency_result = dependencies.perform(
        log, root, log.path.parent / "dependency-upgrade", progress.dependencies, gate=False,
    )
    nothing_to_do = rust_result["nothing_to_do"] and dependency_result["nothing_to_do"]
    if not nothing_to_do:
        run_the_gate(log, root, "Record what the combined SeedDesk update generated\n", progress.commits)
    return {
        "outcome": "succeeded",
        "nothing_to_do": nothing_to_do,
        "summary": (
            "Rust and dependencies are already up to date under SeedDesk's update policy."
            if nothing_to_do else "The Rust and dependency update finished, and the gate passed."
        ),
        **progress.document(),
    }


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--root", type=Path, required=True)
    parser.add_argument("--log", type=Path, required=True)
    parser.add_argument("--result", type=Path, required=True)
    arguments = parser.parse_args()
    log = Log(arguments.log)
    progress = Progress()
    try:
        document = perform(log, arguments.root.resolve(), progress)
    except (TurnFailure, OSError, ValueError) as error:
        failure = error if isinstance(error, TurnFailure) else TurnFailure(
            "updating Rust and dependencies", "project upgrade", str(error),
        )
        log.write(f"\nfailed while {failure.step}: {failure.detail}\n")
        write_result(arguments.result, {
            "outcome": "failed", "step": failure.step, "command": failure.command,
            "output_tail": failure.detail, "log": str(arguments.log),
            "hand_over": True, **progress.document(),
        })
        say(f"The update stopped while {failure.step}. This chat's model will take over.")
        return 1
    finally:
        log.close()
    write_result(arguments.result, {**document, "log": str(arguments.log)})
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
