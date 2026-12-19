#!/usr/bin/env python3
"""Taking a checked test build another checkout already compiled.

`scripts/test_job_rust.py build` compiles one selection's release test
executables. Every chat, the merge manager, the canonical checkout and the
flake hunt compile the same selections, very often from exactly the same
inputs in another directory. This module lets one of them take what another
compiled, through the store `scripts/checked_test_store.py` keeps, and says
precisely when that is the same as compiling here.

**What an entry is the same as.** Two levels, like a compiler cache's direct
mode. The *recipe* covers everything that is not a file the compiler read:
the selection (the record, its invocations, the app or the shared crate and
the apps whose graphs build it), the scripts that shape the compilation
(`RECIPE_FILES`, `scripts/cargo.sh` with its checked-test policy among them),
the Rust compiler the checkout pins and the versions of the declared host
packages whose native libraries and headers a build links (the environment a
build job's key covers), and the relocation scheme below. The *inputs* are
what the producer's build actually read, which no declared mapping is trusted
to know: every source file in rustc's dep-info for every unit Cargo reported,
fresh or not; every path a path package's build script declared with
`rerun-if-changed`, or the whole package when it declared none, as Cargo
itself then watches it; every path package's `Cargo.toml`, the invocation's
manifest and its `Cargo.lock`; the app catalog `scripts/cargo.sh` generates
for a root build, and the notice inventory it exports for an app build below
the checkout's `target/`, each by what it is generated from, since a build
generates them itself and no other checkout need hold them; and any other
absolute file the compiler read, by content. A build that read any other file
below `target/` outside its own Cargo target is never kept.
Registry and git dependencies are pinned by the lockfile and the toolchain by
its identity, so neither is hashed. An entry is taken only when its recipe
matches and every one of its inputs hashes the same in the receiving checkout.
The environment `scripts/cargo.sh` gives the compiler is fixed by its own
content, except for a few values that differ from run to run
(`VARYING_ENVIRONMENT`): a unit whose dep-info, or a build script that
declares, depends on one of those is never kept.

**Making the outputs fit another checkout.** Test executables carry absolute
paths of the checkout they were compiled in: `env!("CARGO_MANIFEST_DIR")`,
`OUT_DIR`, `CARGO_BIN_EXE_*`, the source paths of path dependencies outside
their workspace. A checked test build therefore hands Cargo the checkout by a
name of one fixed length, `RELOCATION_LENGTH` bytes: a link below the target
(`ALIAS_DIRECTORY`) back to the checkout, padded to that length
(`scripts/cargo.sh --relocatable-root`). Every compiled path then starts with
that one string, which is replaced, byte for byte and at the same length, by
the checkout's own name followed by slashes. The executables a checkout runs
therefore name *its* sources, fixtures, other jobs' outputs (`target/release`
and the like) and its own target, whichever checkout compiled them. Entries
keep the outputs with a neutral placeholder in that place; publication
refuses outputs that still name the producing checkout any other way, so an
executable never reaches another checkout reading the producer's files. The
record the test jobs read (`target/test-jobs/rust/<record>.json`) is written
by the receiving checkout with its own paths, and the app catalog a root test
reads at run time is regenerated there as `scripts/cargo.sh` does.

**Who restores and who compiles.** A gate admits a job it found an entry for
only to restore it (`ADMISSION_ENVIRONMENT`), under the Test Worker Pool
identity `<job>` + `RESTORE_SUFFIX` and the pool kind `restore`, so a restore
neither waits for nor inherits a compilation's estimate; the entry is pinned
against collection until the run ends. Should the restore not succeed after
all, the job exits `RESTORE_MISSED_STATUS` without compiling, and the gate
admits it again as an ordinary compilation. Any other run looks for an entry
first, then holds the producer lease of its key while it compiles and
publishes; a run that finds another checkout holding that lease waits for it
and looks again. A gate offers a job whose lease another checkout holds only
once that lease is free. A run SDScheduler shows the store only read-only
(`component_store.READ_ONLY_STORE_ENVIRONMENT`: an ad-hoc command such as a
footage recording, or a build of uncommitted changes) restores an exact entry
the same way, and otherwise compiles without a lease and keeps nothing.

An entry is an output, never a proof: the job still runs and passes or fails
as its gate decides, its tests still run, and nothing here grants acceptance.
Restoring or not, the build writes the same record, and every test job runs
the executables it names exactly as before.
"""

from __future__ import annotations

from collections.abc import Callable, Iterable, Iterator, Mapping
from dataclasses import dataclass, field
import hashlib
import json
import os
from pathlib import Path
import posixpath
import re
import secrets
import shlex
import sys
import time

SCRIPTS = Path(__file__).resolve().parent
if os.fspath(SCRIPTS) not in sys.path:
    sys.path.insert(0, os.fspath(SCRIPTS))
import app_api  # noqa: E402
import checked_test_store as store  # noqa: E402
import compiler_cache  # noqa: E402
import rust_toolchain  # noqa: E402

#: How long the name a checked test build gives Cargo for its checkout is, in
#: bytes: the longest checkout name it fits is this minus the link's place
#: below the checkout and one character. A longer checkout compiles under its
#: own name and keeps nothing for other checkouts.
RELOCATION_LENGTH = 256
#: Where the link lives below the checkout; its name is `r` repeated.
ALIAS_DIRECTORY = "target/seeddesk-checked-tests/.relocatable"
#: What an entry keeps in place of the compiling checkout's name.
PLACEHOLDER = b"/@seeddesk-checked-test-checkout@".ljust(RELOCATION_LENGTH, b"@")
#: What an entry's record template keeps in place of the checkout's real name.
RECORD_ROOT_TOKEN = "@SEEDDESK_CHECKOUT@"
RECIPE_SCHEMA = 1

#: Set on a run the gate admitted only to restore its outputs.
ADMISSION_ENVIRONMENT = "SEEDDESK_CHECKED_TEST_ADMISSION"
RESTORE_ADMISSION = "restore"
#: What a run shown the store read-only is told of its builds' environments,
#: `{job: document}` as SDScheduler described them to its submitter: an ad-hoc
#: request is no job of SDScheduler's own, so nothing else gives it one, and
#: only a read-only run restoring exact entries reads it (`footage.py`).
GIVEN_ENVIRONMENTS = "SEEDDESK_CHECKED_TEST_ENVIRONMENTS"
#: The job's key at the gated commit, which names the compilation others wait for.
JOB_KEY_ENVIRONMENT = "SEEDDESK_CHECKED_TEST_JOB_KEY"
#: `off` makes a build compile here and keep nothing: a diagnostic baseline.
REUSE_SWITCH_ENVIRONMENT = "SEEDDESK_CHECKED_TEST_REUSE"
#: Where the job runner keeps a run's output (`test_job_runner.OUTPUT_ENVIRONMENT`).
OUTPUT_ENVIRONMENT = "SEEDDESK_JOB_OUTPUT_DIRECTORY"
#: What a run admitted only to restore exits with when it could not.
RESTORE_MISSED_STATUS = 86
#: The Test Worker Pool identity a restoration is admitted and measured as.
RESTORE_SUFFIX = ":restore"
#: The run's own account of what it did, beside its log.
REPORT_NAME = "checked-test-reuse.json"

