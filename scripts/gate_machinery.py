"""The gate machinery's contract with the checkout whose jobs it runs.

Machinery configuration (location defaults, tool selectors and host profiles)
may live beside these scripts. Apps, sources, job definitions, mappings and
recipe inputs always belong to the explicitly supplied checkout root.

An authoritative gate in a Mutator chat runs canonical's newest machinery when
it fits the branch, so a fix to the machinery reaches every chat once it lands
rather than once each chat merges canonical. The chat's build broker binds
canonical's read-only copy of one exact commit into the gate's sandbox and
names it in `SEEDDESK_GATE_MACHINERY` and `SEEDDESK_GATE_MACHINERY_COMMIT`;
`scripts/test-all.sh` asks `select` which machinery to run. Canonical's is
chosen only when the copy is readable, the branch shares history with its
commit and changed nothing under `scripts/` since their merge base, and both
sides declare the same `RECIPE_INTERFACE`. The copy the broker bound is
retired an hour after canonical moves past it, and a gate can run longer, so
`select` copies what the machinery needs into the checkout's `target/` first
and the gate runs from there. Otherwise the gate runs the branch's own
machinery, as every other gate does.
"""
from __future__ import annotations

import argparse
import ast
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
from typing import Mapping, NamedTuple

# Bump whenever the contract between machinery and checkout recipe scripts or
# records changes. Service handshakes are independent.
RECIPE_INTERFACE = 2

MACHINERY_ROOT = Path(__file__).resolve().parents[1]

# Named by the chat's build broker for an authoritative gate alone: canonical's
# read-only copy of one commit, and that commit.
MACHINERY_ENVIRONMENT = "SEEDDESK_GATE_MACHINERY"
MACHINERY_COMMIT_ENVIRONMENT = "SEEDDESK_GATE_MACHINERY_COMMIT"

# The machinery's own configuration, read beside its scripts rather than from
# the checkout it gates. A copy carries these with `scripts/`.
CONFIGURATION = ("src/locations.conf", "config/rustup-selector.json")

COPIES = Path("target/gate-machinery")
COMPLETE = ".complete"
_GIT_TIMEOUT = 120


class Selection(NamedTuple):
    root: Path
    reason: str


def declared_interface(scripts: Path) -> int | None:
    """Parse `RECIPE_INTERFACE` via AST rather than importing, so another machinery's code never
    executes in this interpreter.
    """
    try:
        tree = ast.parse((scripts / "gate_machinery.py").read_text(encoding="utf-8"))
    except (OSError, SyntaxError, UnicodeDecodeError, ValueError):
        return None
    for node in tree.body:
        if (isinstance(node, ast.Assign) and len(node.targets) == 1
                and isinstance(node.targets[0], ast.Name) and node.targets[0].id == "RECIPE_INTERFACE"
                and isinstance(node.value, ast.Constant) and type(node.value.value) is int):
            return node.value.value
    return None


def _is_commit(text: str) -> bool:
    return len(text) in (40, 64) and all(character in "0123456789abcdef" for character in text)


def _git(root: Path, *arguments: str) -> subprocess.CompletedProcess[str]:
    return subprocess.run(["git", "-C", os.fspath(root), *arguments], capture_output=True, text=True,
                          timeout=_GIT_TIMEOUT, check=False)


def _copy_tree(source: Path, destination: Path) -> None:
    """Copy a read-only tree as an ordinary writable one, keeping exec bits."""
    destination.mkdir()
    for entry in sorted(source.iterdir()):
        if entry.name == "__pycache__":
            continue
        target = destination / entry.name
        if entry.is_symlink():
            os.symlink(os.readlink(entry), target)
        elif entry.is_dir():
            _copy_tree(entry, target)
        else:
            shutil.copyfile(entry, target)  # atomic-write: exempt staged below a directory renamed into place whole
            target.chmod(0o755 if entry.stat().st_mode & 0o111 else 0o644)


