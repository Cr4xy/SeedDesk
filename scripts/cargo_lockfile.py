#!/usr/bin/env python3
"""Write or check a Cargo lockfile after its path packages changed, moving no
registry release.

`scripts/cargo.sh` forces `--locked` on every command that resolves, so a
change to what a path package depends on -- a new SeedDesk crate, a shared app
crate gaining or losing a dependency, an app taking up a shared crate or
dropping one -- needs its lockfiles written by something else. That used to be
a hand edit, which put entries under the wrong package and was caught only by a
locked build late in the gate. This is that something else:

    ./scripts/cargo.sh [--manifest-path MANIFEST] lock [--check]
    ./scripts/cargo.sh [--manifest-path MANIFEST] lock --adopt-exact=CRATE@VERSION
    ./scripts/cargo.sh lock --all [--check]        (`make lockfiles`)

Cargo itself writes the lockfile, with `cargo update --workspace`, which reads
every path package again and keeps every registry release the lockfile already
holds. It runs in a mirror of the checkout with copies of the manifests and
lockfiles and empty stand-ins for all other files. By default, the loopback
crates.io index offers only releases SeedDesk's lockfiles already pin, with
source downloads disabled. The result is held to three rules:

- no crates.io release the lockfile held changes, neither to another release
  of the same compatibility line nor to another checksum;
- every crates.io release it adds is pinned, with the same checksum, in a
  SeedDesk lockfile;
- nothing from any other source enters.

What the change no longer needs is removed. A lockfile that would break a rule
is left as it was, and the refusal names the release and the rule.

For a crate name no lockfile pins, `--adopt-exact` selects a release for one
manifest. The new release and any new transitive dependencies must pass the
supply-chain precheck before the lockfile is written.

`--check` writes nothing. It offers Cargo only the lockfile's own releases and
fails, naming the difference, when Cargo would write anything other than the
lockfile as it stands. Every lockfile's advisory job (`osv-root`,
`osv-app-<id>`, `osv-shared-seeddesk-app-commons`) runs it after the
supply-chain precheck, so a stale or misplaced entry fails a gate in seconds
rather than in a locked build much later. An asset repository that keeps its own
dependencies (`dependency_policy = false`) is left to its own tools, as the
precheck leaves it.

A shared app crate with dev dependencies keeps a separate test lockfile for
its own workspace. Cargo cannot test it as a nonmember of an app workspace;
the app lockfiles cover its production graph, and its own lock covers the
selected package's dev graph. Both use this same restricted writer/checker.
"""

from __future__ import annotations

import argparse
from datetime import datetime, timezone
from concurrent.futures import ThreadPoolExecutor
from dataclasses import dataclass
import json
import os
from pathlib import Path
import shlex
import stat
import subprocess
import sys
import tempfile
import threading
import tomllib
from typing import Iterable

_SCRIPTS_DIRECTORY = Path(__file__).resolve().parent
if str(_SCRIPTS_DIRECTORY) not in sys.path:
    sys.path.insert(0, str(_SCRIPTS_DIRECTORY))
import app_api  # noqa: E402
import app_location  # noqa: E402
import atomic_file  # noqa: E402
from dependency_security import (  # noqa: E402
    CHECKSUM,
    CRATES_IO_SOURCE,
    MAX_LOCKFILE_BYTES,
    PACKAGE_NAME,
    PACKAGE_VERSION,
    PrecheckError,
    PublicRecords,
    repository_keeping_its_own_dependencies,
)
import dependency_updates  # noqa: E402
import dependency_security  # noqa: E402
import rust_toolchain  # noqa: E402

#: The name the loopback index stands in for crates.io under.
REGISTRY_NAME = "seeddesk-pinned"
USER_AGENT = "SeedDesk cargo-lockfile/1"
#: Cargo processes resolving at once for `--all`. Resolution is one thread
#: each and compiles nothing.
MAX_RESOLVERS = 4
#: What the mirror copies; every other file is an empty stand-in. The root
#: definitions name the crates SeedDesk offers its apps (scripts/app_api.py).
COPIED_NAMES = frozenset({"Cargo.toml", "Cargo.lock", app_api.DEFINITIONS})
MAX_GIT_PATHS = 100_000


