"""
Pin unowned asset clones to per-commit read-only snapshots in
target/app-repository-snapshots/<name>/<commit>/ so Mutator landings/repacks cannot invalidate
hour-long gate keys while keeping Cargo freshness.
Snapshots pack reachable objects directly without objects/info/alternates (sandboxed probes lack
$HOME clone access); owned, dirty, commitless, or submodule clones stay unpinned.
"""

from __future__ import annotations

from collections.abc import Collection, Iterable
from dataclasses import dataclass
import json
import os
from pathlib import Path
import secrets
import shutil
import stat
import subprocess
import tempfile

import atomic_file
from app_location import HOST_SCHEMA, HostRepository

#: Where a gated checkout keeps its snapshots, one directory per repository
#: holding one per commit, and the host input naming them.
SNAPSHOT_DIRECTORY = Path("target") / "app-repository-snapshots"
HOST_INPUT_NAME = "host-input.json"
#: The clone each pinned repository's snapshot stands for, by name, as JSON.
#: A scheduler registration names a repository's source as the host
#: published it for the attempt, which is the clone, at the pinned commit.
PINNED_CLONES_ENVIRONMENT = "SEEDDESK_APP_REPOSITORY_PINNED_CLONES"
#: The same, kept beside the snapshots. `retire` leaves dotted names alone.
PINNED_CLONES_RECORD = ".pinned-clones.json"
SUBMODULE_MODE = b"160000"


class PinError(Exception):
    """A snapshot cannot be made or read."""


@dataclass(frozen=True)
class Pin:

    name: str
    clone: Path
    snapshot: Path
    commit: str


@dataclass(frozen=True)
class Pinning:

    #: The repositories in the host's order, as the gate reads them.
    repositories: tuple[HostRepository, ...]
    pins: tuple[Pin, ...]
    #: Repositories read where the host named them, and why, by name.
    unpinned: tuple[tuple[str, str], ...]
    #: The host input naming `repositories`, when anything was pinned.
    host_input: Path | None

    def lines(self) -> list[str]:

        lines = []
        if self.pins:
            lines.append("Pinned for this whole gate, which reads each from a snapshot of that commit rather than "
                         "its clone, so a landing in the clone while it runs changes nothing it gates: "
                         + "; ".join(f"asset repository {pin.name} at {pin.commit[:12]}" for pin in self.pins) + ".")
        for name, why in self.unpinned:
            lines.append(f"The asset repository {name} is read from its clone, not pinned: {why}.")
        return lines


def _git_environment() -> dict[str, str]:
    environment = {key: value for key, value in os.environ.items() if not key.startswith("GIT_")}
    environment.update(GIT_OPTIONAL_LOCKS="0", GIT_NO_REPLACE_OBJECTS="1", GIT_TERMINAL_PROMPT="0",
                       GIT_NO_LAZY_FETCH="1")
    return environment


def _git_command(checkout: Path, *arguments: str) -> list[str]:
    return ["git", "-c", "core.hooksPath=/dev/null", "-c", "protocol.allow=never", "-C", os.fspath(checkout),
            *arguments]


def git(checkout: Path, *arguments: str, stdin: bytes | None = None) -> bytes:
    """Run Git on `checkout` alone: no inherited repository variables, hooks,
    transports or optional locks."""

    completed = subprocess.run(
        _git_command(checkout, *arguments),
        input=stdin, capture_output=True, env=_git_environment(), check=False)
    if completed.returncode != 0:
        detail = completed.stderr.decode("utf-8", "replace").strip()[-1000:]
        raise PinError(f"git {arguments[0]} in {checkout} failed: {detail or f'status {completed.returncode}'}")
    return completed.stdout


def head(checkout: Path) -> str | None:

    try:
        return git(checkout, "rev-parse", "--verify", "--quiet", "HEAD^{commit}").decode("ascii").strip() or None
    except PinError:
        return None


def is_clean(checkout: Path) -> bool:
    return not git(checkout, "status", "--porcelain", "--untracked-files=normal").strip()


def snapshot_root(root: Path) -> Path:
    return root / SNAPSHOT_DIRECTORY


def is_snapshot(root: Path, checkout: Path) -> bool:

    return Path(os.path.abspath(checkout)).is_relative_to(Path(os.path.abspath(snapshot_root(root))))