#: The files whose content shapes a checked test compilation besides its inputs.
RECIPE_FILES = (
    "rust-toolchain.toml",
    "scripts/cargo.sh",
    "scripts/test_job_rust.py",
    "scripts/checked_test_reuse.py",
    "scripts/build_inputs.py",
    "scripts/app_api.py",
    "scripts/app_catalog.py",
    "scripts/app_location.py",
    "scripts/app_dependency_cache.py",
    "scripts/build_cache.py",
    "scripts/compiler_cache.py",
    "scripts/compiler_trace.py",
    # It names each of the checkout's packages its directory below the
    # checkout, which seeddesk-app-commons' location macros compile in.
    "scripts/dependency_rustc.py",
)
#: What `scripts/cargo.sh` hands the compiler that differs from run to run or
#: checkout to checkout without being a path it compiles through the link:
#: the compiler cache keys its units by the same list.
VARYING_ENVIRONMENT = compiler_cache.VARYING_ENVIRONMENT
#: How often a run waiting for another checkout's compilation looks again.
WAIT_POLL_SECONDS = 1.0
#: How long a gate trusts its look at the store before looking again.
PLAN_SECONDS = 15.0
APP_CATALOG_LEAF = "seeddesk-app-catalog/catalog.json"
#: The leaf of the notice inventory `scripts/app_api.py` exports for an app,
#: below `app_api.NOTICE_EXPORTS` in a directory named after the app's own.
NOTICE_INVENTORY_LEAF = "inventory.json"
#: How an entry names an app's notice inventory: kind `generated`, this and
#: the app's directory below the checkout.
NOTICE_INPUT = "app-notices/"
#: What computes a notice inventory from its source and the archives the
#: lockfile pins (`third_party_notices.compute`): an input of every build that
#: compiles one in, compared like any file. Never a recipe file: a scheduler
#: computes every gate's recipes with its own list, and one that named another
#: list after a restart would hold every gate open across it as changed.
NOTICE_GENERATOR = "scripts/third_party_notices.py"
#: What reads that source and digests it (`app_notice_source.read_source`),
#: which an entry compares the inventory by: an input of the same builds, for
#: the same reason and in the same way.
NOTICE_SOURCE_READER = "scripts/app_notice_source.py"


from build_inputs import (  # noqa: E402
    Ineligible, ChangedInput, parse_depinfo, parse_depinfo_stream, depinfo_facts, depinfo_paths,
    build_script_declarations as _build_script_declarations,
    build_script_output as _build_script_output,
    file_digest, tree_digest, unchanged_since, absent_since, cargo_home_source,
)


def digest(value: object) -> str:
    result = hashlib.sha256()
    for block in store.component_store.json_chunks(value, canonical=True):
        result.update(block)
    return result.hexdigest()


# ---------------------------------------------------------------------------
# Relocation
# ---------------------------------------------------------------------------


@dataclass(frozen=True)
class Relocation:
    """How one checkout names itself to the compiler, and in its executables."""

    root: Path
    alias: Path

    @property
    def alias_bytes(self) -> bytes:
        return os.fsencode(self.alias)

    @property
    def localized(self) -> bytes:
        """The checkout's own name, padded with slashes to the link's length:
        what every compiled path names the checkout as here."""

        name = os.fsencode(self.root)
        return name + b"/" * (RELOCATION_LENGTH - len(name))

    def cargo_path(self, real: Path) -> Path:
        """`real`, below this checkout, by the name Cargo is given."""

        return self.alias / real.relative_to(self.root)

    def real(self, reported: str) -> str:
        """A path Cargo reported, by the checkout's real name."""

        alias = os.fspath(self.alias)
        if reported == alias:
            return os.fspath(self.root)
        if reported.startswith(alias + "/"):
            return os.fspath(self.root) + reported[len(alias):]
        return reported

    def from_compiler(self, data: bytes) -> bytes:
        return data.replace(self.alias_bytes, self.localized)

    def localize(self, data: bytes) -> bytes:
        return data.replace(PLACEHOLDER, self.localized)

    def neutral(self, data: bytes, label: str) -> bytes:
        """`data` with this checkout's name replaced by the placeholder;
        `Ineligible` when the checkout is still named some other way."""

        data = data.replace(self.localized, PLACEHOLDER)
        # The resolved name too: rustc records the directory it compiles in
        # as the kernel resolves it, whatever name the checkout was given.
        for name in {os.fsencode(self.root), os.fsencode(self.alias), os.fsencode(os.path.realpath(self.root))}:
            if name in data:
                raise Ineligible(f"{label} names this checkout's own directory, which no other checkout has")
        return data

    def localize_chunks(self, source) -> Iterator[bytes]:
        yield from replace_chunks(source, PLACEHOLDER, self.localized)

    def neutral_chunks(self, source, label: str) -> Iterator[bytes]:
        transformed = replace_chunks(source, self.localized, PLACEHOLDER)
        forbidden = {os.fsencode(self.root), self.alias_bytes, os.fsencode(os.path.realpath(self.root))}
        tail = b""
        overlap = max(map(len, forbidden)) - 1
        for block in transformed:
            joined = tail + block
            if any(name in joined for name in forbidden):
                raise Ineligible(f"{label} names this checkout's own directory, which no other checkout has")
            tail = joined[-overlap:] if overlap else b""
            yield block

    def ensure(self) -> None:
        """Make the link name this checkout, and retire links an earlier name
        of the checkout left beside it."""

        parent = self.alias.parent
        parent.mkdir(parents=True, exist_ok=True)
        target = os.fspath(self.root)
        try:
            current = os.readlink(self.alias)
        except FileNotFoundError:
            current = None
        except OSError as error:
            raise Ineligible(f"{self.alias} is not the checked-test link: {error}") from error
        if current != target:
            temporary = parent / f".{secrets.token_hex(8)}"
            os.symlink(target, temporary)
            try:
                os.replace(temporary, self.alias)
            except BaseException:
                temporary.unlink(missing_ok=True)
                raise
        for item in parent.iterdir():
            if item.name != self.alias.name and re.fullmatch(r"r+", item.name) and item.is_symlink():
                item.unlink(missing_ok=True)


def replace_chunks(source, old: bytes, new: bytes) -> Iterator[bytes]:
    """Fixed-length relocation, including matches spanning I/O boundaries."""
    assert old and len(old) == len(new)
    pending = b""
    for block in store.component_store.chunks(source):
        pending += block
        # Keep a possible partial match, while consuming complete matches once.
        end = len(pending) - len(old) + 1
        if end <= 0:
            continue
        cursor = 0
        pieces = []
        while (found := pending.find(old, cursor)) >= 0 and found < end:
            pieces.extend((pending[cursor:found], new))
            cursor = found + len(old)
        consumed = max(cursor, end)
        pieces.append(pending[cursor:consumed])
        yield b"".join(pieces)
        pending = pending[consumed:]
    if pending:
        yield pending.replace(old, new)


#: Names, in a Cargo target, the relocatable name its units were compiled under.
TARGET_MARKER = ".seeddesk-relocatable-root"


def prepare_target(relocation: Relocation, target: Path, native: Mapping[str, object] | None = None) -> None:
    """Make Cargo compile every unit of `target` again, once, when it was
    last compiled under another name for the checkout: a unit Cargo finds
    fresh keeps the paths it was compiled with, and one that still names the
    checkout by its own name could never be taken by another checkout. The
    marker is written with the reset, so a compilation that then fails does
    not cost the next one the same reset."""

    marker = target / TARGET_MARKER
    identity = json.dumps({"schema": 2, "alias": os.fspath(relocation.alias),
                           "native": digest(native or {})}, sort_keys=True)
    try:
        if marker.read_text(encoding="utf-8") == identity:
            return
    except FileNotFoundError:
        pass
    import shutil

    for profile in ("release", "debug"):
        shutil.rmtree(target / profile / ".fingerprint", ignore_errors=True)
        build_dir = target / profile / "build"
        if build_dir.is_dir():
            for fingerprint in build_dir.glob("*/*/fingerprint"):
                shutil.rmtree(fingerprint, ignore_errors=True)
    target.mkdir(parents=True, exist_ok=True)
    temporary = marker.with_name(f".{marker.name}.{secrets.token_hex(4)}")
    temporary.write_text(identity, encoding="utf-8")  # atomic-write: exempt staged sibling; os.replace publishes it whole
    os.replace(temporary, marker)