class LockfileError(RuntimeError):
    """A lockfile cannot be written or checked."""


@dataclass(frozen=True)
class Entry:

    name: str
    version: str
    source: str | None
    checksum: str | None
    dependencies: tuple[str, ...]

    @property
    def key(self) -> tuple[str, str, str | None]:
        return (self.name.casefold(), self.version, self.source)

    def display(self) -> str:
        return f"{self.name} {self.version}"


@dataclass(frozen=True)
class Scope:

    #: The lockfile as a person names it: its path below the checkout.
    label: str
    manifest: Path
    lockfile: Path
    root_workspace: bool


@dataclass(frozen=True)
class Pin:
    checksum: str
    #: The lockfile that pins it, as a person names it.
    where: str


#: Every pinned crates.io release, by folded crate name and then version.
Pins = dict[str, dict[str, Pin]]


@dataclass(frozen=True)
class Outcome:
    scope: Scope
    before: bytes | None
    after: bytes | None
    changes: tuple[str, ...] = ()
    #: The rules the resolution would break; nothing is written.
    refusals: tuple[str, ...] = ()
    unresolved: str | None = None

    @property
    def changed(self) -> bool:
        return self.before != self.after


def read_entries(lockfile: Path, data: bytes) -> tuple[Entry, ...]:
    try:
        document = tomllib.loads(data.decode("utf-8"))
    except (UnicodeDecodeError, tomllib.TOMLDecodeError) as error:
        raise LockfileError(f"cannot read {lockfile}: {error}") from error
    values = document.get("package", [])
    if not isinstance(values, list):
        raise LockfileError(f"{lockfile} has no package array")
    entries: list[Entry] = []
    for index, value in enumerate(values):
        if not isinstance(value, dict):
            raise LockfileError(f"{lockfile} package {index} is not a table")
        name, version = value.get("name"), value.get("version")
        source, checksum = value.get("source"), value.get("checksum")
        dependencies = value.get("dependencies", [])
        if not isinstance(name, str) or not PACKAGE_NAME.fullmatch(name):
            raise LockfileError(f"{lockfile} package {index} has an invalid name")
        if not isinstance(version, str) or not PACKAGE_VERSION.fullmatch(version):
            raise LockfileError(f"{lockfile} package {name} has an invalid version")
        if source is not None and not isinstance(source, str):
            raise LockfileError(f"{lockfile} package {name} {version} has an invalid source")
        if source == CRATES_IO_SOURCE and (
            not isinstance(checksum, str) or not CHECKSUM.fullmatch(checksum)
        ):
            raise LockfileError(f"{lockfile} package {name} {version} has no valid checksum")
        if not isinstance(dependencies, list) or not all(
            isinstance(dependency, str) for dependency in dependencies
        ):
            raise LockfileError(f"{lockfile} package {name} {version} has invalid dependencies")
        entries.append(Entry(name, version, source, checksum if isinstance(checksum, str) else None,
                             tuple(dependencies)))
    return tuple(entries)


def _read_lockfile(path: Path) -> bytes | None:

    try:
        metadata = path.lstat()
    except FileNotFoundError:
        return None
    except OSError as error:
        raise LockfileError(f"cannot inspect {path}: {error}") from error
    if not stat.S_ISREG(metadata.st_mode):
        raise LockfileError(f"{path} must be a regular file")
    if metadata.st_size > MAX_LOCKFILE_BYTES:
        raise LockfileError(f"{path} is larger than a Cargo lockfile may be")
    try:
        return path.read_bytes()
    except OSError as error:
        raise LockfileError(f"cannot read {path}: {error}") from error


def add_pins(pins: Pins, entries: Iterable[Entry], where: str) -> None:
    """Record every crates.io release `entries` pin, refusing a release two
    lockfiles pin with different checksums."""

    for entry in entries:
        if entry.source != CRATES_IO_SOURCE or entry.checksum is None:
            continue
        releases = pins.setdefault(entry.name.casefold(), {})
        known = releases.get(entry.version)
        if known is None:
            releases[entry.version] = Pin(entry.checksum, where)
        elif known.checksum != entry.checksum:
            raise LockfileError(
                f"{known.where} and {where} pin {entry.display()} with different checksums")