def pinned_clones(environment=None, *, root: Path | None = None) -> dict[str, Path]:
    """
    Map pinned repo names to their original clones from PINNED_CLONES_ENVIRONMENT, falling back to
    root's snapshot record when unset.
    A gate restarted on a merge passes only snapshots to the new interpreter, which queries the
    scheduler before re-pinning.
    """

    value = (os.environ if environment is None else environment).get(PINNED_CLONES_ENVIRONMENT)
    if not value and root is not None:
        try:
            value = (snapshot_root(root) / PINNED_CLONES_RECORD).read_text()
        except OSError:
            value = None
    if not value:
        return {}
    try:
        recorded = json.loads(value)
    except ValueError:
        return {}
    if not isinstance(recorded, dict):
        return {}
    return {name: Path(path) for name, path in recorded.items() if isinstance(path, str)}


def remember_clones(pins: Iterable[Pin], environment=None, *, root: Path | None = None) -> None:
    """
    Persist newly pinned repo-to-clone mappings in env and beside root's snapshots so the record
    outlives interpreter restarts on merges.
    Already-pinned repos pass their snapshot as clone and retain the original clone recorded when
    first pinned.
    """

    pins = tuple(pins)
    environment = os.environ if environment is None else environment
    clones = pinned_clones(environment)
    record = None if root is None else snapshot_root(root) / PINNED_CLONES_RECORD
    if record is not None and any(pin.clone == pin.snapshot for pin in pins):
        try:
            recorded = json.loads(record.read_text())
        except (OSError, ValueError):
            recorded = {}
        clones = {**{name: Path(path) for name, path in recorded.items()}, **clones}
    fresh = {pin.name: pin.clone for pin in pins if pin.clone != pin.snapshot}
    clones.update(fresh)
    if clones:
        text = json.dumps({name: os.fspath(path) for name, path in sorted(clones.items())})
        environment[PINNED_CLONES_ENVIRONMENT] = text
        if record is not None and fresh:
            try:
                atomic_file.write_text(record, text + "\n")
            except OSError:
                pass  # A restart then names its snapshots, and the scheduler says so plainly.


def _has_commit(checkout: Path, commit: str) -> bool:
    try:
        found = git(checkout, "rev-parse", "--verify", "--quiet", f"{commit}^{{commit}}").decode("ascii").strip()
    except PinError:
        return False
    return found == commit


def _object_format(checkout: Path) -> str:
    fmt = git(checkout, "rev-parse", "--show-object-format").decode("ascii").strip()
    if fmt not in ("sha1", "sha256"):
        raise PinError(f"unsupported Git object format {fmt!r} in {checkout}")
    return fmt


def _reap_process(process: subprocess.Popen | None) -> None:
    if process is None or process.poll() is not None:
        return
    try:
        process.terminate()
    except OSError:
        pass
    try:
        process.wait(timeout=5)
    except subprocess.TimeoutExpired:
        try:
            process.kill()
        except OSError:
            pass
        process.wait()


def _pack_reachable(clone: Path, destination: Path, commits: Iterable[str]) -> None:
    """Stream all objects reachable from `commits` in `clone` into `destination`'s
    own pack directory without writing to `clone` or creating an alternates file."""

    refs = tuple(dict.fromkeys(commits))
    objects = git(clone, "rev-list", "--objects", *refs)
    environment = _git_environment()
    packer: subprocess.Popen | None = None
    indexer: subprocess.Popen | None = None
    with (
        tempfile.TemporaryFile() as object_list,
        tempfile.TemporaryFile() as packer_errors,
        tempfile.TemporaryFile() as indexer_errors,
    ):
        object_list.write(objects)
        object_list.flush()
        object_list.seek(0)
        try:
            packer = subprocess.Popen(
                _git_command(clone, "pack-objects", "--stdout", "-q"),
                stdin=object_list, stdout=subprocess.PIPE, stderr=packer_errors, env=environment,
            )
            indexer = subprocess.Popen(
                _git_command(destination, "index-pack", "--stdin"),
                stdin=packer.stdout, stdout=subprocess.DEVNULL, stderr=indexer_errors, env=environment,
            )
            assert packer.stdout is not None
            packer.stdout.close()
            indexer_status = indexer.wait()
            packer_status = packer.wait()
        finally:
            _reap_process(indexer)
            _reap_process(packer)
        if packer_status != 0:
            packer_errors.seek(0)
            detail = packer_errors.read().decode("utf-8", "replace").strip()[-1000:]
            raise PinError(f"git pack-objects in {clone} failed: {detail or f'status {packer_status}'}")
        if indexer_status != 0:
            indexer_errors.seek(0)
            detail = indexer_errors.read().decode("utf-8", "replace").strip()[-1000:]
            raise PinError(f"git index-pack in {destination} failed: {detail or f'status {indexer_status}'}")