def forget_target(target: Path) -> None:
    """`target` is compiled under the checkout's own name now, so the next
    compilation under the relocatable name resets it again."""

    (target / TARGET_MARKER).unlink(missing_ok=True)


def relocation_for(root: Path) -> Relocation | None:
    """The relocation of `root`, or None for a checkout whose name is too long
    for `RELOCATION_LENGTH` or holds a byte the placeholder could be confused
    with."""

    name = os.fsencode(root)
    suffix = len(b"/" + ALIAS_DIRECTORY.encode() + b"/")
    pad = RELOCATION_LENGTH - len(name) - suffix
    if not root.is_absolute() or not 1 <= pad <= 255 or b"@" in name or b"\n" in name or b'"' in name \
            or b"\\" in name:
        return None
    return Relocation(root, root / ALIAS_DIRECTORY / ("r" * pad))


# ---------------------------------------------------------------------------
# What a build is
# ---------------------------------------------------------------------------


@dataclass(frozen=True)
class Request:
    """One checked test build: its record and what it compiles."""

    record: str
    #: The Cargo target it compiles in, below the checkout.
    target: Path
    #: The manifests its invocations name, in order.
    manifests: tuple[Path, ...]
    #: Everything about the selection a recipe covers, checkout-relative.
    document: Mapping[str, object]


@dataclass
class Artifact:
    """One unit Cargo reported, with the paths it named, as Cargo named them."""

    package_id: str
    manifest_path: str
    kinds: tuple[str, ...]
    filenames: tuple[str, ...]
    executable: str | None
    test: bool


@dataclass
class ScriptRun:
    package_id: str
    out_dir: str


@dataclass
class Compiled:
    """What one Cargo invocation of a build reported."""

    #: The workspace root rustc resolved relative dep-info paths against, as
    #: Cargo was given it.
    workspace: str
    artifacts: list[Artifact] = field(default_factory=list)
    scripts: list[ScriptRun] = field(default_factory=list)


@dataclass
class Build:
    """A finished compilation: what each invocation reported and the record."""

    status: int
    compiled: list[Compiled]
    record: dict | None
    seconds: float = 0.0
    cpu_seconds: float = 0.0


def catalog_bytes(root: Path) -> bytes:
    """The app catalog `scripts/cargo.sh` generates into a root target, which
    root builds compile in: it names no path and no build."""

    import app_catalog

    return app_catalog._catalog_document(app_catalog.load_catalog(root), None, root=root).encode("utf-8")


def job_for_request(root: Path, request: Request, jobs):
    """Resolve one request to exactly one declared checked build, or decline reuse."""
    from test_job_rust import RustJobError, request_for_command

    matches = []
    for job in jobs:
        if not is_checked_test_build(job):
            continue
        try:
            candidate = request_for_command(root, job.command)
        except (RustJobError, OSError, ValueError):
            continue
        if candidate == request:
            matches.append(job)
    if len(matches) != 1:
        raise Ineligible("the checked build request names no unique declared job")
    return matches[0]


def request_environment(root: Path, request: Request, environments: Mapping[str, Mapping[str, object]],
                        jobs) -> dict:
    """The exact output environment SDScheduler keyed the request's declared checked build with."""

    job = job_for_request(root, request, jobs)
    if job.id not in environments:
        raise Ineligible(f"SDScheduler gave no environment of {job.id}")
    return dict(environments[job.id])


def environment_document(root: Path, request: Request, environment: Mapping[str, str] | None = None) -> dict:
    """The exact output environment: the declared host packages' installed
    versions and the identity of the compiler this checkout pins, as SDScheduler,
    which alone keys jobs, describes them. A clean run of the build job itself
    receives it (`SEEDDESK_JOB_ENVIRONMENT`); outside a job the running SDScheduler
    gives it."""

    import gate_plan
    import json
    import sdscheduler_client as sds
    from test_job_model import parse_tree_definitions

    values = os.environ if environment is None else environment
    try:
        definitions, problems = parse_tree_definitions(root)
        if definitions is None:
            raise Ineligible("the test job definitions cannot be read: " + "; ".join(problems[:3]))
        job = job_for_request(root, request, definitions.jobs)
        own, document = values.get("SEEDDESK_JOB_ID", ""), values.get("SEEDDESK_JOB_ENVIRONMENT", "")
        if own == job.id and document:
            return dict(json.loads(document))
        if sds.inside_scheduler_job(values):
            raise Ineligible(f"SDScheduler gave this run no environment of {job.id}")
        planned = gate_plan.plan_document(root, base=None, ignore_proofs=True, key_jobs=(job.id,))
        return request_environment(root, request, planned.get("named_environments") or {}, (job,))
    except (OSError, ValueError, gate_plan.PendingError) as error:
        raise Ineligible(f"the host environment cannot be determined: {error}") from error


def given_environment(root: Path, request: Request, environment: Mapping[str, str]) -> dict:
    """The environment `GIVEN_ENVIRONMENTS` names for the request's build job.
    Read only by a run that may keep nothing: an entry it finds must still
    match every input of this checkout, and a document that is not the host's
    finds none."""

    from test_job_model import parse_tree_definitions

    try:
        given = json.loads(environment.get(GIVEN_ENVIRONMENTS, "") or "{}")
        definitions, problems = parse_tree_definitions(root)
        if definitions is None:
            raise Ineligible("the test job definitions cannot be read: " + "; ".join(problems[:3]))
        job = job_for_request(root, request, definitions.jobs)
    except (OSError, ValueError) as error:
        raise Ineligible(f"the given build environments cannot be read: {error}") from error
    document = given.get(job.id) if isinstance(given, dict) else None
    if not isinstance(document, dict):
        raise Ineligible(f"this run was given no environment of {job.id}")
    return dict(document)


def recipe(root: Path, request: Request, environment: Mapping[str, object]) -> tuple[str, dict]:
    files = {}
    for name in RECIPE_FILES:
        path = root / name
        files[name] = file_digest(path) if path.is_file() else None
    document = {
        "schema": RECIPE_SCHEMA,
        "relocation": [RELOCATION_LENGTH, ALIAS_DIRECTORY, PLACEHOLDER.decode()],
        "request": dict(request.document),
        "environment": dict(environment),
        "files": files,
    }
    return digest(document), document


# ---------------------------------------------------------------------------
# What a build read
# ---------------------------------------------------------------------------


@dataclass
class Inputs:
    """What a build read, as `collect_inputs` found it."""

    items: list[tuple[str, str, str]]
    #: Every path package directory, checkout-relative.
    packages: set[str] = field(default_factory=set)
    #: Every file below the build's own target a compilation read, by the
    #: name the compiler was shown (what a build script generated, included).
    generated: set[str] = field(default_factory=set)

    @property
    def digest(self) -> str:
        return digest(sorted(set(self.items)))

    def document(self) -> list[list[str]]:
        return [list(item) for item in sorted(set(self.items))]