def scope_for(root: Path, manifest: Path) -> Scope:
    """The lockfile `manifest` resolves into, which `scripts/cargo.sh` has
    already admitted as one of SeedDesk's manifests."""

    try:
        relative = manifest.relative_to(root)
    except ValueError:
        raise LockfileError(f"{manifest} is not below {root}") from None
    root_workspace = relative == Path("Cargo.toml")
    lockfile = manifest.parent / "Cargo.lock"
    if relative.parts[:2] == ("crates", "apps") and _read_lockfile(lockfile) is None:
        try:
            own_tests = app_api.has_dev_dependencies(manifest)
            if own_tests and not isinstance(app_api._manifest(manifest).get("workspace"), dict):
                raise LockfileError(f"{relative} needs its own [workspace] for its test lockfile")
        except app_api.InterfaceError as error:
            raise LockfileError(str(error)) from error
        if not own_tests:
            raise LockfileError(
                f"{relative.parent} has no lockfile of its own: it is locked in every app "
                "that uses it, so lock those apps instead (or every lockfile, with --all)")
    return Scope((relative.parent / "Cargo.lock").as_posix(), manifest, lockfile, root_workspace)


def every_scope(root: Path) -> tuple[Scope, ...]:
    """Every lockfile that keeps SeedDesk's dependency policy: the root
    workspace's, every app's and every shared crate's that has its own."""

    try:
        # Catalog validation requires completed app lockfiles. Discovery must
        # also admit a new app whose first lockfile this command will write.
        repositories = dependency_updates.named_repositories(root)
        linked = tuple(app_location.HostRepository(repository.name,
            root / repository.path, repository.base) for repository in repositories)
        scopes = dependency_updates.scope_paths(root, linked)
    except dependency_updates.UpdateAuditError as error:
        raise LockfileError(str(error)) from error
    return tuple(
        Scope(
            scope.lockfile.relative_to(root).as_posix(),
            scope.manifest,
            scope.lockfile,
            scope.manifest == root / "Cargo.toml",
        )
        for scope in scopes
    )


class RecordSource:
    """Shared crates.io sparse-index record source backed by the precheck's host-wide PublicRecords
    cache. Coalesces concurrent queries from parallel lockfile resolvers so each crate is fetched
    once.
    """

    def __init__(self, records: object | None = None) -> None:
        self._records = records or PublicRecords.globally_cached(user_agent=USER_AGENT)
        self._condition = threading.Condition()
        self._answers: dict[str, bytes] = {}
        self._asking: set[str] = set()

    def get(self, name: str) -> bytes:
        folded = name.casefold()
        with self._condition:
            while folded in self._asking:
                self._condition.wait()
            known = self._answers.get(folded)
            if known is not None:
                return known
            self._asking.add(folded)
        raw = None
        try:
            raw = self._records.registry_index_name(name)
        except PrecheckError as error:
            raise LockfileError(f"cannot read crates.io's index record of {name}: {error}") from error
        finally:
            with self._condition:
                self._asking.discard(folded)
                if raw is not None:
                    self._answers[folded] = raw
                self._condition.notify_all()
        return raw


class PinnedIndex:
    """Loopback index serving crates.io sparse records filtered down to releases in pins. Served via
    FilteredRegistryServer (scripts/dependency_updates.py), which points Cargo source downloads at
    nothing.
    """

    def __init__(self, pins: Pins, source: RecordSource) -> None:
        self._pins = pins
        self._source = source
        self._lock = threading.Lock()
        #: The crate names Cargo asked for that no offered lockfile pins.
        self.unpinned: set[str] = set()

    def get(self, name: str) -> tuple[bytes, tuple]:
        releases = self._pins.get(name.casefold())
        if not releases:
            with self._lock:
                self.unpinned.add(name)
            return b"", ()
        offered: list[bytes] = []
        for line in self._source.get(name).splitlines():
            if not line.strip():
                continue
            try:
                record = json.loads(line)
            except json.JSONDecodeError as error:
                raise LockfileError(f"crates.io's index record of {name} is malformed: {error}") from error
            pin = releases.get(record.get("vers")) if isinstance(record, dict) else None
            if pin is None:
                continue
            if record.get("cksum") != pin.checksum:
                raise LockfileError(
                    f"crates.io's index gives {name} {record.get('vers')} another checksum "
                    f"than {pin.where} pins")
            offered.append(line.rstrip(b"\r") + b"\n")
        return b"".join(offered), ()


