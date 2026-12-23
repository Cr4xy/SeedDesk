"""Content receipts at focused Cargo admission and completion, never acceptance.

The matching request reader is gate/focused_source.rs. Fingerprints cover sorted
Git-visible paths, executable modes, symlink targets and file bytes, including
untracked inputs and excluding ignored outputs. They do not change the index.
HEAD's tree already names each clean file's content by its Git object id, so
only a path `git status` reports is read, and hashed as Git would name it: a
dirty checkout and a commit of the same content share one fingerprint.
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


def status_of(root):
    """Everything that differs from HEAD, with Git's two status letters before each path."""
    return git(root, "status", "--porcelain", "-z", "--untracked-files=all", "--no-renames",
               "--ignore-submodules=dirty")


def records(output):
    return [record for record in output.split(b"\0") if record]


def blob(length):
    return hashlib.sha1(b"blob %d\0" % length, usedforsecurity=False)


def worktree_entry(source):
    """A path's mode and Git object id as it stands in the worktree, or None where it is gone."""
    try:
        before = os.lstat(source)
    except (FileNotFoundError, NotADirectoryError):
        return None
    if stat.S_ISLNK(before.st_mode):
        target = os.readlink(source)
        mode, content = b"120000", blob(len(target))
        content.update(target)
    elif stat.S_ISREG(before.st_mode):
        mode, content = b"100755" if before.st_mode & 0o111 else b"100644", blob(before.st_size)
        fd = os.open(source, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK | os.O_CLOEXEC)
        with os.fdopen(fd, "rb") as stream:
            if stamp(before) != stamp(os.fstat(stream.fileno())):
                raise ValueError("source changed during collection")
            while block := stream.read(1024 * 1024):
                content.update(block)
            if stamp(before) != stamp(os.fstat(stream.fileno())):
                raise ValueError("source changed during collection")
    else:
        raise ValueError("unsupported source entry")
    if stamp(before) != stamp(os.lstat(source)):
        raise ValueError("source changed during collection")
    return mode + b"\0" + content.hexdigest().encode()


def checkout(root):
    head = git(root, "rev-parse", "HEAD").decode().strip()
    status = status_of(root)
    entries = {}
    for record in records(git(root, "ls-tree", "-r", "-z", "--full-tree", head)):
        fields, name = record.split(b"\t", 1)
        mode, _kind, content = fields.split(b" ")
        entries[name] = mode + b"\0" + content
    for record in records(status):
        name = record[3:]
        path = os.path.join(os.fsencode(root), name)
        # A directory may stand where a deleted file was; its own files have their own records.
        replaced = b"D" in record[:2] and os.path.isdir(path) and not os.path.islink(path)
        entry = None if replaced else worktree_entry(path)
        if entry is None:
            entries.pop(name, None)
        else:
            entries[name] = entry
    if status != status_of(root) or head != git(root, "rev-parse", "HEAD").decode().strip():
        raise ValueError("source changed during collection")
    digest = hashlib.sha256(b"seeddesk-focused-source-v2\0")
    for name in sorted(entries):
        digest.update(name + b"\0" + entries[name] + b"\0")
    return {"head": head, "fingerprint": digest.hexdigest(), "dirty": bool(status)}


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