class Classifier:
    """Sorts the paths a build read into what an entry compares."""

    def __init__(self, relocation: Relocation, target: Path, *, began: int | None = None,
                 notices: Mapping[str, str | None] | None = None):
        self.relocation = relocation
        self.began = began
        self.alias = os.fspath(relocation.alias)
        self.target = os.fspath(relocation.cargo_path(target))
        #: The notice inventory each app the build compiles is exported to
        #: below the checkout, with the app's directory: None where two of
        #: its apps share that place (`notice_exports`).
        self.notices = {} if notices is None else notices
        self.toolchains = os.fspath(rust_toolchain.selected_rustup_home()) + "/"
        self.forbidden = [os.fspath(relocation.root)]
        real_target = os.path.realpath(target)
        if real_target != os.fspath(target):
            self.forbidden.append(real_target)
        self.items: list[tuple[str, str, str]] = []
        self.item_memory = 0
        self.generated: set[str] = set()

    def add(self, item: tuple[str, str, str]) -> None:
        self.item_memory += sum(len(value) * 4 for value in item) + 256
        if len(self.items) % 256 == 0:
            try:
                store.component_store.admit_memory(self.item_memory)
            except store.StoreError as error:
                raise Ineligible(str(error)) from error
        self.items.append(item)

    def path(self, value: str, workspace: str, *, directory: bool = False) -> None:
        if not value.startswith("/"):
            value = posixpath.join(workspace, value)
        value = posixpath.normpath(value)
        if value == self.target or value.startswith(self.target + "/"):
            if value == posixpath.join(self.target, APP_CATALOG_LEAF):
                self.add(("generated", "app-catalog", ""))
            self.generated.add(value)
            return
        if value.startswith(self.alias + "/"):
            relative = value[len(self.alias) + 1:]
            if relative == "target" or relative.startswith("target/"):
                # Generated by a build, never source another checkout holds:
                # only what an entry compares by its own generation is kept.
                app = self.notices.get(relative)
                if app is None and relative in self.notices:
                    raise Ineligible(f"the build read {relative}, where two of its apps export their notices")
                if app is None:
                    raise Ineligible(f"the build read {relative}, which a build generates below target/ "
                                     "and no entry can compare in another checkout")
                self.add(("generated", NOTICE_INPUT + app, ""))
                self.path(self.alias + "/" + NOTICE_GENERATOR, "/")
                self.path(self.alias + "/" + NOTICE_SOURCE_READER, "/")
                return
            real = self.relocation.root / relative
            if directory or real.is_dir():
                self.add(("tree", relative, tree_digest(real, began=self.began)))
            elif real.is_file():
                self.add(("file", relative, file_digest(real, began=self.began)))
            else:
                absent_since(real, self.began)
                self.add(("absent", relative, ""))
            return
        if cargo_home_source(value) or value.startswith(self.toolchains):
            return
        for forbidden in self.forbidden:
            if value == forbidden or value.startswith(forbidden + "/"):
                raise Ineligible(f"the build read {value} by this checkout's own name")
        external = Path(value)
        if external.is_file():
            self.add(("external", value, file_digest(external, began=self.began)))
        elif external.is_dir():
            self.add(("external-tree", value, tree_digest(external, began=self.began)))
        else:
            absent_since(external, self.began)
            self.add(("absent-external", value, ""))


def package_label(package_id: str) -> str:
    """A package as a person reads it: `name@version` or `name`."""

    location, _, version = package_id.rpartition("#")
    name = location.rstrip("/").rsplit("/", 1)[-1] if location else ""
    if "@" in version:
        return version
    return f"{name}@{version}" if name and version else package_id[-80:]


def check_environment(names: Iterable[str], where: str) -> None:
    for name in names:
        if name in VARYING_ENVIRONMENT:
            raise Ineligible(f"{where} depends on {name}, which differs from run to run")


def notice_exports(root: Path, manifests: Iterable[Path]) -> dict[str, str | None]:
    """Where `scripts/app_api.py` exports the notice inventory of each app
    `manifests` name, below `root`, with the app's directory below `root`;
    None where two of them share one place."""

    exports: dict[str, str | None] = {}
    for manifest in manifests:
        directory = manifest.parent
        if not ((directory / "Cargo.lock").is_file() and (directory / "seeddesk-app.toml").is_file()):
            continue  # Exported for an app with a lockfile of its own alone (`app_api.export_notices`).
        try:
            app = directory.relative_to(root).as_posix()
        except ValueError:
            continue  # An app outside the checkout is compiled under its own name, which no entry keeps.
        place = f"{app_api.NOTICE_EXPORTS}/{directory.name}/{NOTICE_INVENTORY_LEAF}"
        if place not in exports:
            exports[place] = app
        elif exports[place] != app:
            exports[place] = None
    return exports


def compiled_notices(root: Path, app: str, *, began: int | None = None) -> str:
    """The `app_notice_source.source_digest` of the notice inventory a
    build exported for the app at `root/app` and compiled in, once the
    inventory it compiled is checked to be exactly the one `root` generates.
    It was exported before the build began (`test_job_rust.export_app_notices`)
    and each Cargo invocation rewrites it only when it differs, so one written
    since the build began may not be what the build compiled."""

    import app_notice_source

    directory = root / app
    exported = root / app_api.NOTICE_EXPORTS / directory.name / NOTICE_INVENTORY_LEAF
    try:
        with open(exported, "rb") as stream:
            unchanged_since(exported, os.fstat(stream.fileno()), began)
            compiled_with = stream.read()
        expected, source = app_notice_source.app_inventory(root, directory)
    except (OSError, ValueError, KeyError, TypeError, RuntimeError) as error:
        raise Ineligible(f"the notice inventory of {app} the build read cannot be checked: {error}") from error
    if compiled_with != expected.encode("utf-8"):
        raise Ineligible(f"the notice inventory of {app} the build read is not the one this checkout generates")
    return source


def notice_source(root: Path, app: str, repositories: Mapping[str, Path] | None = None) -> str:
    """The `app_notice_source.source_digest` of the notice inventory the app
    at `app` below `root` would compile in, read without writing anything; an
    asset repository's app in the clone `repositories` names."""

    import app_notice_source

    directory = store.located(root, app, repositories)
    if directory is None or not directory.is_dir():
        raise FileNotFoundError(f"this source holds no app directory {app}")
    for required in ("Cargo.toml", "seeddesk-app.toml", "Cargo.lock"):
        if not (directory / required).is_file():
            raise FileNotFoundError(f"{app} holds no {required}")
    try:
        return app_notice_source.app_source_digest(root, directory)
    except (KeyError, TypeError, RuntimeError) as error:
        raise Ineligible(str(error)) from error


def described(kind: str, path: str) -> str:
    """An input as a person reads it."""

    if kind == "generated" and path == "app-catalog":
        return "the app catalog"
    if kind == "generated" and path.startswith(NOTICE_INPUT):
        return f"the third-party notice inventory of {path[len(NOTICE_INPUT):]}"
    return path