class AdoptingIndex(PinnedIndex):
    """Index for explicit new dependency adoption that retains all existing-name pins without
    upgrading them. New transitive names are limited to age-eligible releases and prechecked before
    the generated lockfile is published.
    """

    def __init__(self, pins: Pins, source: RecordSource, exact: dict[str, str], now: datetime):
        super().__init__(pins, source)
        self.exact = exact
        self.cutoff = now - dependency_security.MINIMUM_RELEASE_AGE

    def get(self, name: str) -> tuple[bytes, tuple]:
        if name.casefold() in self._pins:
            return super().get(name)
        raw, releases = dependency_updates.eligible_registry_index(name, self._source.get(name), self.cutoff)
        wanted = self.exact.get(name.casefold())
        if wanted is not None:
            raw = b"".join(line + b"\n" for line in raw.splitlines()
                           if json.loads(line)["vers"] == wanted)
            releases = tuple(release for release in releases if release.version == wanted)
        return raw, releases


def precheck_adoption(entries: tuple[Entry, ...], source: RecordSource, manifest: Path, now: datetime) -> None:
    """No Cargo source code is consumed: check the resolver's exact new selections."""
    packages = tuple(dependency_security.Package(entry.name, entry.version, entry.checksum)
                     for entry in entries)
    records = source._records
    withdrawn: list = []
    registry = dependency_security.check_registry(packages, records, now, withdrawn)
    dependency_security.report_withdrawal_exceptions(withdrawn)
    advisory, notices = dependency_security.check_osv(packages, records)
    standing, admitted = dependency_security.check_standing(packages, records, manifest, now)
    findings = [*registry, *advisory, *standing]
    if findings:
        raise LockfileError("new dependency precheck refused:\n" + "\n".join(
            f"{finding.package.display}: {finding.classification}: {finding.detail}"
            + (f"\n{dependency_security.quoted_summary(finding.summary, '    ')}" if finding.summary else "")
            for finding in findings))
    for notice in notices:
        print(f"New dependency notice: {notice.package.display}: {notice.advisory} ({notice.classification}).\n"
              + dependency_security.quoted_summary(notice.summary, "    "), file=sys.stderr)
    if admitted:
        print(f"Existing approved audits admitted: {', '.join(admitted)}", file=sys.stderr)


def _listed(checkout: Path) -> list[Path]:

    try:
        completed = subprocess.run(
            ["/usr/bin/git", "-C", str(checkout), "ls-files", "--cached", "--others",
             "--exclude-standard", "-z"],
            capture_output=True, check=True, timeout=120,
        )
    except (OSError, subprocess.SubprocessError) as error:
        detail = error.stderr.decode("utf-8", "replace").strip() if isinstance(
            error, subprocess.CalledProcessError) else str(error)
        raise LockfileError(f"cannot list the files of {checkout}: {detail}") from error
    raws = [raw for raw in completed.stdout.split(b"\0") if raw]
    if len(raws) > MAX_GIT_PATHS:
        raise LockfileError(f"{checkout} holds more than {MAX_GIT_PATHS} files")
    paths = []
    for raw in raws:
        relative = Path(os.fsdecode(raw))
        if relative.is_absolute() or ".." in relative.parts:
            raise LockfileError(f"Git listed the unsafe path {relative} in {checkout}")
        paths.append(relative)
    return paths


def _mirror_tree(source_root: Path, listed: Path, destination: Path) -> None:
    """Mirror the checkout `listed`, read below `source_root`, into
    `destination`: manifests and lockfiles copied, every other file empty."""

    mirror_paths(source_root, _listed(listed), destination)


