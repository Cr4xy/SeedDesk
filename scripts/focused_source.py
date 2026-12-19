"""Content receipts at focused Cargo admission and completion, never acceptance.

The matching request reader is gate/focused_source.rs. Fingerprints cover sorted
Git-visible paths, executable modes, symlink targets and file bytes, including
untracked inputs and excluding ignored outputs. They do not change the index.
"""
from __future__ import annotations

import argparse
import hashlib
import json
import os
from pathlib import Path
import stat
import subprocess
import time
import uuid

import atomic_file
from process_scope import command_main, supervise

REQUEST_ENV = "SEEDDESK_FOCUSED_SOURCE_REQUEST"
MARKER = "SEEDDESK_FOCUSED_SOURCE "


def git(root, *arguments):
    return subprocess.run(["/usr/bin/git", "--no-optional-locks", "-C", os.fspath(root), *arguments],
                          check=True, stdout=subprocess.PIPE, stderr=subprocess.PIPE).stdout


def stamp(info):
    return info.st_dev, info.st_ino, info.st_mode, info.st_size, info.st_mtime_ns, info.st_ctime_ns


def paths(root):
    return sorted(set(git(root, "ls-files", "-z", "--cached", "--others", "--exclude-standard").split(b"\0")) - {b""})


def checkout(root):
    head = git(root, "rev-parse", "HEAD").decode().strip()
    listing = paths(root)
    digest = hashlib.sha256(b"seeddesk-focused-source-v1\0")
    for name in listing:
        source = os.path.join(os.fsencode(root), name)
        try:
            before = os.lstat(source)
        except FileNotFoundError:
            continue
        if stat.S_ISLNK(before.st_mode):
            mode, content = b"120000", hashlib.sha256(os.readlink(source)).digest()
        elif stat.S_ISREG(before.st_mode):
            mode = b"100755" if before.st_mode & 0o111 else b"100644"
            file_digest = hashlib.sha256()
            fd = os.open(source, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK | os.O_CLOEXEC)
            with os.fdopen(fd, "rb") as stream:
                if stamp(before) != stamp(os.fstat(stream.fileno())):
                    raise ValueError("source changed during collection")
                while block := stream.read(1024 * 1024):
                    file_digest.update(block)
                if stamp(before) != stamp(os.fstat(stream.fileno())):
                    raise ValueError("source changed during collection")
            content = file_digest.digest()
        else:
            raise ValueError("unsupported source entry")
        if stamp(before) != stamp(os.lstat(source)):
            raise ValueError("source changed during collection")
        digest.update(name + b"\0" + mode + b"\0" + content)
    if listing != paths(root) or head != git(root, "rev-parse", "HEAD").decode().strip():
        raise ValueError("source changed during collection")
    return {"head": head, "fingerprint": digest.hexdigest(),
            "dirty": bool(git(root, "status", "--porcelain", "--untracked-files=all"))}


def identity(root):
    import app_location
    source = checkout(root)
    source["repositories"] = [dict(name=repository.name, **checkout(repository.checkout))
                              for repository in sorted(app_location.host_repositories(), key=lambda item: item.name)]
    return source


def observe(root):
    try:
        return identity(root)
    except (OSError, ValueError, subprocess.SubprocessError):
        # A missing receipt is explicit evidence, never a reason to lose a useful
        # dirty diagnostic or to claim the request's source was compiled.
        return None


def emit(event, phase, command, source, root=None):
    record = dict(schema=1, event=event, phase=phase, command=command, source=source, at=time.monotonic_ns())
    attempt = os.environ.get("SEEDDESK_DIAGNOSTIC_ID", "")
    if root is not None and len(attempt) in (32, 64) and all(character in "0123456789abcdef" for character in attempt):
        try:
            path = root / ".artifacts/focused-source" / attempt / f"{phase}.{event}.json"
            path.parent.mkdir(parents=True, exist_ok=True)
            atomic_file.write_text(path, json.dumps(record, separators=(",", ":")))
        except OSError:
            pass  # The log still carries the receipt if artifact storage failed.
    print(MARKER + json.dumps(record, separators=(",", ":")), flush=True)


def run(root, command, arguments):
    phase = uuid.uuid4().hex
    emit("start", phase, command, observe(root), root)
    try:
        environment = {name: value for name, value in os.environ.items()
                       if name not in (REQUEST_ENV, "SEEDDESK_DIAGNOSTIC_ID")}
        return supervise(arguments, environment=environment).exit_code
    finally:
        emit("end", phase, command, observe(root), root)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--root", type=Path, required=True)
    parser.add_argument("--command", required=True)
    parser.add_argument("arguments", nargs=argparse.REMAINDER)
    arguments = parser.parse_args()
    command = arguments.arguments[1:] if arguments.arguments[:1] == ["--"] else arguments.arguments
    if not command:
        parser.error("a phase needs its command after --")
    return run(arguments.root, arguments.command, command)


if __name__ == "__main__":
    raise SystemExit(command_main(main))