def collect_inputs(relocation: Relocation, request: Request, build: Build, *, began: int | None = None) -> Inputs:
    """Everything `build` read that an entry must compare."""

    classifier = Classifier(relocation, request.target, began=began,
                            notices=notice_exports(relocation.root, request.manifests))
    packages: dict[str, str] = {}
    local: set[str] = set()
    for compiled in build.compiled:
        for artifact in compiled.artifacts:
            packages[artifact.package_id] = artifact.manifest_path
            if artifact.package_id.startswith("path+"):
                local.add(artifact.package_id)
                classifier.path(artifact.manifest_path, compiled.workspace)
            label = package_label(artifact.package_id)
            found = depinfo_paths(artifact.filenames)
            if not found:
                raise Ineligible(f"no dep-info names what {label} was compiled from")
            for depinfo in found:
                with depinfo.open(encoding="utf-8") as stream:
                    for kind, fact in depinfo_facts(stream):
                        if kind == "path":
                            classifier.path(fact, compiled.workspace)
                        else:
                            name, value = fact
                            check_environment((name,), label)
                            stripped = (value or "").replace(classifier.alias, "")
                            if any(name in stripped for name in classifier.forbidden):
                                raise Ineligible(f"{label} was compiled with this checkout's own name")
        for script in compiled.scripts:
            output = _build_script_output(script.out_dir)
            changed, environment = _build_script_declarations(output)
            check_environment(environment, f"the build script of {package_label(script.package_id)}")
            if script.package_id not in local:
                continue
            manifest = packages.get(script.package_id)
            if manifest is None:
                raise Ineligible(f"the build script of {package_label(script.package_id)} belongs to no reported "
                                 "package")
            package = posixpath.dirname(manifest)
            if not changed:
                classifier.path(package, compiled.workspace, directory=True)
            for value in changed:
                classifier.path(value if value.startswith("/") else posixpath.join(package, value),
                                compiled.workspace)
    for manifest in request.manifests:
        classifier.path(os.fspath(relocation.cargo_path(manifest)), "/")
        lock = manifest.with_name("Cargo.lock")
        classifier.path(os.fspath(relocation.cargo_path(lock)), "/")
    items = []
    notices: dict[str, str] = {}
    for kind, path, value in classifier.items:
        if kind == "generated" and path.startswith(NOTICE_INPUT):
            app = path[len(NOTICE_INPUT):]
            if app not in notices:
                notices[app] = compiled_notices(relocation.root, app, began=began)
            value = notices[app]
        elif kind == "generated":
            catalog = request.target / APP_CATALOG_LEAF
            expected = catalog_bytes(relocation.root)
            try:
                compiled_with = catalog.read_bytes()
            except OSError as error:
                raise Ineligible(f"the app catalog the build read is unreadable: {error}") from error
            if compiled_with != expected:
                raise Ineligible("the app catalog the build read is not the one this checkout generates")
            value = hashlib.sha256(expected).hexdigest()
        items.append((kind, path, value))
    return Inputs(items, {posixpath.dirname(packages[package]) for package in local}, classifier.generated)


def matches(root: Path, items: Iterable[Iterable[str]], *,
            repositories: Mapping[str, Path] | None = None) -> str | None:
    """None when every input hashes here as the entry recorded it, or the
    first one that differs. Invalid evidence takes precedence over a change.
    With `repositories` an asset repository's inputs are read in the clone it
    names (`checked_test_store.located`)."""

    difference = None
    for item in items:
        if not isinstance(item, list) or len(item) != 3 or not all(isinstance(part, str) for part in item):
            return "its inputs are malformed"
        kind, path, value = item
        try:
            if kind in ("file", "tree", "absent"):
                full = store.located(root, path, repositories)
                if full is None and kind != "absent":
                    raise FileNotFoundError(f"this source holds no asset repository of that name: {path}")
            if kind == "file":
                found = file_digest(full)
            elif kind == "tree":
                found = tree_digest(full)
            elif kind == "absent":
                found = "" if full is None or not full.exists() else "present"
            elif kind == "external" and path.startswith("/"):
                found = file_digest(Path(path))
            elif kind == "external-tree" and path.startswith("/"):
                found = tree_digest(Path(path))
            elif kind == "absent-external" and path.startswith("/"):
                found = "" if not Path(path).exists() else "present"
            elif kind == "generated" and path == "app-catalog":
                found = hashlib.sha256(catalog_bytes(root)).hexdigest()
            elif kind == "generated" and path.startswith(NOTICE_INPUT):
                found = notice_source(root, path[len(NOTICE_INPUT):], repositories)
            else:
                return f"it names an input of an unknown kind ({kind})"
        except FileNotFoundError as error:
            if difference is None:
                difference = ChangedInput(f"{described(kind, path)} cannot be compared ({error})")
            continue
        except (OSError, Ineligible, store.Miss, ValueError) as error:
            return f"{described(kind, path)} cannot be compared ({error})"
        if found != value and difference is None:
            difference = ChangedInput(f"{described(kind, path)} differs")
    return difference


# ---------------------------------------------------------------------------
# What an entry holds
# ---------------------------------------------------------------------------


def _relative(root: Path, path: str) -> str:
    return Path(path).relative_to(root).as_posix()


def tokenized(value: object, root: str) -> object:
    if isinstance(value, str):
        if value == root:
            return RECORD_ROOT_TOKEN
        return value.replace(root + "/", RECORD_ROOT_TOKEN + "/")
    if isinstance(value, list):
        return [tokenized(item, root) for item in value]
    if isinstance(value, dict):
        return {key: tokenized(item, root) for key, item in value.items()}
    return value


def untokenized(value: object, root: str) -> object:
    if isinstance(value, str):
        return value.replace(RECORD_ROOT_TOKEN, root)
    if isinstance(value, list):
        return [untokenized(item, root) for item in value]
    if isinstance(value, dict):
        return {key: untokenized(item, root) for key, item in value.items()}
    return value


def outputs_of(relocation: Relocation, request: Request, build: Build,
               generated: Iterable[str] = ()) -> tuple[list[tuple[str, Path, int]], list[str]]:
    """The files a receiving checkout needs to run the recorded tests — their
    executables, the executables Cargo uplifted beside them (which
    `CARGO_BIN_EXE_*` names), the shared libraries their record's library
    paths hold and, of what path packages' build scripts left in `OUT_DIR`,
    the files the build's compilations read (`generated`, from their dep-info:
    `Inputs.generated`) — and every build script output directory, which the
    tests may write below.

    What else lies in an `OUT_DIR` is not a function of the entry's inputs:
    Cargo never empties it, so a run with other inputs may have left files
    there, and a build script may leave a file it would write unchanged
    unwritten, so no time tells its current files from such leftovers. The
    compilations' own record of what they read does: the same inputs read
    the same files. No test of this repository reads an `OUT_DIR` file at
    run time; every use of it is an `include!` of what a build script made."""

    assert build.record is not None
    root = relocation.root
    target = request.target
    wanted: dict[str, Path] = {}

    def add(path: str) -> None:
        real = Path(relocation.real(path))
        relative = _relative(root, os.fspath(real))
        if not real.is_relative_to(target):
            raise Ineligible(f"{relative} lies outside the build's own target")
        if not real.is_file():
            raise Ineligible(f"{relative} is missing")
        wanted[relative] = real

    for entry in build.record.get("executables", ()):
        add(str(entry["executable"]))
    for compiled in build.compiled:
        for artifact in compiled.artifacts:
            if artifact.executable and not artifact.test:
                add(artifact.executable)
            if any(kind in ("dylib", "cdylib") for kind in artifact.kinds):
                for filename in artifact.filenames:
                    if filename.endswith(".so"):
                        add(filename)
    for directory in build.record.get("library_paths", ()):
        real = Path(directory)
        if real.is_dir() and real.is_relative_to(target):
            for item in sorted(real.iterdir()):
                if item.is_file() and not item.is_symlink() and ".so" in item.name:
                    add(os.fspath(item))
    directories: list[str] = []
    read = {Path(relocation.real(path)) for path in generated}
    for compiled in build.compiled:
        for script in compiled.scripts:
            out = Path(relocation.real(script.out_dir))
            relative = _relative(root, os.fspath(out))
            if not out.is_relative_to(target):
                raise Ineligible(f"{relative} lies outside the build's own target")
            directories.append(relative)
            if not script.package_id.startswith("path+"):
                continue
            for path in sorted(path for path in read if path.is_relative_to(out)):
                add(os.fspath(path))
    files = [(relative, path, 0o755 if os.access(path, os.X_OK) else 0o644)
             for relative, path in sorted(wanted.items())]
    return files, sorted(set(directories))


# ---------------------------------------------------------------------------
# Reporting
# ---------------------------------------------------------------------------