def mirror_paths(source_root: Path, paths: Iterable[Path], destination: Path, *,
                 copied_names: frozenset[str] = COPIED_NAMES) -> None:

    for relative in paths:
        source = source_root / relative
        target = destination / relative
        try:
            metadata = source.lstat()
        except FileNotFoundError:
            # A deletion not yet committed stays deleted in the mirror.
            continue
        except OSError as error:
            raise LockfileError(f"cannot inspect {source}: {error}") from error
        target.parent.mkdir(parents=True, exist_ok=True)
        if stat.S_ISLNK(metadata.st_mode):
            target.symlink_to(os.readlink(source))
        elif not stat.S_ISREG(metadata.st_mode):
            raise LockfileError(f"{source} is neither a regular file nor a symbolic link")
        elif relative.name in copied_names:
            atomic_file.write_bytes(target, source.read_bytes())
        else:
            # Cargo only asks whether a target's source exists.
            target.touch()


def mirror_checkout(root: Path, destination: Path) -> None:
    """Mirror `root` and every asset repository the host names, at the path
    SeedDesk's tools name it by (scripts/app_location.py)."""

    _mirror_tree(root, root, destination)
    try:
        repositories = app_location.host_repositories()
        app_location.link_repositories(root, repositories)
    except (app_location.HostInputError, OSError) as error:
        raise LockfileError(f"cannot reach the asset repositories the host named: {error}") from error
    for repository in repositories:
        _mirror_tree(root / repository.path, repository.checkout, destination / repository.path)


def _line(version: str) -> tuple[int, ...]:
    # The numbers Cargo's caret holds fixed: one release per line per graph.
    return dependency_updates._compatibility_line(version)


def judge(before: tuple[Entry, ...], after: tuple[Entry, ...], pins: Pins) -> tuple[list[str], list[str]]:

    old = {entry.key: entry for entry in before}
    new = {entry.key: entry for entry in after}
    changes: list[str] = []
    refusals: list[str] = []
    added: list[Entry] = []
    for key, entry in sorted(new.items()):
        if key in old:
            if entry.checksum != old[key].checksum:
                refusals.append(f"{entry.display()} would change its checksum")
            continue
        if entry.source is None:
            changes.append(f"adds the path package {entry.display()}")
        elif entry.source != CRATES_IO_SOURCE:
            refusals.append(
                f"{entry.display()} would come from {entry.source}; SeedDesk takes registry "
                "packages from crates.io only")
        else:
            pin = pins.get(entry.name.casefold(), {}).get(entry.version)
            if pin is None or pin.checksum != entry.checksum:
                refusals.append(f"{entry.display()} is pinned in no SeedDesk lockfile")
            else:
                added.append(entry)
                changes.append(f"adds {entry.display()}, which {pin.where} pins")
    removed = [entry for key, entry in sorted(old.items()) if key not in new]
    for entry in removed:
        moved = [other for other in added if other.name.casefold() == entry.name.casefold()
                 and other.source == entry.source and _line(other.version) == _line(entry.version)]
        if entry.source == CRATES_IO_SOURCE and moved:
            refusals.append(
                f"{entry.name} would move from {entry.version} to {moved[0].version}: the manifests "
                f"ask for a release of it this lockfile does not hold. Moving a release is a "
                "dependency upgrade, which this never makes")
        elif entry.source is None:
            changes.append(f"removes the path package {entry.display()}")
        else:
            changes.append(f"removes {entry.display()}, which nothing needs any more")
    for key, entry in sorted(new.items()):
        previous = old.get(key)
        if entry.source is not None or previous is None:
            continue
        gained = sorted(set(entry.dependencies) - set(previous.dependencies))
        lost = sorted(set(previous.dependencies) - set(entry.dependencies))
        if gained:
            changes.append(f"{entry.display()} now depends on {', '.join(gained)}")
        if lost:
            changes.append(f"{entry.display()} no longer depends on {', '.join(lost)}")
    if before and after and not changes and not refusals:
        # Cargo writes the same graph differently, for example in another order.
        changes.append("rewrites the lockfile as Cargo writes it")
    return changes, refusals


