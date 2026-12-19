from __future__ import annotations

from contextlib import ExitStack, contextmanager, redirect_stderr, redirect_stdout
import importlib.util
import io
import json
import os
from pathlib import Path
import signal
import subprocess
import sys
import tarfile
import tempfile
from types import ModuleType
from typing import Any, Iterable, Iterator, Mapping, Sequence
import unittest
from unittest import mock

ROOT = Path(__file__).resolve().parents[2]
_SCRIPTS = os.fspath(ROOT / "scripts")
if _SCRIPTS not in sys.path:
    sys.path.insert(0, _SCRIPTS)

import atomic_file  # noqa: E402
import test_job_model  # noqa: E402


RAN_ONE_TEST = (
    'printf \'{"event":"start","key":"k","check":"harness:fixture.T.test_one"}\\n'
    '{"event":"finish","key":"k","outcome":"passed"}\\n\' '
    '>> "$SEEDDESK_GATE_PROGRESS_DIRECTORY/events.jsonl"'  # atomic-write: exempt a live append-only trace like job_trace.emit's; TraceForwarder reads whole lines only
)


class PlaceholderHost:
    """Placeholder kept for signatures that accept an optional `host` argument."""


def git(
    root: Path,
    *arguments: str,
    strip: bool = True,
    env: Mapping[str, str] | None = None,
    binary: str = "git",
) -> str:
    completed = subprocess.run(
        [binary, "-C", os.fspath(root), *arguments],
        check=True, capture_output=True, text=True, env=env,
    )
    return completed.stdout.strip() if strip else completed.stdout


def init_git_repo(
    root: Path,
    *,
    branch: str | None = "main",
    user_name: str | None = "SeedDesk Test",
    user_email: str | None = "tests@example.invalid",
    stage_all: bool = False,
    commit_message: str | None = None,
    allow_empty: bool = False,
    env: Mapping[str, str] | None = None,
    binary: str = "git",
) -> str | None:
    root.mkdir(parents=True, exist_ok=True)
    init_args = ["init", "-q"]
    if branch:
        init_args.extend(["-b", branch])
    git(root, *init_args, env=env, binary=binary)
    if user_email is not None:
        git(root, "config", "user.email", user_email, env=env, binary=binary)
    if user_name is not None:
        git(root, "config", "user.name", user_name, env=env, binary=binary)
    if stage_all or commit_message is not None:
        git(root, "add", "-A", env=env, binary=binary)
    if commit_message is not None:
        args = ["commit", "-q"]
        if allow_empty:
            args.append("--allow-empty")
        args.extend(["-m", commit_message])
        git(root, *args, env=env, binary=binary)
        return git(root, "rev-parse", "HEAD", env=env, binary=binary)
    return None


def commit_all(
    root: Path,
    message: str = "change",
    *,
    allow_empty: bool = True,
    env: Mapping[str, str] | None = None,
    binary: str = "git",
) -> str:
    git(root, "add", "-A", env=env, binary=binary)
    args = ["commit", "-q"]
    if allow_empty:
        args.append("--allow-empty")
    args.extend(["-m", message])
    git(root, *args, env=env, binary=binary)
    return git(root, "rev-parse", "HEAD", env=env, binary=binary)


def add_worktree(
    repo_root: Path,
    destination: Path,
    *,
    branch: str | None = None,
    start_point: str | None = None,
    detach: bool = False,
    orphan: bool = False,
    env: Mapping[str, str] | None = None,
    binary: str = "git",
) -> Path:
    args = ["worktree", "add", "-q"]
    if detach:
        args.append("--detach")
    if orphan:
        args.append("--orphan")
    if branch is not None:
        args.extend(["-b", branch])
    args.append(os.fspath(destination))
    if start_point is not None:
        args.append(start_point)
    git(repo_root, *args, env=env, binary=binary)
    return destination