@dataclass
class Report:
    """What one run did, for its log, its run directory and the store's events."""

    label: str
    admission: str
    outcome: str = ""
    reason: str = ""
    entry: str = ""
    kept: str = ""
    seconds: dict[str, float] = field(default_factory=dict)
    compile_cpu_seconds: float | None = None
    produced_seconds: float | None = None
    produced_cpu_seconds: float | None = None
    restored_bytes: int = 0
    restored_files: int = 0

    def document(self) -> dict:
        document = {"schema": 1, "label": self.label, "admission": self.admission, "outcome": self.outcome,
                    "reason": self.reason[:500], "entry": self.entry[:77], "kept": self.kept[:300],
                    "seconds": {key: round(value, 3) for key, value in self.seconds.items()},
                    "restored_bytes": self.restored_bytes, "restored_files": self.restored_files}
        for name in ("compile_cpu_seconds", "produced_seconds", "produced_cpu_seconds"):
            value = getattr(self, name)
            if value is not None:
                document[name] = round(value, 3)
        return document

    def event(self) -> dict:
        document = self.document()
        total = sum(self.seconds.values())
        return {"label": self.label, "outcome": self.outcome, "admission": self.admission,
                "seconds": round(total, 3), "phases": document["seconds"], "entry": self.entry[65:77],
                **{key: document[key] for key in ("compile_cpu_seconds", "produced_seconds",
                                                    "produced_cpu_seconds", "restored_bytes")
                   if key in document}}


def write_report(report: Report, environment: Mapping[str, str]) -> None:
    output = environment.get(OUTPUT_ENVIRONMENT)
    if not output:
        return
    try:
        path = Path(output) / REPORT_NAME
        temporary = path.with_name(f".{path.name}.{secrets.token_hex(4)}")
        temporary.write_text(json.dumps(report.document(), indent=1, sort_keys=True) + "\n",  # atomic-write: exempt staged sibling; os.replace publishes it whole
                             encoding="utf-8")
        os.replace(temporary, path)
    except OSError:
        pass


def read_report(output: Path | None) -> dict | None:
    """The report a run left beside its log, or None."""

    if output is None:
        return None
    try:
        document = json.loads((output / REPORT_NAME).read_text(encoding="utf-8"))
    except (OSError, ValueError):
        return None
    return document if isinstance(document, dict) else None


def describe_seconds(seconds: float) -> str:
    seconds = max(0, int(round(seconds)))
    if seconds < 90:
        return f"{seconds} s"
    minutes = (seconds + 30) // 60
    return f"{minutes} min" if minutes < 90 else f"{minutes // 60} h {minutes % 60:02d} min"


# ---------------------------------------------------------------------------
# One build
# ---------------------------------------------------------------------------


def _stage_file(path: Path, data, mode: int) -> Path:
    """`data` written beside `path`, to be renamed over it."""

    path.parent.mkdir(parents=True, exist_ok=True)
    temporary = path.with_name(f".{path.name}.restore-{secrets.token_hex(4)}")
    try:
        with open(temporary, "xb") as stream:  # atomic-write: exempt staged sibling; os.replace publishes it whole
            for block in store.component_store.chunks(data):
                if block == bytes(len(block)):
                    stream.seek(len(block), os.SEEK_CUR)
                else:
                    stream.write(block)
            stream.truncate()
            stream.flush()
            os.fsync(stream.fileno())
        os.chmod(temporary, mode)
    except BaseException:
        temporary.unlink(missing_ok=True)
        raise
    return temporary


def _write_file(path: Path, data: bytes, mode: int) -> None:
    os.replace(_stage_file(path, data, mode), path)