def _cargo_progress(line: str) -> bool:

    words = line.split()
    return bool(words) and words[0] in ("Updating", "Locking")


@dataclass(frozen=True)
class CargoRun:

    returncode: int
    #: What Cargo said, its progress lines left out and the mirror named as
    #: the caller asked.
    detail: str
    lockfile: bytes | None


def cargo_update(
    root: Path,
    mirror: Path,
    work: Path,
    manifest: Path,
    *,
    label: str,
    root_workspace: bool,
    crates_io: Iterable[str],
    offline: bool = False,
    shown_as: str,
) -> CargoRun:
    """Run cargo update --workspace for manifest in mirror using isolated work dir (Cargo home and
    app-interface config) and crates_io override. Rewrites mirror path mentions in output to
    shown_as (stripping trailing slash for root package).
    """

    environment = dependency_updates._cargo_environment(work / "cargo-home", root)
    command = [
        *rust_toolchain.rustup_command("run", environment["RUSTUP_TOOLCHAIN"], "cargo"), "update",
        "--workspace", "--manifest-path", str(manifest), "--color", "never",
    ]
    for setting in crates_io:
        command += ["--config", setting]
    if not root_workspace:
        try:
            if app_api.named(manifest):
                # SeedDesk's crates, as scripts/cargo.sh supplies them, from the mirror.
                registry = work / app_api.OFFLINE_REGISTRY
                (registry / "index").mkdir(parents=True)
                configuration = work / "app-interface.toml"
                atomic_file.write_text(configuration, app_api.configuration(mirror, manifest, registry))
                command += ["--config", str(configuration)]
        except app_api.InterfaceError as error:
            raise LockfileError(f"cannot resolve the SeedDesk crates {label} names: {error}") from error
    if offline:
        command.append("--offline")
    completed = subprocess.run(
        command, cwd="/", env=environment, text=True, capture_output=True, check=False)
    said = (completed.stdout + completed.stderr).replace(f"{mirror}/", shown_as)
    lines = said.replace(str(mirror), shown_as.rstrip("/") or ".").splitlines()
    detail = "\n".join(line for line in lines if not _cargo_progress(line)).strip()
    return CargoRun(completed.returncode, detail, _read_lockfile(manifest.parent / "Cargo.lock"))


def resolve(
    root: Path,
    mirror: Path,
    scratch: Path,
    scope: Scope,
    pins: Pins,
    source: RecordSource,
    *,
    check: bool,
    adopt_exact: dict[str, str] | None = None,
) -> Outcome:

    before = _read_lockfile(scope.lockfile)
    if before is None and check:
        return Outcome(scope, None, None, unresolved="It has no lockfile yet.")
    manifest = mirror / scope.manifest.relative_to(root)
    work = Path(tempfile.mkdtemp(prefix="scope-", dir=scratch))
    now = datetime.now(timezone.utc)
    exact = adopt_exact or {}
    if exact and check:
        raise LockfileError("new dependency adoption cannot be combined with check mode")
    if any(name in pins for name in exact):
        raise LockfileError("--adopt-exact selects only crate names no SeedDesk lockfile pins; use the updater for upgrades")
    index = AdoptingIndex(pins, source, exact, now) if exact else PinnedIndex(pins, source)
    with dependency_updates.FilteredRegistryServer(index) as server:
        # Cargo names the mirror's paths; a person knows the checkout's.
        completed = cargo_update(
            root, mirror, work, manifest, label=scope.label, root_workspace=scope.root_workspace,
            crates_io=(f'source.crates-io.replace-with="{REGISTRY_NAME}"',
                       f'source.{REGISTRY_NAME}.registry="{server.url}"'),
            shown_as=f"{root}/")
    if server.error is not None:
        if isinstance(server.error, LockfileError):
            raise server.error
        raise LockfileError(f"the loopback index failed: {server.error}") from server.error
    if completed.returncode != 0:
        detail = completed.detail
        # Cargo also asks for a name's other spellings (`a-b` for `a_b`);
        # only the one its error names was missing.
        folded = detail.casefold()
        missing = sorted(name for name in index.unpinned if f"`{name}`" in folded)
        if missing and check:
            detail += f"\n{scope.label} holds no release of {', '.join(missing)}."
        elif missing:
            options = " ".join(f"--adopt-exact={name}@VERSION" for name in missing)
            detail += (
                f"\nNo SeedDesk lockfile pins {', '.join(missing)}. Replace VERSION with the exact "
                "release you chose and run this from the SeedDesk root.\n"
                f"  {_fix(scope, root)} {options}\n"
                f"SeedDesk runs its supply-chain checks before writing {scope.label}.")
        return Outcome(scope, before, before, unresolved=detail)
    after = completed.lockfile
    old = read_entries(scope.lockfile, before) if before is not None else ()
    new = read_entries(manifest.parent / "Cargo.lock", after) if after is not None else ()
    if exact:
        selected = {entry.name.casefold(): entry for entry in new if entry.source == CRATES_IO_SOURCE}
        if any(name not in selected or selected[name].version != version for name, version in exact.items()):
            raise LockfileError("the generated lockfile does not select every requested exact new dependency")
        additions = tuple(entry for entry in new if entry.source == CRATES_IO_SOURCE
                          and entry.name.casefold() not in pins)
        try:
            precheck_adoption(additions, source, scope.manifest, now)
        except PrecheckError as error:
            raise LockfileError(f"new dependency precheck unavailable: {error}") from error
        pins = {name: dict(releases) for name, releases in pins.items()}
        for entry in additions:
            pins.setdefault(entry.name.casefold(), {})[entry.version] = Pin(entry.checksum,
                "the explicitly requested, supply-chain-checked new dependency resolution")
    changes, refusals = judge(old, new, pins)
    return Outcome(scope, before, after, tuple(changes), tuple(refusals))


