"""Read the Mutator's bounded per-chat repository worktree sidecar and read
chat worktrees through a strict Git reader.

Both chat status and the sibling survey use the sidecar record. Absence is
distinct from damage or an unknown schema; callers must retain that
distinction.

`open_checkout` follows the rules of `crates/seeddesk-agent-git` (the
original Rust implementation): it resolves the worktree's Git directories
without starting Git, checks the back pointers, refuses per-worktree
configuration, and runs `/usr/bin/git` with explicit directories and all
repository-named programs switched off.
"""

from __future__ import annotations

import errno
import hashlib
import json
import os
from pathlib import Path
import re
import stat
import subprocess
from typing import Iterable

#: Configured asset repository clones below the person's home directory.
CLONES_DIRECTORY = ".local/share/seeddesk/app-repositories"

_GIT_PATH = "/usr/bin/git"
_MAX_TOPOLOGY_BYTES = 4096
_MAX_LFS_POINTER_BYTES = 1024
# not downloaded: Git LFS pointer specification identifier
_LFS_VERSION = "https://git-lfs.github.com/spec/v1"
_LFS_OID = re.compile(r"sha256:([0-9a-f]{64})\Z")
_GIT_SETTINGS: tuple[tuple[str, str], ...] = (
    ("core.fsmonitor", "false"),
    ("core.hooksPath", "/dev/null"),
    ("core.attributesFile", "/dev/null"),
    ("core.excludesFile", "/dev/null"),
    ("protocol.allow", "never"),
    ("log.showSignature", "false"),
    ("status.submoduleSummary", "false"),
)


def repository_common(common: Path | None, name: str) -> Path | None:
    """The common Git directory for repository `name`, or `None` when SeedDesk's is unknown."""
    if name == "SeedDesk":
        return common
    if not _is_component(name):
        raise ValueError(f"invalid repository name: {name!r}")
    return Path.home() / CLONES_DIRECTORY / name / ".git"


def _is_component(name: str) -> bool:
    return bool(name) and name not in (".", "..") and "/" not in name and not any(ord(c) < 32 for c in name)


def _read_topology_file(path: Path, label: str) -> str:
    """Read a bounded owned regular Git pointer file without following links."""
    try:
        descriptor = os.open(path, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK | os.O_CLOEXEC)
    except OSError as error:
        if error.errno == errno.ELOOP:
            raise ValueError(f"{label} {path} must not be a symbolic link") from error
        if error.errno == errno.ENOENT:
            raise
        raise ValueError(f"cannot open {label} {path}: {error}") from error
    with os.fdopen(descriptor, "rb") as stream:
        metadata = os.fstat(stream.fileno())
        if (not stat.S_ISREG(metadata.st_mode) or metadata.st_uid != os.geteuid()
                or metadata.st_size == 0 or metadata.st_size > _MAX_TOPOLOGY_BYTES):
            raise ValueError(f"{label} {path} must be a bounded regular file owned by this account")
        data = stream.read(_MAX_TOPOLOGY_BYTES + 1)
    if not data or len(data) > _MAX_TOPOLOGY_BYTES:
        raise ValueError(f"{label} {path} is empty or too large")
    text = os.fsdecode(data)
    if text.endswith("\n"):
        text = text[:-1]
    if not text or "\n" in text or "\0" in text:
        raise ValueError(f"{label} {path} is malformed")
    return text


def _require_owned_real_dir(path: Path, label: str) -> None:
    try:
        metadata = os.lstat(path)
    except OSError as error:
        raise ValueError(f"{label} {path} is missing or unreadable") from error
    if not stat.S_ISDIR(metadata.st_mode) or metadata.st_uid != os.geteuid():
        raise ValueError(f"{label} {path} must be a real directory owned by this account")


def _clean_environment() -> dict[str, str]:
    environment = {
        key: value
        for key, value in os.environ.items()
        if not key.startswith("GIT_") and key != "SSH_ASKPASS"
    }
    environment.update({
        "GIT_CONFIG_NOSYSTEM": "1",
        "GIT_CONFIG_GLOBAL": "/dev/null",
        "GIT_ATTR_NOSYSTEM": "1",
        "GIT_NO_REPLACE_OBJECTS": "1",
        "GIT_TERMINAL_PROMPT": "0",
        "GIT_OPTIONAL_LOCKS": "0",
        "LC_ALL": "C",
    })
    return environment


