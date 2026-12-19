#!/usr/bin/python3
"""
Sandbox-only git wrapper where common refs stay read-only: files-ref backend locks common
packed-refs to delete private operation refs, and Git 2.53 does so after every commit.
Finish cleanup only for successful commands (never unfinished operations); outside the sandbox with
native Git pinned beside it, this is not a Git entry point.
"""

import json
import os
from pathlib import Path
import re
import signal
import stat
import subprocess
import sys


NATIVE = "/run/seeddesk-native-git"
DIRECTORIES = "SEEDDESK_PRIVATE_GIT_DIRECTORIES"
MARKERS = ("CHERRY_PICK_HEAD", "REVERT_HEAD", "AUTO_MERGE")
ACTIVE = ("MERGE_HEAD", "sequencer", "rebase-merge", "rebase-apply",
          "BISECT_START", "index.lock")
DEFAULTS = ["-c", "gc.auto=0", "-c", "maintenance.auto=false"]


def invocation(arguments):
    """
    Separates documented global options without reinterpreting command args; unknown/new options
    pass straight to native Git.
    --exec-path, help, aliases, and non-mutating commands need no cleanup interception.
    """
    index = 0
    while index < len(arguments):
        option = arguments[index]
        if not option.startswith("-"):
            return arguments[:index], option, arguments[index + 1:]
        if option in ("-C", "-c", "--git-dir", "--work-tree", "--namespace", "--config-env"):
            index += 2
        elif (option in ("--no-pager", "--paginate", "--no-optional-locks", "--literal-pathspecs",
                         "--glob-pathspecs", "--noglob-pathspecs", "--icase-pathspecs", "--no-replace-objects")
              or option.startswith(("--git-dir=", "--work-tree=", "--namespace=", "--config-env="))
              or option.startswith(("-C", "-c")) and len(option) > 2):
            index += 1
        else:
            break
    return [], None, []


def query(prefix, *arguments):
    result = subprocess.run([NATIVE, *DEFAULTS, *prefix, *arguments],
                            stdout=subprocess.PIPE, stderr=subprocess.DEVNULL,
                            close_fds=False, check=False)
    if result.returncode:
        raise ValueError("Git state query failed")
    return result.stdout.strip()


def marker_snapshot(directory):
    result = {}
    for name in MARKERS:
        path = directory / name
        try:
            descriptor = os.open(path, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK)
        except FileNotFoundError:
            continue
        with os.fdopen(descriptor, "rb") as source:
            metadata = os.fstat(source.fileno())
            if not stat.S_ISREG(metadata.st_mode) or metadata.st_size > 128:
                raise ValueError(f"invalid private marker: {path}")
            content = source.read(129)
        if not re.fullmatch(rb"(?:[0-9a-f]{40}|[0-9a-f]{64})\n?", content):
            raise ValueError(f"invalid private marker: {path}")
        result[name] = (metadata.st_dev, metadata.st_ino, content)
    return result


def finish(directory, prefix, before, command, arguments):
    # --quit deliberately forgets an operation while leaving its index/tree,
    # including conflicts, alone. Other successes must have no unmerged index.
    explicit = None
    if command in ("cherry-pick", "revert"):
        explicit = next((arg for arg in arguments if arg in ("--quit", "--abort", "--skip")), None)
    elif command == "merge" and arguments in (["--quit"], ["--abort"]):
        explicit = arguments[0]
    if any(os.path.lexists(directory / name) for name in ACTIVE):
        return None
    if explicit != "--quit" and query(prefix, "ls-files", "--unmerged", "-z"):
        return None
    markers = marker_snapshot(directory)
    if not markers:
        # Git 2.53 deletes AUTO_MERGE through that lock after every commit,
        # also when nothing, or this adapter's earlier cleanup, left one: with
        # no operation ref left, the refused deletion leaves nothing unfinished.
        return "absent"
    no_commit = command in ("cherry-pick", "revert") and any(
        arg in ("--no-commit", "-n") for arg in arguments)
    if not explicit and not no_commit and before == query(prefix, "rev-parse", "--verify", "HEAD"):
        return None
    # Recheck the complete set before unlinking. Native Git has exited; a marker
    # replaced by another operation must never be mistaken for this one's state.
    if marker_snapshot(directory) != markers:
        return None
    for name in markers:
        (directory / name).unlink()
    return "removed"


def main(arguments):
    prefix, command, command_arguments = invocation(arguments)
    native = [NATIVE, *DEFAULTS, *arguments]
    if command not in ("cherry-pick", "revert", "commit", "merge"):
        os.execv(NATIVE, native)
    try:
        directory = Path(os.fsdecode(query(prefix, "rev-parse", "--absolute-git-dir")))
        allowed = json.loads(os.environ.get(DIRECTORIES, "[]"))
        if str(directory) not in allowed:
            os.execv(NATIVE, native)
        common = Path(os.fsdecode(query(prefix, "rev-parse", "--path-format=absolute", "--git-common-dir")))
        if directory.parent != common / "worktrees":
            os.execv(NATIVE, native)
        before = query(prefix, "rev-parse", "--verify", "HEAD")
    except (OSError, ValueError):
        os.execv(NATIVE, native)

    # Withhold only the exact known cleanup diagnostic. All other output stays
    # live, and every native failure keeps its status and diagnostics. Terminal
    # callers retain the terminal itself (editors/prompts must remain usable).
    failure = ("Unable to create '" + str(common / "packed-refs.lock")
               + "': Read-only file system\n")
    withheld = {(prefix + failure).encode(): 0 for prefix in (
        "error: ", "error: could not delete references: ")}
    terminal = sys.stderr.isatty()
    child = subprocess.Popen(native, stderr=None if terminal else subprocess.PIPE,
                             close_fds=False)
    try:
        if child.stderr is not None:
            while line := child.stderr.readline(65536):
                if line in withheld:
                    withheld[line] += 1
                else:
                    sys.stderr.buffer.write(line)
                    sys.stderr.buffer.flush()
        status = child.wait()
    finally:
        if child.poll() is None:
            child.kill()
        child.wait()
        if child.stderr is not None:
            child.stderr.close()
    cleaned = None
    if status == 0:
        try:
            cleaned = finish(directory, prefix, before, command, command_arguments)
        except (OSError, ValueError) as error:
            print(f"SeedDesk could not finish private Git cleanup: {error}", file=sys.stderr)
            status = 1
    if any(withheld.values()) and not cleaned:
        for line, count in withheld.items():
            for _ in range(count):
                sys.stderr.buffer.write(line)
        sys.stderr.buffer.flush()
        if status == 0:
            status = 1
    if terminal and cleaned == "removed":
        print("SeedDesk completed private Git operation cleanup.", file=sys.stderr)
    if status < 0:
        if -status not in (signal.SIGKILL, signal.SIGSTOP):
            signal.signal(-status, signal.SIG_DFL)
        os.kill(os.getpid(), -status)
    return status


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