class Session:
    """One checked test build's use of the store."""

    def __init__(self, root: Path, request: Request, *, write_record: Callable[[Path, str, dict], None],
                 environment: Mapping[str, str] | None = None,
                 say: Callable[[str], None] = lambda text: print(text, flush=True)):
        self.root = root
        self.request = request
        #: Writes the record test jobs read (`test_job_rust.write_record`).
        self.write_record = write_record
        self.environment = os.environ if environment is None else environment
        self.say = say
        admission = self.environment.get(ADMISSION_ENVIRONMENT, "")
        self.restore_only = admission == RESTORE_ADMISSION
        self.report = Report(request.record, "restore" if self.restore_only else "compile")
        self.relocation = relocation_for(root)
        # Every build compiles under the relocatable name when the checkout's
        # name fits, store or not, so a target is never compiled under two
        # names in turn; only the explicit baseline compiles under its own.
        self.relocatable = self.relocation is not None and self.environment.get(REUSE_SWITCH_ENVIRONMENT) != "off"
        self.store: Path | None = None
        #: The store is shown read-only (`READ_ONLY_STORE_ENVIRONMENT`): restore, never keep.
        self.read_only = False
        self.recipe_id: str | None = None
        self.build_environment: dict | None = None
        self.unusable = ""
        if self.environment.get(REUSE_SWITCH_ENVIRONMENT) == "off":
            self.unusable = f"{REUSE_SWITCH_ENVIRONMENT}=off turns reuse off"
        elif self.relocation is None:
            self.unusable = (f"this checkout's name is longer than a relocatable build allows "
                             f"({RELOCATION_LENGTH} bytes with the link below it)")
        elif self.environment.get("SEEDDESK_APP_DEPENDENCY_CACHE"):
            self.unusable = "a diagnostic app dependency cache is configured"
        else:
            try:
                self.store = store.from_environment(self.environment)
                if self.store is None:
                    # An ad-hoc run or a dirty build may take what a clean
                    # build kept, but SDScheduler lets it keep nothing.
                    self.store = store.from_environment(self.environment, read_only=True)
                    self.read_only = self.store is not None
            except store.StoreError as error:
                self.unusable = str(error)
            if self.store is None and not self.unusable:
                self.unusable = "no checked-test store was given to this build"

    def timed(self, phase: str, started: float) -> None:
        self.report.seconds[phase] = self.report.seconds.get(phase, 0.0) + time.monotonic() - started

    def identify(self) -> None:
        started = time.monotonic()
        try:
            try:
                self.build_environment = environment_document(self.root, self.request)
            except Ineligible:
                if not self.read_only:
                    raise
                self.build_environment = given_environment(self.root, self.request, self.environment)
            self.recipe_id, _document = recipe(self.root, self.request, self.build_environment)
        except (Ineligible, OSError) as error:
            self.unusable = str(error)
        self.timed("identity", started)

    def lookup(self) -> tuple[str, dict] | None:
        """The newest kept entry whose every input matches this checkout."""

        if self.store is None or self.recipe_id is None:
            return None
        started = time.monotonic()
        try:
            differing = []
            for name in store.candidates(self.store, self.recipe_id):
                try:
                    with store.leased(self.store, name, touch=False) as entry:
                        record = entry.record
                except store.Miss as error:
                    differing.append(f"{name[65:77]}: {error}")
                    continue
                mismatch = matches(self.root, record["inputs"])
                if mismatch is None:
                    return name, record
                differing.append(mismatch)
            if differing:
                self.report.reason = (f"{len(differing)} kept for this recipe differ: "
                                      + "; ".join(differing[:3]))
            else:
                self.report.reason = "none is kept for this recipe"
            return None
        finally:
            self.timed("lookup", started)

    def restore(self, name: str) -> bool:
        assert self.store is not None and self.relocation is not None
        started = time.monotonic()
        root = os.fspath(self.root)
        target = self.request.target
        try:
            with store.leased(self.store, name, touch=not self.read_only) as entry:
                record = entry.record
                if record["label"] != self.request.record:
                    raise store.Miss("it is another build's entry")
                template = record["record"]
                document = untokenized(template, root)
                if not isinstance(document, dict) or document.get("target_directory") != os.fspath(target):
                    raise store.Miss("its record names another target")
                for directory in record["directories"]:
                    path = self.root / directory
                    if not path.is_relative_to(target):
                        raise store.Miss(f"it names {directory}, outside the build's own target")
                for output in record["outputs"]:
                    if not (self.root / output["path"]).is_relative_to(target):
                        raise store.Miss(f"it names {output['path']}, outside the build's own target")
                self.relocation.ensure()
                # Every output is read, checked and staged before any takes
                # the place of what the checkout has, so an entry that fails
                # its digests halfway changes nothing here.
                staged: list[tuple[Path, Path]] = []
                try:
                    for index, output in enumerate(record["outputs"]):
                        data = self.relocation.localize_chunks(entry.iter_output(index))
                        destination = self.root / output["path"]
                        staged.append((_stage_file(destination, data, output["mode"]), destination))
                        if len(staged) % 256 == 0:
                            store.component_store.admit_memory(len(staged) * 1024)
                        self.report.restored_bytes += output["size"]
                    for temporary, destination in staged:
                        os.replace(temporary, destination)
                    self.report.restored_files = len(staged)
                finally:
                    for temporary, _destination in staged:
                        temporary.unlink(missing_ok=True)
                for directory in record["directories"]:
                    (self.root / directory).mkdir(parents=True, exist_ok=True)
                produced = record["produced"]
        except (store.Miss, store.StoreError, OSError, Ineligible) as error:
            self.report.reason = f"its entry {name[65:77]} could not be restored: {error}"
            self.timed("restore", started)
            return False
        if self.request.document.get("kind") == "invocations" and self.request.document.get("app") is None:
            # The catalog a root test reads at run time, as the wrapper writes it.
            catalog = target / APP_CATALOG_LEAF
            expected = catalog_bytes(self.root)
            try:
                if catalog.read_bytes() != expected:
                    raise FileNotFoundError
            except FileNotFoundError:
                _write_file(catalog, expected, 0o600)
        self.write_record(self.root, self.request.record, document)
        self.timed("restore", started)
        self.report.entry = name
        self.report.outcome = "restored"
        if isinstance(produced.get("seconds"), (int, float)):
            self.report.produced_seconds = float(produced["seconds"])
        if isinstance(produced.get("cpu_seconds"), (int, float)):
            self.report.produced_cpu_seconds = float(produced["cpu_seconds"])
        return True

    def coalescing_key(self) -> str | None:
        """What names the compilation other checkouts may wait for: the
        recipe with the job's key at the gated commit, which the gate hands
        over, or else with the trees of a clean checkout and its app
        repositories. A checkout with uncommitted changes coordinates with
        nobody; what it compiles is still kept by what it read."""

        if self.recipe_id is None:
            return None
        job_key = self.environment.get(JOB_KEY_ENVIRONMENT, "")
        if re.fullmatch(r"[0-9a-f]{64}", job_key):
            return coalescing_key(self.recipe_id, job_key)
        trees = checkout_trees(self.root, self.environment)
        return None if trees is None else digest({"recipe": self.recipe_id, "trees": trees})

    def keep(self, build: Build, inputs: Inputs) -> str:
        assert self.store is not None and self.relocation is not None and build.record is not None
        files, directories = outputs_of(self.relocation, self.request, build, inputs.generated)
        name = store.entry_name(self.recipe_id or "", inputs.digest)
        relocation = self.relocation
        record = {
            "recipe": self.recipe_id, "inputs_digest": inputs.digest, "label": self.request.record,
            "inputs": inputs.document(), "directories": directories,
            "record": tokenized(build.record, os.fspath(self.root)),
            "produced": {"seconds": round(build.seconds, 3), "cpu_seconds": round(build.cpu_seconds, 3),
                         "at_unix": int(time.time())},
        }

        def contents() -> Iterator[tuple[str, object, int]]:
            for relative, path, mode in files:
                yield relative, relocation.neutral_chunks(path, relative), mode

        words = store.publish(self.store, name, record, contents())
        self.report.entry = name
        store.collect(self.store)
        return words

    def run(self, compile: Callable[[Relocation | None], Build], *, began: int | None = None) -> int:
        """Restore, wait for another checkout's compilation, or compile and keep."""

        began = time.time_ns() if began is None else began
        try:
            if self.relocatable:
                self.identify()
            found = None if self.unusable else self.lookup()
            if found is not None and self.restore(found[0]):
                return self.finish_restored()
            if self.restore_only:
                self.report.outcome = "restore-missed"
                self.report.reason = self.report.reason or self.unusable
                self.say(f"Admitted only to restore {self.request.record}, but nothing usable is kept "
                         f"({self.report.reason}); the gate admits it again to compile.")
                return RESTORE_MISSED_STATUS
            lease = None
            key = None if self.unusable or self.read_only else self.coalescing_key()
            if key is not None and self.store is not None:
                lease, restored = self.lease_or_restore(key)
                if restored:
                    return self.finish_restored()
            try:
                if self.unusable:
                    self.say(f"Compiling here, keeping nothing for other checkouts: {self.unusable}.")
                elif self.report.reason:
                    self.say(f"No build another checkout made fits these inputs ({self.report.reason}); "
                             "compiling here.")
                return self.compile_and_keep(compile, began=began)
            finally:
                if lease is not None:
                    lease.close()
        finally:
            write_report(self.report, self.environment)
            if self.report.outcome and not self.read_only:
                store.record_event(self.store, self.report.event())

    def lease_or_restore(self, key: str) -> tuple[store.ProducerLease | None, bool]:
        assert self.store is not None
        started = time.monotonic()
        announced = False
        try:
            while True:
                try:
                    lease = store.ProducerLease.try_acquire(self.store, key)
                except (OSError, store.StoreError):
                    # A store this build may only read: nothing to coordinate.
                    return None, False
                if lease is not None:
                    if not announced:
                        return lease, False
                    # The other checkout finished: take what it kept, if it fits.
                    found = self.lookup()
                    if found is not None and self.restore(found[0]):
                        lease.close()
                        return None, True
                    return lease, False
                if not announced:
                    announced = True
                    holder = store.producing(self.store, key) or "it published no acquisition record"
                    self.say(f"Another checkout is compiling the same test executables of {self.request.record}; "
                             f"waiting for it rather than compiling them beside it ({holder}).")
                # sleep: exempt the other checkout's lease ends without an event this process can wait on
                time.sleep(WAIT_POLL_SECONDS)
        finally:
            if announced:
                self.timed("wait", started)

    def compile_and_keep(self, compile: Callable[[Relocation | None], Build], *, began: int) -> int:
        started = time.monotonic()
        relocation = self.relocation if self.relocatable else None
        if relocation is not None:
            try:
                relocation.ensure()
                # Native headers are not Cargo dep-info inputs. Reset the
                # fingerprints before a native-environment cache miss compiles.
                prepare_target(relocation, self.request.target,
                               self.build_environment or {"unknown": secrets.token_hex(8)})
            except (OSError, Ineligible) as error:
                self.unusable = self.unusable or str(error)
                relocation = None
        build = compile(relocation)
        self.timed("compile", started)
        self.report.compile_cpu_seconds = build.cpu_seconds
        self.report.outcome = "compiled"
        if build.status != 0:
            self.report.reason = f"the compilation failed with status {build.status}"
            return build.status
        if self.read_only:
            self.report.kept = "not kept: this run may only read the store"
            self.say("These test executables are not kept for other checkouts: this run may only read the store "
                     "(an ad-hoc command or a build of uncommitted changes).")
            return 0
        if relocation is None or self.store is None or self.recipe_id is None:
            self.report.kept = self.unusable
            return 0
        started = time.monotonic()
        try:
            if environment_document(self.root, self.request) != self.build_environment:
                raise Ineligible("the declared host packages changed while the test build ran")
            inputs = collect_inputs(relocation, self.request, build, began=began)
            # The recipe was identified before compiling; its files must
            # also have stayed unchanged through the compilation.
            for name in RECIPE_FILES:
                path = self.root / name
                if path.is_file():
                    file_digest(path, began=began)
                else:
                    absent_since(path, began)
            words = self.keep(build, inputs)
            self.report.kept = words
            self.say(f"Kept these test executables for other checkouts: {words}.")
        except (Ineligible, store.StoreError, store.Miss, OSError) as error:
            self.report.kept = f"not kept: {error}"
            self.say(f"These test executables are not kept for other checkouts: {error}.")
        self.timed("keep", started)
        return 0

    def finish_restored(self) -> int:
        produced = self.report.produced_seconds
        took = sum(self.report.seconds.values())
        compiled = f"; that checkout compiled them in {describe_seconds(produced)}" if produced else ""
        self.say(f"Restored the {self.report.restored_files} files of {self.request.record} from a build another "
                 f"checkout made from the same inputs ({self.report.entry[65:77]}){compiled}. Restoring took "
                 f"{took:.1f} s.")
        return 0