def _refuse_worktree_config(common: Path, timeout: float | None) -> None:
    config_file = common / "config"
    if not config_file.exists():
        return
    try:
        completed = subprocess.run(
            [
                _GIT_PATH,
                "config",
                "--file",
                os.fspath(config_file),
                "--no-includes",
                "--type=bool",
                "--get",
                "extensions.worktreeConfig",
            ],
            capture_output=True,
            env=_clean_environment(),
            check=False,
            timeout=timeout,
        )
    except (OSError, subprocess.TimeoutExpired) as error:
        raise ValueError(f"cannot inspect configuration of {common}: {error}") from error
    if completed.returncode == 0 and completed.stdout.strip() == b"true":
        raise ValueError(f"per-worktree configuration (extensions.worktreeConfig) is enabled in {common}")
    if completed.returncode not in (0, 1):
        raise ValueError(f"cannot read extensions.worktreeConfig in {common}")


def _parse_lfs_pointer(blob: bytes) -> tuple[str, int] | None:
    try:
        text = blob.decode("utf-8")
    except UnicodeDecodeError:
        return None
    version = None
    digest = None
    size = None
    for line in text.splitlines():
        key, sep, value = line.partition(" ")
        if not sep:
            return None
        if key == "version":
            version = value
        elif key == "oid":
            match = _LFS_OID.match(value)
            if match is None:
                return None
            digest = match.group(1)
        elif key == "size":
            if not value.isdigit():
                return None
            size = int(value)
    if version != _LFS_VERSION or digest is None or size is None:
        return None
    return digest, size


def _file_matches_lfs(path: Path, expected_sha256: str, expected_size: int) -> bool:
    try:
        descriptor = os.open(path, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK | os.O_CLOEXEC)
    except OSError:
        return False
    try:
        with os.fdopen(descriptor, "rb") as stream:
            metadata = os.fstat(stream.fileno())
            if not stat.S_ISREG(metadata.st_mode) or metadata.st_size != expected_size:
                return False
            return hashlib.file_digest(stream, "sha256").hexdigest() == expected_sha256
    except OSError:
        return False