def _write_protect(directory: Path) -> None:
    """Take write permission from every file and directory of a checkout but
    its Git directory, deepest first; symbolic links have none of their own."""

    own = directory / ".git"
    for current, directories, files in os.walk(directory, topdown=False):
        here = Path(current)
        if here == own or own in here.parents:
            continue
        if here == directory:
            directories = [name for name in directories if name != ".git"]
            files = [name for name in files if name != ".git"]
        for name in [*files, *directories]:
            path = here / name
            metadata = path.lstat()
            if not stat.S_ISLNK(metadata.st_mode):
                path.chmod(stat.S_IMODE(metadata.st_mode) & ~0o222)
    directory.chmod(stat.S_IMODE(directory.stat().st_mode) & ~0o222)


def _remove(path: Path) -> None:
    """Remove a snapshot, giving its directories write permission back first."""

    if path.is_symlink() or not path.exists():
        path.unlink(missing_ok=True)
        return
    if not path.is_dir():
        path.chmod(0o600)
        path.unlink()
        return
    for current, directories, _files in os.walk(path):
        here = Path(current)
        here.chmod(stat.S_IMODE(here.stat().st_mode) | 0o700)
        directories[:] = [name for name in directories if not (here / name).is_symlink()]
    shutil.rmtree(path)


def _usable(snapshot: Path, commit: str, required_commits: Iterable[str] = ()) -> bool:
    """Whether an existing snapshot stands, unmodified, on `commit` with its own
    complete object store (no alternates) holding every required commit."""

    try:
        if snapshot.is_symlink() or not snapshot.is_dir() or stat.S_IMODE(snapshot.stat().st_mode) & 0o222:
            return False
        if os.path.lexists(snapshot / ".git/objects/info/alternates"):
            return False
        if head(snapshot) != commit:
            return False
        for required in required_commits:
            if not _has_commit(snapshot, required):
                return False
        return is_clean(snapshot)
    except (OSError, PinError):
        return False


def snapshot(root: Path, name: str, clone: Path, commit: str, *, required_commits: Iterable[str] = ()) -> Path:
    """The read-only, self-contained checkout of `commit` of the repository whose
    clone is `clone`, below `root`'s snapshot directory: the one kept for that
    commit when it still stands there unmodified, a new one otherwise."""

    directory = snapshot_root(root) / name
    target = directory / commit
    needed = tuple(dict.fromkeys(oid for oid in required_commits if oid and oid != commit and _has_commit(clone, oid)))
    if _usable(target, commit, needed):
        return target
    listing = git(clone, "ls-tree", "-r", "-z", "--full-tree", commit)
    if any(record.split(b" ", 1)[0] == SUBMODULE_MODE for record in listing.split(b"\0") if record):
        raise PinError(f"its commit {commit[:12]} holds a submodule, which a snapshot cannot hold")
    directory.mkdir(parents=True, exist_ok=True)
    staging = Path(tempfile.mkdtemp(prefix=f".{commit[:12]}.", dir=directory))
    retired: Path | None = None
    try:
        git(staging, "init", "--quiet", "--template=", f"--object-format={_object_format(clone)}")
        _pack_reachable(clone, staging, (commit, *needed))
        git(staging, "checkout", "--quiet", "--detach", commit)
        if head(staging) != commit:
            raise PinError(f"the snapshot of {commit[:12]} names another commit")
        for required in needed:
            if not _has_commit(staging, required):
                raise PinError(f"the snapshot of {commit[:12]} is missing base commit {required[:12]}")
        _write_protect(staging)
        # Taking write permission changed every file's status time: refresh
        # the index once, so later status reads need not hash every file.
        git(staging, "update-index", "-q", "--refresh")
        if not is_clean(staging):
            raise PinError(f"the snapshot of {commit[:12]} differs from its commit")
        if os.path.lexists(target):
            retired = directory / f".retire-{commit[:12]}-{secrets.token_hex(4)}"
            try:
                target.rename(retired)
            except FileNotFoundError:
                retired = None
        try:
            staging.rename(target)
        except OSError:
            if _usable(target, commit, needed):
                _remove(staging)
                if retired is not None:
                    _remove(retired)
                return target
            raise
    except BaseException:
        _remove(staging)
        if retired is not None:
            _remove(retired)
        raise
    if retired is not None:
        _remove(retired)
    return target