def offered_pins(scope_list: tuple[Scope, ...], everything: tuple[Scope, ...]) -> Pins:
    pins: Pins = {}
    # A lockfile's own releases come first, so they are named as its own.
    for scope in (*scope_list, *everything):
        data = _read_lockfile(scope.lockfile)
        if data is not None:
            add_pins(pins, read_entries(scope.lockfile, data), scope.label)
    return pins


def run(
    root: Path,
    scopes: tuple[Scope, ...],
    *,
    check: bool,
    everything: tuple[Scope, ...] = (),
    records: object | None = None,
    adopt_exact: dict[str, str] | None = None,
) -> list[Outcome]:

    source = RecordSource(records)
    # Only SeedDesk's own scopes pin releases. A lockfile an upstream archive
    # carried beside a vendored crate is upstream's resolution of upstream's
    # manifest, and pins nothing here.
    shared = offered_pins((), everything) if not check else {}
    with tempfile.TemporaryDirectory(prefix="seeddesk-cargo-lockfile-") as temporary:
        scratch = Path(temporary)
        mirror = scratch / "checkout"
        mirror_checkout(root, mirror)

        def one(scope: Scope) -> Outcome:
            pins = offered_pins((scope,), ())
            for name, releases in shared.items():
                for version, pin in releases.items():
                    pins.setdefault(name, {}).setdefault(version, pin)
            return resolve(root, mirror, scratch, scope, pins, source, check=check, adopt_exact=adopt_exact)

        with ThreadPoolExecutor(max_workers=min(MAX_RESOLVERS, max(1, len(scopes))),
                                thread_name_prefix="seeddesk-lockfile") as pool:
            outcomes = list(pool.map(one, scopes))
    if not check:
        for outcome in outcomes:
            if outcome.changed and not outcome.refusals and outcome.unresolved is None:
                if _read_lockfile(outcome.scope.lockfile) != outcome.before:
                    raise LockfileError(
                        f"{outcome.scope.label} changed while it was being resolved; run this again")
                atomic_file.write_bytes(outcome.scope.lockfile, outcome.after)
    return outcomes


def _fix(scope: Scope, root: Path) -> str:
    if scope.root_workspace:
        return "./scripts/cargo.sh lock"
    manifest = shlex.quote(scope.manifest.relative_to(root).as_posix())
    return f"./scripts/cargo.sh --manifest-path {manifest} lock"