class CheckoutReader:
    """Strict Git reader for a verified worktree, mirroring `crates/seeddesk-agent-git`."""

    def __init__(self, common: Path, private: Path, checkout: Path, timeout: float | None = None) -> None:
        self.common = common
        self.private = private
        self.checkout = checkout
        self.timeout = timeout

    def _run(self, arguments: list[str], *, input_bytes: bytes | None = None) -> subprocess.CompletedProcess[bytes]:
        environment = _clean_environment()
        environment["GIT_DIR"] = os.fspath(self.private)
        environment["GIT_COMMON_DIR"] = os.fspath(self.common)
        environment["GIT_WORK_TREE"] = os.fspath(self.checkout)
        environment["GIT_CONFIG_COUNT"] = str(len(_GIT_SETTINGS))
        for index, (key, value) in enumerate(_GIT_SETTINGS):
            environment[f"GIT_CONFIG_KEY_{index}"] = key
            environment[f"GIT_CONFIG_VALUE_{index}"] = value
        try:
            return subprocess.run(
                [_GIT_PATH, *arguments],
                cwd=self.checkout,
                input=input_bytes,
                capture_output=True,
                env=environment,
                check=False,
                timeout=self.timeout,
            )
        except subprocess.TimeoutExpired as error:
            raise OSError(f"git {arguments[0]} timed out in {self.checkout}") from error

    def head(self) -> str | None:
        """The full commit id of HEAD, or None while unborn."""
        completed = self._run(["rev-parse", "--verify", "--quiet", "HEAD^{commit}"])
        if completed.returncode == 0:
            return completed.stdout.decode("utf-8", errors="replace").strip() or None
        if completed.returncode == 1:
            return None
        raise OSError(
            f"git rev-parse HEAD failed with {completed.returncode}: "
            f"{completed.stderr.decode(errors='replace').strip()}"
        )

    def branch(self) -> str | None:
        """The short branch name of HEAD, or None for a detached HEAD."""
        completed = self._run(["symbolic-ref", "--quiet", "--short", "HEAD"])
        if completed.returncode == 0:
            return completed.stdout.decode("utf-8", errors="replace").strip() or None
        if completed.returncode == 1:
            return None
        raise OSError(
            f"git symbolic-ref HEAD failed with {completed.returncode}: "
            f"{completed.stderr.decode(errors='replace').strip()}"
        )

    def _unchanged_lfs_indices(self, entries: list[tuple[str, str]]) -> set[int]:
        candidates: list[tuple[int, str]] = []
        for index, (state, path) in enumerate(entries):
            if len(state) < 2 or state[1] != "M" or "\n" in path or "\r" in path:
                continue
            try:
                metadata = os.lstat(self.checkout / path)
            except OSError:
                continue
            if stat.S_ISREG(metadata.st_mode):
                candidates.append((index, path))
        if not candidates:
            return set()
        check_input = b"".join(b":0:" + os.fsencode(path) + b"\n" for _, path in candidates)
        checked = self._run(["cat-file", "--batch-check"], input_bytes=check_input)
        if checked.returncode != 0:
            raise OSError(
                f"git cat-file --batch-check failed with {checked.returncode}: "
                f"{checked.stderr.decode(errors='replace').strip()}"
            )
        lines = checked.stdout.splitlines()
        small: list[tuple[int, str]] = []
        for (index, path), line in zip(candidates, lines):
            parts = line.split()
            if len(parts) == 3 and parts[1] == b"blob" and parts[2].isdigit():
                if int(parts[2]) <= _MAX_LFS_POINTER_BYTES:
                    small.append((index, path))
        if not small:
            return set()
        batch_input = b"".join(b":0:" + os.fsencode(path) + b"\n" for _, path in small)
        fetched = self._run(["cat-file", "--batch"], input_bytes=batch_input)
        if fetched.returncode != 0:
            raise OSError(
                f"git cat-file --batch failed with {fetched.returncode}: "
                f"{fetched.stderr.decode(errors='replace').strip()}"
            )
        unchanged: set[int] = set()
        raw = fetched.stdout
        position = 0
        for index, path in small:
            newline = raw.find(b"\n", position)
            if newline < 0:
                break
            header = raw[position:newline]
            position = newline + 1
            parts = header.split()
            if len(parts) == 3 and parts[1] == b"blob" and parts[2].isdigit():
                size = int(parts[2])
                blob = raw[position : position + size]
                position += size + 1
                pointer = _parse_lfs_pointer(blob)
                if pointer is not None and _file_matches_lfs(self.checkout / path, pointer[0], pointer[1]):
                    unchanged.add(index)
        return unchanged

    def uncommitted(
        self,
        untracked: str,
        *options: str,
        paths: Iterable[str] = (),
    ) -> list[tuple[str, str]]:
        """Uncommitted entries as `(state, path)`, leaving out unchanged Git LFS files."""
        arguments = [
            "status",
            "--porcelain=v1",
            "-z",
            f"--untracked-files={untracked}",
            "--ignore-submodules=dirty",
            *options,
            "--",
            *paths,
        ]
        completed = self._run(arguments)
        if completed.returncode != 0:
            raise OSError(
                f"git status failed with {completed.returncode}: "
                f"{completed.stderr.decode(errors='replace').strip()}"
            )
        entries: list[tuple[str, str]] = []
        fields = iter(completed.stdout.split(b"\0"))
        for record in fields:
            if len(record) < 4:
                continue
            state = record[:2].decode("ascii", errors="replace")
            path = record[3:].decode("utf-8", errors="surrogateescape")
            if state[0] in "RC" or state[1] in "RC":
                next(fields, None)
            entries.append((state, path))
        unchanged = self._unchanged_lfs_indices(entries)
        if not unchanged:
            return entries
        filtered: list[tuple[str, str]] = []
        for index, (state, path) in enumerate(entries):
            if index in unchanged:
                if state == " M":
                    continue
                filtered.append((state[0] + " ", path))
            else:
                filtered.append((state, path))
        return filtered