def write_file(path: Path, content: str | bytes, *, executable: bool = False) -> Path:
    path.parent.mkdir(parents=True, exist_ok=True)
    if isinstance(content, bytes):
        atomic_file.write_bytes(path, content)
    else:
        atomic_file.write_text(path, content, encoding="utf-8")
    if executable:
        path.chmod(0o755)
    return path


def write_script(path: Path, content: str) -> Path:
    return write_file(path, content, executable=True)


def read_json(path: Path) -> Any:
    return json.loads(path.read_text(encoding="utf-8"))


def write_json(path: Path, document: object, *, indent: int | None = 1) -> Path:
    text = json.dumps(document, indent=indent)
    if indent is not None:
        text += "\n"
    return write_file(path, text)


def read_jsonl(path: Path, *, missing_ok: bool = False) -> list[Any]:
    if missing_ok and not path.is_file():
        return []
    return [json.loads(line) for line in path.read_text(encoding="utf-8").splitlines()]


def write_jsonl(path: Path, records: Iterable[object], *, trailing: str = "") -> Path:
    text = "".join(json.dumps(record) + "\n" for record in records) + trailing
    return write_file(path, text)


def write_files(
    root: Path,
    files: Mapping[str, object],
    *,
    executable: Sequence[str] = (),
) -> None:
    exec_set = set(executable)
    for relative, content in files.items():
        if content is None:
            continue
        target = root / relative
        if isinstance(content, (str, bytes)):
            write_file(target, content, executable=relative in exec_set)
        else:
            write_json(target, content)


def init_bare_repo(root: Path, *, binary: str = "git") -> Path:
    root.mkdir(parents=True, exist_ok=True)
    git(root, "init", "--bare", "-q", binary=binary)
    return root


def write_host_repositories(
    path: Path,
    entries: Sequence[tuple[str, Path, str | None]],
) -> Path:
    repositories = []
    for name, checkout, base in entries:
        entry: dict[str, Any] = {"name": name, "checkout": os.fspath(checkout)}
        if base is not None:
            entry["base"] = base
        repositories.append(entry)
    return write_json(path, {"schema": 1, "repositories": repositories})


def replace_job(
    jobs: Sequence[dict[str, Any]],
    job_id: str,
    **updates: Any,
) -> list[dict[str, Any]]:
    result: list[dict[str, Any]] = []
    matched = False
    for entry in jobs:
        if entry["id"] != job_id:
            result.append(entry)
            continue
        matched = True
        updated = dict(entry)
        for key, value in updates.items():
            updated[key] = value(entry) if callable(value) else value
        result.append(updated)
    if not matched:
        raise KeyError(job_id)
    return result


def job_def(
    identifier: str,
    command: str,
    *,
    kind: str = "check",
    description: str | None = None,
    **fields: Any,
) -> dict[str, Any]:
    return {
        "id": identifier,
        "kind": kind,
        "command": command,
        "description": description if description is not None else f"The {identifier} fixture.",
        **fields,
    }


def write_job_definitions(
    root: Path,
    jobs: Sequence[dict[str, Any]],
    *,
    groups: Mapping[str, Any] | None = None,
    hub_files: Sequence[str] | None = None,
    extra: Mapping[str, Any] | None = None,
) -> Path:
    document: dict[str, Any] = {
        "groups": dict(groups) if groups is not None else {},
        "hub_files": list(hub_files) if hub_files is not None else [],
        "jobs": list(jobs),
    }
    if extra:
        document.update(extra)
    return write_json(root / test_job_model.DEFINITIONS_FILE, document)


