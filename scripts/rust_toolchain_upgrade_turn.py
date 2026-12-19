#!/usr/bin/env python3
"""Move SeedDesk to the newest stable Rust release without a model, as far as
that goes.

This is the program a Rust upgrade chat runs as its first turn. It asks Rust's
release server for the current stable release and, when that is newer than the
release `rust-toolchain.toml` pins, installs it beside the pinned one with the
pin's profile and components, removes installed releases older than the
pinned one, moves the pin, formats the code with the new rustfmt, commits, and
finishes with the authoritative clean-commit `make check`.

Before it starts, the Mutator has already installed that release outside this
chat's sandbox, where the gate's jobs build (`rust_toolchain_hosts.py`); the
sandbox's own store, which `make fmt` uses here, is separate.

Installing changes nothing any build uses: every build names the release its
own checkout pins, so the new release is unused until the pin moves, and the
pin moves only in this chat's own commit. Once the pin has moved, the rest is
work a model can finish: when formatting, committing or the gate fails, the
result document says so with `hand_over`, and the Mutator starts the chat's
model with the failure instead of stopping. A failure before that — the
release server unreachable, the download failing — stops without a model.

Everything it prints on standard output is a plain sentence the chat shows its
reader; the complete output of every command it runs, the gate's included,
goes to the log file named by `--log`.
"""

from __future__ import annotations

import argparse
from pathlib import Path
import sys


_SCRIPTS_DIRECTORY = Path(__file__).resolve().parent
if str(_SCRIPTS_DIRECTORY) not in sys.path:
    sys.path.insert(0, str(_SCRIPTS_DIRECTORY))
import rust_toolchain  # noqa: E402
from scripted_turn_support import (  # noqa: E402
    Log,
    TurnFailure,
    changed_paths,
    commit_everything,
    run,
    run_the_gate,
    say,
    write_result,
)


class Progress:
    """What this run has already changed, for the model that takes it over."""

    def __init__(self) -> None:
        self.applied_summary = "Nothing had been changed in this checkout when it stopped."
        self.changed_paths: list[str] = []
        self.commits: list[str] = []
        #: Whether the pin has moved. From then on a failure is work for the
        #: chat's model; before it, nothing in the checkout has changed.
        self.pin_moved = False

    def document(self) -> dict[str, object]:
        return {
            "applied_summary": self.applied_summary,
            "changed_paths": list(self.changed_paths),
            "commits": list(self.commits),
        }


def commit_message(pinned: str, published: str) -> str:
    return (
        f"Build SeedDesk with Rust {published}\n\n"
        f"{rust_toolchain.PIN_FILE} pinned Rust {pinned}. The Mutator's Rust upgrade\n"
        f"installed Rust {published} beside it, moved the pin, and formatted the\n"
        "code with the new release's rustfmt.\n"
    )


def remove_older_releases(log: Log, keep_from: str, environment: dict[str, str]) -> list[str]:
    """Remove the installed exact releases older than `keep_from`, the release
    the pin named before this upgrade. A release that cannot be removed stays
    installed; that costs disk space and nothing else."""

    try:
        older = rust_toolchain.releases_to_remove(rust_toolchain.installed_releases(environment), keep_from)
    except rust_toolchain.ToolchainError as error:
        log.write(f"\nCould not list the installed toolchains: {error}\n")
        say("Could not list the installed Rust releases, so none was removed.")
        return []
    removed = []
    for release in older:
        say(f"Removing Rust {release}, which is older than Rust {keep_from}.")
        try:
            run(log, f"removing Rust {release}", rust_toolchain.rustup_command("toolchain", "uninstall", release),
                cwd=Path("/"), environment=environment)
        except TurnFailure:
            say(f"Rust {release} could not be removed and stays installed.")
            continue
        removed.append(release)
    return removed