def open_checkout(common: Path, checkout: Path, timeout: float | None = None) -> CheckoutReader:
    """Open `checkout` as a worktree of the repository whose common Git directory is `common`.

    Follows the rules of `crates/seeddesk-agent-git`: `common` always comes from
    the caller's own knowledge, never from `checkout`. Refusals raise ValueError;
    a missing file raises FileNotFoundError.
    """
    common = Path(common)
    checkout = Path(checkout)
    dot_git = checkout / ".git"
    metadata = os.lstat(dot_git)
    if stat.S_ISDIR(metadata.st_mode):
        if metadata.st_uid != os.geteuid():
            raise ValueError(f"{dot_git} is not owned by this account")
        try:
            same = os.path.samefile(dot_git, common)
        except OSError as error:
            raise ValueError(f"{checkout} does not belong to {common}") from error
        if not same:
            raise ValueError(f"{checkout} belongs to another repository than {common}")
        private = common
    elif stat.S_ISLNK(metadata.st_mode):
        raise ValueError(f"{dot_git} must not be a symbolic link")
    elif not stat.S_ISREG(metadata.st_mode):
        raise ValueError(f"{dot_git} must be a regular file or the common Git directory")
    else:
        line = _read_topology_file(dot_git, "worktree .git")
        if not line.startswith("gitdir: "):
            raise ValueError(f"{dot_git} does not start with 'gitdir: '")
        raw = line[len("gitdir: "):]
        if not raw or raw.endswith("/"):
            raise ValueError(f"{dot_git} names an invalid gitdir")
        head, sep, name = raw.rpartition("/")
        if not sep or not _is_component(name):
            raise ValueError(f"{dot_git} must name worktrees/<name>")
        prefix, sep2, middle = head.rpartition("/")
        if middle != "worktrees":
            raise ValueError(f"{dot_git} must name worktrees/<name>")
        if sep2:
            above = Path(prefix or "/") if raw.startswith("/") else checkout / prefix
        else:
            above = checkout
        try:
            same_common = os.path.samefile(above, common)
        except OSError as error:
            raise ValueError(f"{dot_git} does not point into {common}") from error
        if not same_common:
            raise ValueError(f"{dot_git} points to another repository than {common}")
        worktrees_dir = common / "worktrees"
        _require_owned_real_dir(worktrees_dir, "worktrees folder")
        private = worktrees_dir / name
        _require_owned_real_dir(private, "private Git directory")
        try:
            raw_gitdir = _read_topology_file(private / "gitdir", "worktree gitdir")
        except FileNotFoundError as error:
            raise ValueError(f"{private / 'gitdir'} is missing") from error
        gitdir_path = Path(raw_gitdir) if os.path.isabs(raw_gitdir) else private / raw_gitdir
        try:
            same_gitdir = (
                gitdir_path.name == ".git"
                and os.path.samefile(gitdir_path, dot_git)
                and os.path.samefile(gitdir_path.parent, checkout)
            )
        except OSError as error:
            raise ValueError(f"{private / 'gitdir'} does not name {dot_git}") from error
        if not same_gitdir:
            raise ValueError(f"{private / 'gitdir'} names another worktree than {checkout}")
        try:
            raw_commondir = _read_topology_file(private / "commondir", "worktree commondir")
        except FileNotFoundError as error:
            raise ValueError(f"{private / 'commondir'} is missing") from error
        commondir_path = Path(raw_commondir) if os.path.isabs(raw_commondir) else private / raw_commondir
        try:
            same_commondir = os.path.samefile(commondir_path, common)
        except OSError as error:
            raise ValueError(f"{private / 'commondir'} does not lead to {common}") from error
        if not same_commondir:
            raise ValueError(f"{private / 'commondir'} leads to another repository than {common}")
    _refuse_worktree_config(common, timeout)
    return CheckoutReader(common=common, private=private, checkout=checkout, timeout=timeout)


def read(path: Path) -> tuple[list[dict], tuple]:
    """Return all records (including requested-but-unopened ones) and read identity, preserving
    unknown entry fields. Raises FileNotFoundError if absent, ValueError if invalid, and OSError if
    unreadable.
    """
    descriptor = os.open(path, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK)
    with os.fdopen(descriptor, 'rb') as stream:
        metadata = os.fstat(stream.fileno())
        if (not stat.S_ISREG(metadata.st_mode) or metadata.st_size > 16 * 1024
                or metadata.st_uid != os.geteuid()):
            raise ValueError('the worktree record is not an owned bounded regular file')
        data = stream.read(16 * 1024 + 1)
    if len(data) > 16 * 1024:
        raise ValueError('the worktree record is too large')
    document = json.loads(data)
    if not isinstance(document, dict) or document.get('schema') != 1:
        raise ValueError('the worktree record has an unknown format')
    entries = document.get('worktrees')
    if not isinstance(entries, list) or len(entries) > 33:
        raise ValueError('the worktree record lists no readable repository set')
    seen = set()
    for entry in entries:
        if not isinstance(entry, dict):
            raise ValueError('a worktree entry cannot be read')
        name = entry.get('repository')
        if (not isinstance(name, str) or not name or len(name) > 256 or name in ('.', '..')
                or '/' in name or any(ord(character) < 32 for character in name) or name in seen
                or type(entry.get('opened')) is not bool
                or not all(isinstance(entry.get(key), str) and re.fullmatch(r'[0-9a-f]{40}|[0-9a-f]{64}', entry[key])
                           for key in ('start_oid', 'base_oid'))
                or not isinstance(entry.get('base_branch'), str) or not entry['base_branch']):
            raise ValueError('a worktree entry is invalid')
        seen.add(name)
    return entries, (metadata.st_dev, metadata.st_ino, data)