class FixtureRepo:

    def __init__(
        self,
        root: Path,
        *,
        branch: str | None = "main",
        user_name: str = "SeedDesk Test",
        user_email: str = "tests@example.invalid",
        gitignore: str | None = None,
        files: Mapping[str, object] | None = None,
        commit_message: str | None = None,
        allow_empty: bool = True,
        binary: str = "git",
    ) -> None:
        self.root = root
        self._binary = binary
        init_git_repo(root, branch=branch, user_name=user_name, user_email=user_email, binary=binary)
        if gitignore is not None:
            self.write(".gitignore", gitignore)
        if files:
            self.write_files(files)
        self.base = self.commit(commit_message, allow_empty=allow_empty) if commit_message is not None else None

    def git(self, *arguments: str, strip: bool = True) -> str:
        return git(self.root, *arguments, strip=strip, binary=self._binary)

    @property
    def head(self) -> str:
        return self.git("rev-parse", "HEAD")

    def write(self, relative: str, content: object, *, executable: bool = False) -> Path:
        target = self.root / relative
        if isinstance(content, (str, bytes)):
            return write_file(target, content, executable=executable)
        return write_json(target, content)

    def write_files(self, files: Mapping[str, object], *, executable: Sequence[str] = ()) -> None:
        write_files(self.root, files, executable=executable)

    def write_json(self, relative: str, document: object, *, indent: int | None = 1) -> Path:
        return write_json(self.root / relative, document, indent=indent)

    def write_script(self, relative: str, content: str) -> Path:
        return write_script(self.root / relative, content)

    def read_text(self, relative: str) -> str:
        return (self.root / relative).read_text(encoding="utf-8")

    def read_json(self, relative: str) -> Any:
        return read_json(self.root / relative)

    def delete(self, relative: str) -> None:
        (self.root / relative).unlink()

    def commit(self, message: str = "change", *, allow_empty: bool = True) -> str:
        return commit_all(self.root, message, allow_empty=allow_empty, binary=self._binary)

    def commit_file(self, relative: str, content: object, message: str = "change", *, executable: bool = False) -> str:
        self.write(relative, content, executable=executable)
        return self.commit(message)

    def change(self, *names: str, text: str = "changed\n", message: str | None = None) -> str:
        for name in names:
            target = self.root / name
            existing = target.read_text(encoding="utf-8") if target.exists() else ""
            write_file(target, existing + text)
        return self.commit(message if message is not None else "change " + " ".join(names))

    def blob(self, name: str, root: Path | None = None) -> str:
        return git(self.root if root is None else root, "rev-parse", f"HEAD:{name}", binary=self._binary)

    def checkout(self, branch: str, *, create: bool = False, start_point: str | None = None) -> None:
        args = ["checkout", "-q"]
        if create:
            args.append("-b")
        args.append(branch)
        if start_point is not None:
            args.append(start_point)
        self.git(*args)

    def branch(self, name: str, target: str = "HEAD") -> None:
        self.git("branch", name, target)

    def reset(self, target: str, *, hard: bool = True) -> None:
        self.git("reset", "-q", *(["--hard"] if hard else []), target)

    def merge(self, rev: str) -> str:
        self.git("merge", "-q", "--no-edit", rev)
        return self.head

    def merge_tree(self, head: str, incoming: str) -> subprocess.CompletedProcess[str]:
        return subprocess.run(
            [self._binary, "-C", os.fspath(self.root), "merge-tree", "--write-tree", "--no-messages", head, incoming],
            capture_output=True, text=True, check=False,
        )


def write_asset_repo(
    root: Path,
    files: Mapping[str, object],
    *,
    commit_message: str = "base",
    user_name: str = "Repository",
    branch: str = "main",
    executable: Sequence[str] = (),
    binary: str = "git",
) -> tuple[FixtureRepo, str]:
    repo = FixtureRepo(root, branch=branch, user_name=user_name, binary=binary)
    repo.write_files(files, executable=executable)
    head = repo.commit(commit_message)
    repo.base = head
    return repo, head


def temp_dir(
    case: unittest.TestCase,
    *,
    dir: Path | str | None = None,
    prefix: str | None = None,
) -> Path:
    return Path(case.enterContext(tempfile.TemporaryDirectory(dir=dir, prefix=prefix)))


def clean_environ(
    *,
    drop_names: Sequence[str] = (),
    drop_prefixes: Sequence[str] = (),
    extra: Mapping[str, str] | None = None,
) -> dict[str, str]:
    dropped = set(drop_names)
    prefixes = tuple(drop_prefixes)
    env = {
        key: value for key, value in os.environ.items()
        if key not in dropped and not (prefixes and key.startswith(prefixes))
    }
    if extra:
        env.update(extra)
    return env


