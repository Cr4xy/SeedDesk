#!/usr/bin/env python3
"""Record a chat's demo script: `make scene SCRIPT=<path> NAME=<scene> [TAKE=<take>] [VERIFY=1]`.

The makefile in a Mutator chat's workspace runs this, from canonical's copy,
whether the chat has a SeedDesk worktree, only asset repository worktrees or no worktree.
It keeps the script and the `INPUTS` manifest naming it in the workspace's
`external/scenes/<scene>/`, which lies outside every checkout, and submits

    make focused INPUTS=external/scenes/<scene>/inputs.json \\
        CMD='make footage SCRIPT="$SEEDDESK_DIAGNOSTIC_INPUTS/script.footage" OUT=.artifacts/footage/<scene>/<take>' \\
        EXPORT=.artifacts/footage/<scene>/<take>

so nothing is written into a checkout's sources: a changed checkout shares no
builds, and its recording compiles everything itself. Each recording goes to a
folder of its own, the next free `take-<n>` unless TAKE names a new one. Once a
take has arrived whole, the scene's numbered takes are tidied: the newest two
whole ones stay, and older whole ones and earlier takes that never arrived
whole (a failed or abandoned recording) go. Takes named otherwise stay.

A scene shows a hand at work, so each line that acts at once (`move`, `ask`)
is named first, as a warning. `docs/agents/reference/FOOTAGE.md` describes the
scripts; this records and accepts nothing itself.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import sys

SCRIPTS = Path(__file__).resolve().parent
if os.fspath(SCRIPTS) not in sys.path:
    sys.path.insert(0, os.fspath(SCRIPTS))

import atomic_file  # noqa: E402
import footage  # noqa: E402

SCENES = Path("external") / "scenes"
SCRIPT_FILE = "script.footage"
MANIFEST_FILE = "inputs.json"
#: A scene's or take's name: one folder name EXPORT takes (focused_admission.py).
NAME = re.compile(r"[A-Za-z0-9_][A-Za-z0-9._-]{0,63}")
TAKE = re.compile(r"take-([0-9]+)")
#: A script's words, quoted ones whole (`script.rs`, `split`).
WORD = re.compile(r'"(?:[^"\\]|\\.)*"?|[^\s"]+')
#: The lines whose text runs on until a marker line of their own.
BLOCKS = ("file", "chat", "reply")
INSTANT = {
    "move": "`move` makes the pointer jump; use `glide`/`click TARGET` in scenes",
    "ask": "`ask` makes the message appear at once; `type` it into the chat's field and `key enter` in scenes",
}
#: What make hands a recipe's own make: this one's goal is another.
MAKE_VARIABLES = ("MAKEFLAGS", "MFLAGS", "MAKELEVEL", "MAKEOVERRIDES", "SCRIPT", "NAME", "TAKE", "VERIFY",
                  "INPUTS", "CMD", "EXPORT", "OUT")


class SceneError(Exception):
    pass


def words(line: str) -> list[str]:
    found: list[str] = []
    for match in WORD.finditer(line):
        if match.group().startswith("#"):
            break
        found.append(match.group())
    return found


def warnings(text: str) -> list[str]:
    said: list[str] = []
    end: str | None = None
    for number, line in enumerate(text.splitlines(), 1):
        if end is not None:
            if line.rstrip() == end:
                end = None
            continue
        line_words = words(line)
        if not line_words:
            continue
        if line_words[0] in INSTANT:
            said.append(f"Line {number}: {INSTANT[line_words[0]]}")
        elif line_words[0] in BLOCKS:
            end = next((word[2:] for word in line_words[1:] if word.startswith("<<") and len(word) > 2), None)
    return said


def require_name(variable: str, value: str) -> str:
    if NAME.fullmatch(value) is None:
        raise SceneError(f"{variable}={value} must be one folder name: letters, digits, '.', '_' and '-', not "
                         "starting with '.' or '-'")
    return value


def require_unchanged_sources(workspace: Path, script: Path) -> None:
    def git(*arguments: str) -> str | None:
        finished = subprocess.run(
            ["git", "-C", os.fspath(script.parent), *arguments], capture_output=True, text=True, check=False,
            stdin=subprocess.DEVNULL, env={**os.environ, "GIT_OPTIONAL_LOCKS": "0"})
        return finished.stdout if finished.returncode == 0 else None

    top = (git("rev-parse", "--show-toplevel") or "").strip()
    if not top or workspace not in Path(top).resolve().parents:
        return
    if git("status", "--porcelain", "--untracked-files=all", "--", script.name):
        raise SceneError(f"{script} is an uncommitted change of {top}, and a recording from a changed checkout "
                         "compiles everything itself. Keep the script outside every worktree, such as in "
                         f"{workspace / 'external'}.")


def next_take(takes: Path) -> str:
    numbers = [int(match.group(1)) for entry in (takes.iterdir() if takes.is_dir() else ())
               if (match := TAKE.fullmatch(entry.name))]
    return f"take-{max(numbers, default=0) + 1}"


def record(command: list[str], environment: dict[str, str], workspace: Path) -> int:
    return subprocess.run(command, env=environment, cwd=workspace, check=False).returncode


def tidy_takes(takes: Path, made: str) -> list[str]:
    """Once `made` arrived whole in `takes`, remove the numbered takes before it that never arrived whole and the
    whole ones but the newest `footage.KEPT_TAKES`, `made` among them. Answers the names removed."""
    newest = TAKE.fullmatch(made)
    numbered = []
    for entry in takes.iterdir():
        match = TAKE.fullmatch(entry.name)
        if match and entry.name != made and entry.is_dir() and not entry.is_symlink():
            numbered.append((int(match.group(1)), entry))
    kept, removed = 1, []
    for number, take in sorted(numbered, reverse=True):
        if footage.arrived_whole(take):
            if kept < footage.KEPT_TAKES:
                kept += 1
                continue
        elif newest is None or number > int(newest.group(1)):
            # A later take that has not arrived may still be on its way.
            continue
        shutil.rmtree(take)
        removed.append(take.name)
    return removed


def keep_inputs(workspace: Path, scene: str, script: bytes) -> str:
    if (workspace / SCENES.parts[0] / ".git").exists():
        raise SceneError(f"{workspace / SCENES.parts[0]} is a worktree, so a scene cannot be kept there")
    folder = SCENES / scene
    (workspace / folder).mkdir(parents=True, exist_ok=True)
    source = folder / SCRIPT_FILE
    if not (workspace / source).is_file() or (workspace / source).read_bytes() != script:
        atomic_file.write_bytes(workspace / source, script)
    manifest = {"schema": 1, "files": [{
        "name": SCRIPT_FILE, "source": source.as_posix(), "size_bytes": len(script),
        "sha256": hashlib.sha256(script).hexdigest()}]}
    atomic_file.write_text(workspace / folder / MANIFEST_FILE, json.dumps(manifest) + "\n", encoding="utf-8")
    return (folder / MANIFEST_FILE).as_posix()


def focused(manifest: str, output: str, *, verify: bool) -> list[str]:
    line = f'make footage SCRIPT="$SEEDDESK_DIAGNOSTIC_INPUTS/{SCRIPT_FILE}" OUT={output}'
    return ["make", "--no-print-directory", "focused", f"INPUTS={manifest}",
            f"CMD={line}{' VERIFY=1' if verify else ''}", f"EXPORT={output}"]


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--workspace", type=Path, required=True, help="the chat's workspace")
    parser.add_argument("--checkout", type=Path, required=True,
                        help="where the recording runs: the SeedDesk worktree or the gate checkout")
    parser.add_argument("--script", default="", help="the demo script, from the workspace")
    parser.add_argument("--name", default="", help="the scene's name")
    parser.add_argument("--take", default="", help="the take's folder; the next free take-<n> when empty")
    parser.add_argument("--verify", default="", help="1: record twice and compare")
    arguments = parser.parse_args(argv)
    try:
        if not arguments.script or not arguments.name:
            raise SceneError("usage: make scene SCRIPT=<path in the workspace> NAME=<scene> [TAKE=<take>] [VERIFY=1]")
        workspace = arguments.workspace.resolve()
        scene = require_name("NAME", arguments.name)
        if arguments.verify not in ("", "0", "1"):
            raise SceneError("VERIFY is 1 or unset")
        script = (workspace / arguments.script).resolve()
        if not script.is_file():
            raise SceneError(f"{arguments.script} is not a script file")
        try:
            # The recording's inputs hold the script alone, so the output
            # files its `shell … from "FILE"` lines name, beside it in the
            # scene's folder, are written into it here.
            text = footage.inline_shell_outputs(script.read_bytes().decode("utf-8"), script.parent).encode("utf-8")
            found = warnings(text.decode("utf-8"))
        except UnicodeDecodeError:
            raise SceneError(f"{arguments.script} is not UTF-8 text") from None
        except footage.FootageError as error:
            raise SceneError(str(error)) from None
        require_unchanged_sources(workspace, script)
        takes = Path(".artifacts/footage") / scene
        kept = workspace / arguments.checkout / takes
        take = require_name("TAKE", arguments.take) if arguments.take else next_take(kept)
        if (kept / take).exists():
            raise SceneError(f"{kept / take} exists and a recording would replace it; name a new TAKE, or leave "
                             "TAKE out for the next free one")
        manifest = keep_inputs(workspace, scene, text)
    except (SceneError, OSError) as error:
        print(f"make scene: {error}", file=sys.stderr)
        return 2
    for warning in found:
        print(f"make scene: warning: {warning}", file=sys.stderr)
    output = (takes / take).as_posix()
    print(f"make scene: recording {scene} as {take}; it arrives in {kept / take}", flush=True)
    sys.stderr.flush()
    environment = {name: value for name, value in os.environ.items() if name not in MAKE_VARIABLES}
    status = record(focused(manifest, output, verify=arguments.verify == "1"), environment, workspace)
    if status == 0 and footage.arrived_whole(kept / take):
        try:
            removed = tidy_takes(kept, take)
        except OSError as error:
            print(f"make scene: the older takes in {kept} were left alone: {error}", file=sys.stderr)
        else:
            if removed:
                print(f"make scene: removed the older takes {', '.join(removed)}; the newest "
                      f"{footage.KEPT_TAKES} whole ones stay", flush=True)
    return status


if __name__ == "__main__":
    sys.exit(main())