def perform(log: Log, root: Path, progress: Progress, *, gate: bool = True) -> dict[str, object]:
    try:
        pin = rust_toolchain.read_pin(root)
    except rust_toolchain.PinError as error:
        raise TurnFailure("reading the release this checkout pins", rust_toolchain.PIN_FILE, str(error)) from error
    say("Asking Rust's release server which stable release is current.")
    try:
        published = rust_toolchain.fetch_published()
    except rust_toolchain.ToolchainError as error:
        raise TurnFailure("asking Rust's release server for its current stable release",
                          rust_toolchain.RELEASE_MANIFEST_URL, str(error)) from error
    if rust_toolchain.release_key(published) <= rust_toolchain.release_key(pin.release):
        say(f"SeedDesk already builds with Rust {pin.release}, and Rust has published nothing newer.")
        return {
            "outcome": "succeeded",
            "nothing_to_do": True,
            "summary": f"SeedDesk already builds with Rust {pin.release}. Nothing was changed.",
            **progress.document(),
        }

    try:
        environment = rust_toolchain.rustup_environment()
        say(f"Preparing Rust {published} beside Rust {pin.release}, including every pinned component.")
        rust_toolchain.prepare_toolchain(
            pin, published, environment,
            lambda step, command: run(log, step, command, cwd=Path("/"), environment=environment))
    except rust_toolchain.ToolchainError as error:
        raise TurnFailure(f"preparing Rust {published}", "rustup", str(error)) from error
    removed = remove_older_releases(log, pin.release, environment)

    rust_toolchain.write_release(root, published)
    root_toolchain_script = root / "root" / "scripts" / "rust_toolchain.py"
    if root_toolchain_script.is_file():
        # Update the privileged tree's pin through its own process interface so
        # no user-space script imports or writes into `root/` directly.
        run(
            log,
            f"moving root/rust-toolchain.toml to Rust {published}",
            [
                "/usr/bin/python3",
                "-I",
                "-B",
                str(root_toolchain_script),
                "set-release",
                "--root",
                str(root),
                "--release",
                published,
            ],
            cwd=root,
        )
    progress.pin_moved = True
    progress.applied_summary = (
        f"Rust {published} is installed, and {rust_toolchain.PIN_FILE} pins it instead of Rust {pin.release}."
    )
    progress.changed_paths = changed_paths(root)
    say(f"{rust_toolchain.PIN_FILE} now pins Rust {published}. Formatting the code with its rustfmt.")
    run(log, f"formatting the code with Rust {published}'s rustfmt", ["make", "fmt"], cwd=root)
    progress.changed_paths = changed_paths(root)
    formatted = [path for path in progress.changed_paths if path not in {rust_toolchain.PIN_FILE, "root/rust-toolchain.toml"}]
    if formatted:
        progress.applied_summary += f" Its rustfmt reformatted {len(formatted)} file(s)."
    say("Committing the new pin.")
    progress.commits.append(commit_everything(log, root, "committing the new pin", commit_message(pin.release, published)))
    if gate:
        run_the_gate(log, root, f"Record what the Rust {published} build generated\n", progress.commits)
    removed_text = f" Removed Rust {', '.join(removed)}." if removed else ""
    return {
        "outcome": "succeeded",
        "nothing_to_do": False,
        "summary": (
            f"SeedDesk now pins Rust {published} instead of Rust {pin.release}. "
            f"{'The gate passed. ' if gate else ''}Commits: {', '.join(progress.commits)}.{removed_text}"
        ),
        **progress.document(),
    }


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--root", type=Path, required=True)
    parser.add_argument("--log", type=Path, required=True)
    parser.add_argument("--result", type=Path, required=True)
    arguments = parser.parse_args()
    root = arguments.root.resolve()
    log = Log(arguments.log)
    progress = Progress()
    try:
        document = perform(log, root, progress)
    except TurnFailure as failure:
        log.write(f"\nfailed while {failure.step}\n")
        write_result(arguments.result, {
            "outcome": "failed",
            "step": failure.step,
            "command": failure.command,
            "output_tail": failure.detail,
            "log": str(arguments.log),
            "hand_over": progress.pin_moved,
            **progress.document(),
        })
        say(f"The Rust upgrade stopped while {failure.step}.")
        return 1
    finally:
        log.close()
    document["log"] = str(arguments.log)
    write_result(arguments.result, document)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