def _remove(path: Path) -> None:
    if path.is_symlink() or path.is_file():
        path.unlink()
    elif path.exists():
        shutil.rmtree(path)


def install(root: Path, copy: Path, commit: str) -> Path:
    """Install canonical's machinery for `commit` under target, reusing a complete copy of `commit`
    and removing all other commits' copies.
    """
    copies = root / COPIES
    destination = copies / commit
    if not (destination / COMPLETE).is_file():
        copies.mkdir(parents=True, exist_ok=True)
        staging = Path(tempfile.mkdtemp(prefix=".staging-", dir=copies))
        try:
            _copy_tree(copy / "scripts", staging / "scripts")
            for relative in CONFIGURATION:
                source = copy / relative
                if source.is_file():
                    (staging / relative).parent.mkdir(parents=True, exist_ok=True)
                    shutil.copyfile(source, staging / relative)  # atomic-write: exempt staged below a directory renamed into place whole
            (staging / COMPLETE).write_text(commit + "\n", encoding="utf-8")  # atomic-write: exempt staged below a directory renamed into place whole
            _remove(destination)
            os.rename(staging, destination)
        finally:
            _remove(staging)
    for entry in copies.iterdir():
        if entry.name != commit:
            _remove(entry)
    return destination


def select(root: Path, environment: Mapping[str, str] = os.environ) -> Selection:
    def own(why: str) -> Selection:
        return Selection(root, f"This gate runs this branch's own gate machinery: {why}.")

    offered = environment.get(MACHINERY_ENVIRONMENT, "")
    commit = environment.get(MACHINERY_COMMIT_ENVIRONMENT, "")
    if not offered:
        return own("no copy of canonical's machinery was offered to it")
    if not _is_commit(commit):
        return own(f"canonical's machinery was offered without a commit ({commit!r})")
    copy = Path(offered)
    entry = copy / "scripts/test_job_gate.py"
    if not entry.is_file() or not os.access(entry, os.R_OK):
        return own(f"canonical's copy at {copy} cannot be read")
    short = commit[:10]
    try:
        merge_base = _git(root, "merge-base", "HEAD", commit)
        if merge_base.returncode != 0:
            return own(f"it shares no history with canonical's {short}")
        base = merge_base.stdout.strip()
        changed = _git(root, "diff", "--quiet", base, "--", "scripts")
        if changed.returncode == 1:
            return own(f"it changed scripts/ since it last met canonical, at {base[:10]}")
        if changed.returncode != 0:
            return own(f"comparing its scripts/ with {base[:10]} failed: {changed.stderr.strip()}")
        untracked = _git(root, "ls-files", "--others", "--exclude-standard", "--", "scripts")
        if untracked.returncode != 0 or untracked.stdout.strip():
            return own("it holds files under scripts/ that Git does not track")
    except (OSError, subprocess.SubprocessError) as error:
        return own(f"Git could not compare it with canonical's {short}: {error}")
    theirs = declared_interface(copy / "scripts")
    if theirs != RECIPE_INTERFACE:
        return own(f"canonical's {short} declares recipe interface {theirs}, and this branch {RECIPE_INTERFACE}")
    try:
        destination = install(root, copy, commit)
    except OSError as error:
        return own(f"copying canonical's machinery into {COPIES} failed: {error}")
    return Selection(destination, f"This gate runs canonical's gate machinery from {short}, copied to "
                     f"{destination.relative_to(root)}: this branch changed nothing under scripts/ since "
                     f"{base[:10]}, and both declare recipe interface {RECIPE_INTERFACE}.")


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    commands = parser.add_subparsers(dest="command", required=True)
    choose = commands.add_parser("select", help="print the root whose scripts/ runs this gate")
    choose.add_argument("--root", type=Path, required=True)
    arguments = parser.parse_args(argv)
    selection = select(arguments.root)
    print(selection.reason, file=sys.stderr, flush=True)
    print(selection.root)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