def retire(root: Path, keep: Iterable[Pin]) -> None:
    """Remove every snapshot of `root` but those `keep` names: a repository's
    earlier commits, and the repositories no longer pinned. Best effort."""

    directory = snapshot_root(root)
    wanted: dict[str, set[str]] = {}
    for pin in keep:
        wanted.setdefault(pin.name, set()).add(pin.commit)
    try:
        repositories = list(directory.iterdir())
    except OSError:
        return
    for repository in repositories:
        if repository.name == HOST_INPUT_NAME or repository.name.startswith("."):
            continue
        try:
            if repository.name not in wanted or not repository.is_dir() or repository.is_symlink():
                _remove(repository)
                continue
            for entry in repository.iterdir():
                if entry.name.startswith("."):
                    continue
                if entry.name not in wanted[repository.name]:
                    _remove(entry)
        except OSError:
            continue


def write_host_input(path: Path, repositories: Iterable[HostRepository]) -> None:

    entries = []
    for repository in repositories:
        entry = {"name": repository.name, "checkout": os.fspath(repository.checkout)}
        if repository.base is not None:
            entry["base"] = repository.base
        entries.append(entry)
    path.parent.mkdir(parents=True, exist_ok=True)
    atomic_file.write_text(path, json.dumps({"schema": HOST_SCHEMA, "repositories": entries}, indent=2) + "\n")


def pin(root: Path, repositories: Iterable[HostRepository], *, owned: Collection[str]) -> Pinning:
    """
    Pin unowned repos (owned matched by real paths) at their current clone commit and write the
    snapshot host input.
    Never fails a gate: unpinnable repos stay at their host-named paths with the reason recorded.
    """

    repositories = tuple(repositories)
    named: list[HostRepository] = []
    pins: list[Pin] = []
    unpinned: list[tuple[str, str]] = []
    for repository in repositories:
        if os.path.realpath(repository.checkout) in owned:
            named.append(repository)
            continue
        if is_snapshot(root, repository.checkout):
            # Pinned already, earlier in this process: it stays as it stands.
            commit = head(repository.checkout)
            if commit is not None:
                pins.append(Pin(repository.name, repository.checkout, repository.checkout, commit))
            named.append(repository)
            continue
        try:
            commit = head(repository.checkout)
            if commit is None:
                raise PinError("it has no commit yet")
            if not is_clean(repository.checkout):
                raise PinError("it holds uncommitted changes, so the jobs it reaches run without proofs")
            pinned = snapshot(root, repository.name, repository.checkout, commit,
                              required_commits=(repository.base,) if repository.base else ())
        except (OSError, PinError) as error:
            unpinned.append((repository.name, str(error)))
            named.append(repository)
            continue
        pins.append(Pin(repository.name, repository.checkout, pinned, commit))
        named.append(HostRepository(repository.name, pinned, repository.base))
    retire(root, pins)
    host_input = snapshot_root(root) / HOST_INPUT_NAME
    if not pins:
        host_input.unlink(missing_ok=True)
        return Pinning(tuple(named), (), tuple(unpinned), None)
    try:
        write_host_input(host_input, named)
    except OSError as error:
        reason = f"the host input naming its snapshot cannot be written ({error})"
        return Pinning(repositories, (), (*unpinned, *((pin.name, reason) for pin in pins)), None)
    return Pinning(tuple(named), tuple(pins), tuple(unpinned), host_input)