def report(outcomes: list[Outcome], root: Path, *, check: bool) -> bool:

    fine = True
    for outcome in outcomes:
        label = outcome.scope.label
        if outcome.unresolved is not None:
            fine = False
            lead = (f"{label} does not hold what its manifests need" if check
                    else f"Left {label} as it was: Cargo could not resolve its manifests")
            print(f"{lead}:\n{_indent(outcome.unresolved)}")
            if check:
                print(f"  Write it with: {_fix(outcome.scope, root)}")
        elif outcome.refusals:
            fine = False
            print(f"Left {label} as it was, because resolving it")
            for refusal in outcome.refusals:
                print(f"  - {refusal}")
        elif not outcome.changed:
            print(f"{label} matches its manifests.")
        elif check:
            fine = False
            print(f"{label} does not match its manifests. Resolving it")
            for change in outcome.changes:
                print(f"  - {change}")
            print(f"  Write it with: {_fix(outcome.scope, root)}")
        else:
            print(f"Wrote {label}, which now")
            for change in outcome.changes:
                print(f"  - {change}")
    return fine


def _indent(text: str) -> str:
    return "\n".join(f"  {line}" for line in text.splitlines())


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__.split("\n\n", 1)[0])
    parser.add_argument("--root", type=Path, required=True, help="SeedDesk's checkout")
    parser.add_argument("--manifest", type=Path, help="the manifest whose lockfile to resolve")
    parser.add_argument("--all", action="store_true",
                        help="every lockfile that keeps SeedDesk's dependency policy")
    parser.add_argument("--check", action="store_true",
                        help="write nothing; fail when a lockfile does not match its manifests")
    parser.add_argument("--adopt-exact", action="append", default=[], metavar="CRATE@VERSION",
                        help="explicitly adopt a new crate name/version and age-eligible new transitives after the full supply-chain precheck")
    arguments = parser.parse_args(argv)
    root = Path(os.path.abspath(arguments.root))
    manifest = Path(os.path.abspath(arguments.manifest)) if arguments.manifest else None
    exact = {}
    for specification in arguments.adopt_exact:
        name, separator, version = specification.partition("@")
        if (not separator or not PACKAGE_NAME.fullmatch(name) or not PACKAGE_VERSION.fullmatch(version)
                or name.casefold() in exact):
            parser.error("each --adopt-exact requires one distinct CRATE@VERSION")
        exact[name.casefold()] = version
    if exact and (arguments.all or arguments.check):
        parser.error("--adopt-exact names one manifest and cannot be combined with --all or --check")
    if arguments.all and manifest not in (None, root / "Cargo.toml"):
        parser.error("--all resolves every lockfile and takes no other manifest")
    if not arguments.all and manifest is None:
        parser.error("name a --manifest, or --all")
    keeping = None if arguments.all else repository_keeping_its_own_dependencies(manifest)
    if keeping is not None:
        # As the precheck before it: such an app's dependencies are its own.
        print(f"Asset repository {keeping} keeps its own dependencies (dependency_policy = false in its "
              "seeddesk-app-repository.toml), so its lockfile is not SeedDesk's to "
              f"{'check' if arguments.check else 'write'}.")
        return 0 if arguments.check else 1
    try:
        if arguments.all:
            scopes = every_scope(root)
            everything = scopes
        else:
            scopes = (scope_for(root, manifest),)
            everything = () if arguments.check else every_scope(root)
        if arguments.check:
            print(f"Checking {len(scopes)} lockfile(s) against their own releases.", flush=True)
        else:
            print(f"Resolving {len(scopes)} lockfile(s) from the crates.io releases SeedDesk's "
                  "lockfiles pin.", flush=True)
        outcomes = run(root, scopes, check=arguments.check, everything=everything, adopt_exact=exact)
    except LockfileError as error:
        print(f"Cannot {'check' if arguments.check else 'write'} the lockfile: {error}", file=sys.stderr)
        return 1
    return 0 if report(outcomes, root, check=arguments.check) else 1


if __name__ == "__main__":
    raise SystemExit(main())