def enter_clean_environ(
    case: unittest.TestCase,
    *,
    drop_names: Sequence[str] = (),
    drop_prefixes: Sequence[str] = (),
    extra: Mapping[str, str] | None = None,
) -> dict[str, str]:
    env = clean_environ(drop_names=drop_names, drop_prefixes=drop_prefixes, extra=extra)
    case.enterContext(mock.patch.dict(os.environ, env, clear=True))
    return env


def enter_patches(case: unittest.TestCase, target: object, **attributes: Any) -> None:
    for name, value in attributes.items():
        case.enterContext(mock.patch.object(target, name, value))


@contextmanager
def capture_streams() -> Iterator[tuple[io.StringIO, io.StringIO]]:
    stdout, stderr = io.StringIO(), io.StringIO()
    with redirect_stdout(stdout), redirect_stderr(stderr):
        yield stdout, stderr


@contextmanager
def patch_attrs(target: object, **attributes: Any) -> Iterator[None]:
    with ExitStack() as stack:
        for name, value in attributes.items():
            stack.enter_context(mock.patch.object(target, name, value))
        yield


def tar_bytes(
    members: Mapping[str, str | bytes] | Sequence[tuple[str, str | bytes]],
    *,
    mode: str = "w:gz",
    prefix: str = "",
) -> bytes:
    items = members.items() if isinstance(members, Mapping) else members
    buffer = io.BytesIO()
    with tarfile.open(fileobj=buffer, mode=mode) as archive:  # atomic-write: exempt an archive built in memory; no file is written
        for name, raw in items:
            data = raw.encode("utf-8") if isinstance(raw, str) else raw
            info = tarfile.TarInfo(f"{prefix}{name}")
            info.size = len(data)
            archive.addfile(info, io.BytesIO(data))
    return buffer.getvalue()


def load_script_module(name: str, path: Path) -> ModuleType:
    spec = importlib.util.spec_from_file_location(name, path)
    assert spec is not None and spec.loader is not None, f"cannot load module from {path}"
    module = importlib.util.module_from_spec(spec)
    sys.modules[name] = module
    try:
        spec.loader.exec_module(module)
    finally:
        sys.modules.pop(name, None)
    return module


class ManagedPipe:

    def __init__(self, *, flags: int | None = None) -> None:
        self.read_fd, self.write_fd = os.pipe() if flags is None else os.pipe2(flags)

    def close_write(self) -> None:
        if self.write_fd >= 0:
            fd, self.write_fd = self.write_fd, -1
            os.close(fd)

    def close(self) -> None:
        try:
            self.close_write()
        finally:
            if self.read_fd >= 0:
                fd, self.read_fd = self.read_fd, -1
                os.close(fd)

    def __enter__(self) -> ManagedPipe:
        return self

    def __exit__(self, *_: object) -> None:
        self.close()


def retire_process(
    process: subprocess.Popen[Any],
    *,
    timeout: float = 30.0,
    kill_timeout: float = 30.0,
    group: bool = False,
    terminate: bool = True,
) -> tuple[Any, Any]:
    def _stop(*, hard: bool) -> None:
        if group:
            try:
                os.killpg(process.pid, signal.SIGKILL if hard else signal.SIGTERM)
            except ProcessLookupError:
                pass
        elif hard or process.poll() is None:
            try:
                if hard:
                    process.kill()
                else:
                    process.terminate()
            except ProcessLookupError:
                pass

    if not terminate:
        if group or process.poll() is None:
            _stop(hard=True)
        return process.communicate(timeout=kill_timeout)
    _stop(hard=False)
    try:
        return process.communicate(timeout=timeout)
    except subprocess.TimeoutExpired:
        _stop(hard=True)
        return process.communicate(timeout=kill_timeout)