# ---------------------------------------------------------------------------
# What a gate admits a build as
# ---------------------------------------------------------------------------


@dataclass
class Admission:
    """How a gate offers one checked test build to the Test Worker Pool."""

    restore: bool = False
    #: The entry it found, pinned against collection while the job waits and runs.
    pin: store.Pin | None = None
    #: Words naming the compilation another checkout holds the lease of.
    producing: str | None = None
    reason: str = ""
    planned_at: float = 0.0
    output_sizes: tuple[int, ...] | None = None
    record_bytes: int = 0
    output_directories: int = 0
    output_paths: tuple[str, ...] = ()

    def release(self) -> None:
        if self.pin is not None:
            self.pin.close()
            self.pin = None


CHECKED_TEST_BUILD = re.compile(r"(?:^|\s)scripts/test_job_rust\.py\s+build(?:\s|$)")


def is_checked_test_build(job) -> bool:
    """Whether `job` runs `scripts/test_job_rust.py build`."""

    return job.kind == "build" and CHECKED_TEST_BUILD.search(job.command) is not None


class Planner:
    """Looks in the store for the checked test builds one gate offers.

    `environment` maps each job to the environment document SDScheduler keyed
    it with; `say` is the gate's line writer. Looking never compiles, never takes a lease
    and never fails a gate: whatever cannot be decided offers the job as an
    ordinary compilation.
    """

    def __init__(self, root: Path, environment,
                 base_environment: Mapping[str, str] | None = None):
        self.root = root
        self.environment = environment
        base = os.environ if base_environment is None else base_environment
        self.relocation = relocation_for(root)
        try:
            self.store = store.from_environment(base)
        except store.StoreError:
            self.store = None
        self.usable = (self.store is not None and self.relocation is not None and environment is not None
                       and base.get(REUSE_SWITCH_ENVIRONMENT) != "off"
                       and not base.get("SEEDDESK_APP_DEPENDENCY_CACHE"))
        self.recipes: dict[str, str | None] = {}

    def recipe_of(self, job) -> str | None:
        if job.id not in self.recipes:
            from test_job_rust import RustJobError, request_for_command

            try:
                request = request_for_command(self.root, job.command)
                self.recipes[job.id] = None if request is None or self.environment is None else recipe(
                    self.root, request, request_environment(self.root, request, self.environment, (job,)))[0]
            except (RustJobError, Ineligible, OSError, ValueError) as error:
                del error
                self.recipes[job.id] = None
        return self.recipes[job.id]

    def update_environment(self, environment) -> None:
        self.environment = environment
        self.recipes.clear()

    def plan(self, job, job_key: str | None) -> Admission | None:
        """None when the job is no checked test build or its reuse cannot be
        decided here; otherwise how to offer it now."""

        if not self.usable or not is_checked_test_build(job):
            return None
        recipe_id = self.recipe_of(job)
        if recipe_id is None or self.store is None:
            return None
        now = time.monotonic()
        for name in store.candidates(self.store, recipe_id):
            try:
                with store.leased(self.store, name, touch=False) as entry:
                    inputs = entry.record["inputs"]
                    localized_record = untokenized(entry.record["record"], os.fspath(self.root))
                    record_bytes = sum(len(block) for block in store.component_store.json_chunks(localized_record))
                    output_sizes = tuple(output["size"] for output in entry.record["outputs"])
                    output_paths = tuple(output["path"] for output in entry.record["outputs"]) + tuple(entry.record["directories"])
                    output_directories = sum(path.count("/")+1 for path in output_paths)
            except store.Miss:
                continue
            if matches(self.root, inputs) is None:
                try:
                    return Admission(restore=True, pin=store.Pin(self.store, name), planned_at=now,
                                     output_sizes=output_sizes,output_directories=output_directories,record_bytes=record_bytes,
                                     output_paths=output_paths)
                except store.Miss:
                    continue
        if job_key is not None and re.fullmatch(r"[0-9a-f]{64}", job_key):
            producing = store.producing(self.store, coalescing_key(recipe_id, job_key))
            if producing is not None:
                return Admission(producing=producing, planned_at=now)
        return Admission(planned_at=now)


def coalescing_key(recipe_id: str, job_key: str) -> str:
    return digest({"recipe": recipe_id, "job": job_key})


def checkout_trees(root: Path, environment: Mapping[str, str]) -> list[list[str]] | None:
    """The tree of a clean checkout and of each asset repository the host
    names, or None when one has uncommitted changes or cannot say."""

    import subprocess

    from app_location import HostInputError, host_repositories

    try:
        checkouts = [("", root), *((repository.name, repository.checkout)
                                   for repository in host_repositories(environment))]
    except HostInputError:
        return None
    trees = []
    for name, checkout in checkouts:
        try:
            tree = subprocess.run(["git", "-C", os.fspath(checkout), "rev-parse", "--verify", "HEAD^{tree}"],
                                  capture_output=True, text=True, check=True).stdout.strip()
            status = subprocess.run(["git", "-C", os.fspath(checkout), "status", "--porcelain",
                                     "--untracked-files=normal"], capture_output=True, text=True, check=True).stdout
        except (OSError, subprocess.CalledProcessError):
            return None
        if status.strip():
            return None
        trees.append([name, tree])
    return trees


def admission_environment(admission: Admission | None, job_key: str | None) -> dict[str, str]:
    """What a run started under `admission` adds to its job's environment."""

    environment = {}
    if job_key is not None and re.fullmatch(r"[0-9a-f]{64}", job_key):
        environment[JOB_KEY_ENVIRONMENT] = job_key
    if admission is not None and admission.restore:
        environment[ADMISSION_ENVIRONMENT] = RESTORE_ADMISSION
    return environment


def restore_missed(report: Mapping[str, object] | None, status: int | None) -> bool:
    """Whether a run admitted only to restore ended without restoring."""

    return status == RESTORE_MISSED_STATUS and report is not None and report.get("outcome") == "restore-missed"


def restored(report: Mapping[str, object] | None) -> bool:
    return report is not None and report.get("outcome") == "restored"


def parse_command(command: str) -> list[str] | None:
    """The arguments a job command hands `test_job_rust.py build`, or None."""

    try:
        words = shlex.split(command)
    except ValueError:
        return None
    if "scripts/test_job_rust.py" not in words:
        return None
    arguments = words[words.index("scripts/test_job_rust.py") + 1:]
    arguments = arguments[:next((index for index, word in enumerate(arguments) if word in ("&&", "||", ";")),
                                len(arguments))]
    return arguments if arguments[:1] == ["build"] else None
