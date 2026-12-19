#!/usr/bin/env python3
"""Move one of SeedDesk's own apps out into an asset repository.

    asset_repository.py move-out [--check] [--root SEEDDESK] APP REPOSITORY
    asset_repository.py declare-tests [--check] [--root SEEDDESK] APP_DIRECTORY

`APP` is the identifier of an app below `apps/` in the SeedDesk checkout this
script lies in (or `--root`), and `REPOSITORY` the top of a checkout of an app
repository: in a Mutator chat, the chat's worktree in it, which the
`open_worktree` tool opens. "Moving an app out of SeedDesk" in
`docs/agents/reference/ASSET_REPOSITORIES.md` is the whole procedure; this is its mechanical part.

An app's source already moves without an edit: its manifest names SeedDesk's
crates from the app interface (`scripts/app_api.py`), its `Makefile` finds
SeedDesk through `SEEDDESK_ROOT`, and its job definitions and `tjm.json` files
take their directory from where they lie. So the move copies `apps/<id>/`
as SeedDesk's checked-out commit has it to `<id>/` at the repository's top.
Central test participation entries move into the app's own declaration files,
with app-relative paths and mappings; their central entries leave in SeedDesk's
staged removal. Shared vocabulary and probes another owner uses stay shared.
A repository without any tracked file yet — one with no commit at all
included — also gets the root files every repository holds: a `.gitignore` for
the apps' `target/` directories, `seeddesk-app-repository.toml`, a `tjm.json`
and a short `README.md`. A repository that already has them keeps them, and
the app's own checks join the entry its `tjm.json` gives
`seeddesk-app-repository.toml`, because that file decides whether they apply.

Before it changes anything, the script runs `make tree-check`'s rules over the
trees the move would leave: SeedDesk without the app composed with the
repository holding it, as a chat's gate composes them, and SeedDesk alone, as
every tool without the host input sees it. It refuses, changing nothing, when
the repository's side would break: an app whose `tjm.json` entries name a root
job outside `app_facing_jobs`, or whose manifests depend on a SeedDesk crate
outside `app_api_crates` or on a path out of the app's directory, says which
entries to change in SeedDesk first. What SeedDesk's side would still say —
a SeedDesk job that depends on one of the app's jobs, a VM case that launches
the app — and every tracked file that still names the app's directory, its
jobs or its executable are listed, because SeedDesk's own commit changes them.

Otherwise it moves the app, stages the move in both checkouts (`git add` in the
repository, `git rm` in SeedDesk, which also clears what Git ignores in the old
directory, such as `target/`, so that no tool takes it for an app), and prints
the two commits to make: the repository's, whose history of the app starts
there and whose message names the SeedDesk commit the app came from, and
SeedDesk's, which removes the app and changes what still names it. SeedDesk's
commit names no repository, because SeedDesk records nothing about any.
`--check` reports all of it and changes nothing. The host's list of app
repositories (`SEEDDESK_APP_REPOSITORIES`) plays no part: the move composes
exactly the two checkouts it is named.

Exit status: 0 when the app moved (or, with `--check`, could move), 1 when it
cannot move as things stand, 2 for a command line or checkout this cannot use.
"""

from __future__ import annotations

import argparse
from dataclasses import dataclass, field
import json
import os
from pathlib import Path
import re
import shlex
import shutil
import sys
import tomllib
from collections.abc import Iterable, Mapping

SCRIPTS = Path(__file__).resolve().parent
if str(SCRIPTS) not in sys.path:
    sys.path.insert(0, str(SCRIPTS))
import atomic_file  # noqa: E402
from app_location import (  # noqa: E402
    APP_IDENTIFIER,
    APP_MANIFEST,
    REPOSITORY_NAME,
    HOST_REPOSITORIES_ENVIRONMENT,
    REPOSITORY_SETTINGS,
    RESERVED_REPOSITORY_NAMES,
    HostRepository,
    app_directories,
    application_path,
    repository_path,
)
from test_job_coverage import InventoryError, Registry, inventory_problems, read_registry  # noqa: E402
from test_job_model import (  # noqa: E402
    MAPPING_FILE,
    CompositeTree,
    ModelError,
    Problem,
    Tree,
    WorkingTree,
    git,
    is_definitions,
    lies_under,
    read_snapshot,
    validate,
)

#: What a repository's `.gitignore` starts with: every app builds into its
#: own `target/`.
GITIGNORE = "target/\n"
SETTINGS = (
    "# How SeedDesk's policies apply to this repository's apps; SeedDesk's\n"
    "# docs/agents/reference/ASSET_REPOSITORIES.md describes both. Set one to false to take the\n"
    "# apps out of it.\n"
    "permissive_licenses = true\n"
    "dependency_policy = true\n"
)
README = (
    "# SeedDesk apps\n"
    "\n"
    "This is a SeedDesk asset repository. Every top-level directory holding a\n"
    "`seeddesk-app.toml` is one app, with its own `Cargo.lock`, job definitions and\n"
    "`tjm.json` files. Once a person adds this repository on the **Asset Repositories** page\n"
    "of SeedDesk's Settings, SeedDesk builds its apps and offers them like its own.\n"
    "\n"
    "The apps build on SeedDesk only through its app interface, and their files name\n"
    "only their own Test Jobs and the ones SeedDesk offers apps. SeedDesk's\n"
    "`docs/agents/reference/ASSET_REPOSITORIES.md` describes what a repository holds and how its work\n"
    "is gated.\n"
)
ROOT_FILES = (".gitignore", "README.md", REPOSITORY_SETTINGS, MAPPING_FILE)
#: The app's own jobs `seeddesk-app-repository.toml` decides: its license
#: checks and its advisory check (`permissive_licenses`, `dependency_policy`).
SETTINGS_JOB_PREFIXES = ("check-app-", "osv-app-")
#: The repository's name inside the composed trees, when its directory's name
#: is none a repository could be configured under.
FALLBACK_NAME = "repository"
REGULAR_MODES = {b"100644": False, b"100755": True}
#: How many lines naming the app the report lists before it counts the rest.
MAX_LISTED_MENTIONS = 80


class Refusal(Exception):

    def __init__(self, reasons: Iterable[str]):
        self.reasons = tuple(reasons)
        super().__init__("\n".join(self.reasons))


class Unusable(Exception):
    """The command line or a checkout cannot be used at all."""


@dataclass
class Plan:
    """Everything one move does, decided before it changes anything."""

    app: str
    title: str
    seeddesk: Path
    repository: Path
    commit: str
    #: Every file the repository gains or changes, by its path there, with its
    #: content and whether it is executable.
    files: dict[str, tuple[bytes, bool]] = field(default_factory=dict)
    #: Central participation files after their app-owned entries leave.
    seeddesk_files: dict[str, bytes] = field(default_factory=dict)
    created_root_files: tuple[str, ...] = ()
    #: Whether the repository's `tjm.json` gains the app's checks.
    settings_entry_changed: bool = False
    refusals: list[str] = field(default_factory=list)
    #: What SeedDesk's own checks would still say once the app is gone.
    seeddesk_problems: list[str] = field(default_factory=list)
    mentions: list[str] = field(default_factory=list)
    notes: list[str] = field(default_factory=list)




class _Without(Tree):

    def __init__(self, tree: Tree, directory: str):
        self.tree = tree
        self.label = f"{tree.label} without {directory}"
        self._files = {path: blob for path, blob in tree.files().items() if not lies_under(path, directory)}

    def files(self) -> Mapping[str, str | None]:
        return self._files

    def read_many(self, paths: Iterable[str]) -> dict[str, bytes]:
        wanted = list(dict.fromkeys(paths))
        missing = [path for path in wanted if path not in self._files]
        if missing:
            raise ModelError(f"{self.label} has no file {missing[0]!r}")
        return self.tree.read_many(wanted)


class _With(Tree):

    def __init__(self, tree: Tree, contents: Mapping[str, bytes]):
        self.tree = tree
        self.contents = dict(contents)
        self.label = f"{tree.label} with the moved app"
        self._files: dict[str, str | None] = dict(tree.files())
        self._files.update((path, None) for path in self.contents)

    def files(self) -> Mapping[str, str | None]:
        return self._files

    def read_many(self, paths: Iterable[str]) -> dict[str, bytes]:
        wanted = list(dict.fromkeys(paths))
        found = {path: self.contents[path] for path in wanted if path in self.contents}
        found.update(self.tree.read_many(path for path in wanted if path not in self.contents))
        return found


def tree_problems(root: Path, tree: Tree, registry: Registry) -> list[Problem]:
    """What `make tree-check` would say about `tree`'s jobs and mappings."""

    snapshot = read_snapshot(tree)
    problems = validate(snapshot)
    # As in `make tree-check`: until the definitions read cleanly, the
    # inventory rules would only repeat that as coverage lost.
    if not any(is_definitions(problem.path) for problem in snapshot.problems):
        problems.extend(inventory_problems(root, snapshot, registry=registry))
    return problems




def _text(data: bytes) -> str:
    return data.decode("utf-8", "replace").strip()


def toplevel(directory: Path) -> Path:
    try:
        return Path(_text(git(directory, "rev-parse", "--show-toplevel"))).resolve()
    except ModelError as error:
        raise Unusable(f"{directory} is not a Git checkout: {error}") from None


def common_directory(directory: Path) -> Path:
    return Path(_text(git(directory, "rev-parse", "--path-format=absolute", "--git-common-dir"))).resolve()


def head(directory: Path) -> str | None:
    try:
        return _text(git(directory, "rev-parse", "--verify", "--quiet", "HEAD^{commit}")) or None
    except ModelError:
        return None


def uncommitted(directory: Path, *pathspec: str) -> list[str]:

    listing = git(directory, "status", "--porcelain=v1", "-z", "--untracked-files=all", "--", *pathspec)
    return [record[3:].decode("utf-8", "surrogateescape") for record in listing.split(b"\0") if len(record) > 3]


def app_entries(root: Path, commit: str, app: str) -> dict[str, tuple[str, bool]]:
    """Every file of SeedDesk's app at `commit`, by its path inside the app's
    directory, with its blob and whether it is executable."""

    directory = application_path(app)
    listing = git(root, "ls-tree", "-r", "-z", "--full-tree", commit, "--", directory + "/")
    entries: dict[str, tuple[str, bool]] = {}
    irregular: list[str] = []
    for record in listing.split(b"\0"):
        if not record:
            continue
        meta, _, raw_path = record.partition(b"\t")
        mode, _kind, blob = meta.split()
        path = raw_path.decode("utf-8", "surrogateescape")
        inner = path[len(directory) + 1:]
        if mode not in REGULAR_MODES:
            irregular.append(path)
            continue
        entries[inner] = (blob.decode("ascii"), REGULAR_MODES[mode])
    if irregular:
        raise Refusal([
            f"{', '.join(irregular)} {'is' if len(irregular) == 1 else 'are'} not a regular file "
            "(a symbolic link or a submodule), which no asset repository may hold; replace "
            f"{'it' if len(irregular) == 1 else 'them'} with regular files in SeedDesk first"])
    return entries


def read_blobs(root: Path, blobs: Iterable[str]) -> dict[str, bytes]:
    wanted = list(dict.fromkeys(blobs))
    if not wanted:
        return {}
    output = git(root, "cat-file", "--batch", stdin=b"".join(blob.encode("ascii") + b"\n" for blob in wanted))
    contents: dict[str, bytes] = {}
    offset = 0
    for blob in wanted:
        end = output.index(b"\n", offset)
        header = output[offset:end].split()
        if len(header) != 3 or header[1] != b"blob":
            raise ModelError(f"git cat-file could not read {blob}")
        size = int(header[2])
        contents[blob] = output[end + 1:end + 1 + size]
        offset = end + 1 + size + 1
    return contents


def composition_name(repository: Path) -> str:

    name = repository.name
    if REPOSITORY_NAME.fullmatch(name) and name not in RESERVED_REPOSITORY_NAMES:
        return name
    return FALLBACK_NAME


def app_title(manifest: bytes, app: str) -> str:
    try:
        title = tomllib.loads(manifest.decode("utf-8")).get("title")
    except (UnicodeDecodeError, tomllib.TOMLDecodeError):
        return app
    return title if isinstance(title, str) and title.strip() else app


def settings_jobs(snapshot_jobs: Mapping[str, str], app: str) -> list[str]:

    source = application_path(app, "TestJobDefinitions.json")
    return [prefix + app for prefix in SETTINGS_JOB_PREFIXES if snapshot_jobs.get(prefix + app) == source]


def mapping_text(document: Mapping[str, object]) -> str:
    return json.dumps(document, indent=2) + "\n"


def participation_updates(tree: Tree, app: str, contents: Mapping[str, bytes],
                          test_jobs: Iterable[str], *, inventory_sources: bool = False
                          ) -> tuple[dict[str, bytes], dict[str, bytes]]:
    """
    Move central test ownership into the app without editing sources; shared by move planning and
    temporary repo fixtures.
    Returns (app_updates, seeddesk_updates); shared vocabulary and still-used probes stay shared.
    """
    import test_capabilities as caps
    from capability_source_check import owned_source

    updates, central = {}, {}
    test_jobs = tuple(test_jobs)
    prefix = application_path(app) + "/"
    if caps.EXCLUSIONS_FILE in tree.files():
        document = json.loads(tree.read(caps.EXCLUSIONS_FILE))
        local = json.loads(contents.get("test-exclusions.json", b'{"schema":1,"rust_ignored":[]}'))
        changed = False
        for key, entries in document.items():
            if not isinstance(entries, list):
                continue
            moved = [entry for entry in entries if isinstance(entry, dict)
                     and isinstance(entry.get("path"), str) and entry["path"].startswith(prefix)]
            if not moved:
                continue
            changed = True
            document[key] = [entry for entry in entries if entry not in moved]
            target = local.setdefault(key, [])
            existing = {(entry.get("path"), entry.get("function")) for entry in target}
            for entry in moved:
                relocated = {**entry, "path": entry["path"][len(prefix):]}
                if (relocated.get("path"), relocated.get("function")) not in existing:
                    target.append(relocated)
                    existing.add((relocated.get("path"), relocated.get("function")))
        if changed:
            updates["test-exclusions.json"] = mapping_text(local).encode()
            central[caps.EXCLUSIONS_FILE] = mapping_text(document).encode()

    if caps.POLICY_FILE in tree.files():
        document = json.loads(tree.read(caps.POLICY_FILE))
        shared_policy = caps.parse(json.dumps(document))
        packages = {tomllib.loads(data.decode()).get("package", {}).get("name")
                    for path, data in contents.items() if path.endswith("Cargo.toml") and owned_source(path)}

        def app_skip(entry):
            if entry["runner"] == "rust":
                return entry["package"] in packages
            if entry["runner"] != "python":
                return False
            suffix = entry["module"].replace(".", "/") + ".py"
            within = any(path == suffix or path.endswith("/" + suffix) for path in contents if owned_source(path))
            outside = any((path == suffix or path.endswith("/" + suffix)) and not path.startswith(prefix)
                          and owned_source(path) for path in tree.files())
            if within and outside:
                raise Refusal([f"Python skip {entry['module']} has another owner; declare it inside {prefix} before moving"])
            return within

        moved = [entry for entry in document["skips"] if app_skip(entry)]
        if moved:
            if "test-capabilities.json" in contents:
                from app_test_capabilities import app_policy
                app_policy(contents["test-capabilities.json"], shared_policy)
            local = json.loads(contents.get("test-capabilities.json", b'{"schema":1,"skips":[]}'))
            document["skips"] = [entry for entry in document["skips"] if entry not in moved]
            def selector(entry):
                return tuple((key, value) for key, value in sorted(entry.items()) if key not in ("capability", "reason"))
            existing = {selector(entry) for entry in local["skips"]}
            local["skips"].extend(entry for entry in moved if selector(entry) not in existing)
            needed = {entry["capability"] for entry in moved}
            shared = {entry["capability"] for entry in document["skips"]}
            # Other built-in owners can already use the shared default probe.
            for directory in app_directories(tree.files()).values():
                path = directory + "/test-capabilities.json"
                if path in tree.files() and not path.startswith(prefix):
                    shared.update(entry["capability"] for entry in json.loads(tree.read(path)).get("skips", ()))
            for capability in needed - shared:
                definition = document.get("probes", {}).pop(capability, None)
                if definition is not None:
                    probes = local.setdefault("probes", {})
                    if capability in probes and probes[capability] != definition:
                        raise Refusal([f"app and central probes disagree about {capability}"])
                    probes[capability] = definition
            caps.parse(json.dumps(document))
            caps.parse(json.dumps({**local, "capabilities": document["capabilities"]}))
            updates["test-capabilities.json"] = mapping_text(local).encode()
            central[caps.POLICY_FILE] = mapping_text(document).encode()

    if inventory_sources:
        local = json.loads(updates.get("test-exclusions.json", contents.get(
            "test-exclusions.json", b'{"schema":1,"rust_ignored":[]}')))
        actual = caps.rust_exclusions({path: data for path, data in contents.items()
                                       if path.endswith(".rs") and owned_source(path)})
        if actual or "test-exclusions.json" in contents or "test-exclusions.json" in updates:
            local["rust_ignored"] = actual
            updates["test-exclusions.json"] = mapping_text(local).encode()
        if "test-capabilities.json" in contents:
            updates.setdefault("test-capabilities.json", contents["test-capabilities.json"])

    if updates:
        mapping = json.loads(contents[MAPPING_FILE])
        for path in updates:
            entry = mapping.setdefault(path, {"jobs": []})
            for job in (f"check-app-{app}", *test_jobs):
                if job not in entry["jobs"]:
                    entry["jobs"].append(job)
        updates[MAPPING_FILE] = mapping_text(mapping).encode()
    return updates, central


def declare_tests(root: Path, directory: Path, *, checking: bool) -> tuple[int, list[str]]:
    """
    Generate an existing app's test inventory via the move-out transform; sources state reasons,
    never inventing exemptions.
    Validates proposed files in memory before writing and leaves them unstaged for review.
    """
    import app_test_capabilities as participation

    root = toplevel(root)
    directory = directory.resolve()
    app = directory.name
    if not APP_IDENTIFIER.fullmatch(app) or not (directory / APP_MANIFEST).is_file():
        raise Unusable(f"{directory} is not an app directory holding {APP_MANIFEST}")
    repository = toplevel(directory)
    if directory.parent != repository or common_directory(repository) == common_directory(root):
        raise Unusable("declare-tests needs a top-level app directory in an asset repository's checkout")
    tree = WorkingTree(repository)
    prefix = app + "/"
    contents = {path[len(prefix):]: data for path, data in tree.read_many(
        path for path in tree.files() if path.startswith(prefix)).items()}
    # Ignore reasons may have just been clarified in the working sources.
    contents.update(participation.directory_tree(directory).contents)
    composed = CompositeTree(WorkingTree(root), [(HostRepository(composition_name(repository), repository), tree)])
    snapshot = read_snapshot(composed)
    source = repository_path(composition_name(repository), app, "TestJobDefinitions.json")
    test_jobs = [job.id for job in snapshot.definitions.jobs
                 if job.kind == "tests" and snapshot.definitions.source(job.id) == source]
    try:
        # Existing repository apps own their declarations already; no central
        # selectors are moved or inferred for them.
        updates, _central = participation_updates(participation.AppTree({}), app, contents,
                                                  test_jobs, inventory_sources=True)
        participation._check_app_tree(root, directory, participation.AppTree({**contents, **updates}))
    except (ValueError, KeyError, TypeError) as error:
        return 1, [f"{directory}: test declarations cannot be generated: {error}"]
    updates = {path: data for path, data in updates.items() if contents.get(path) != data}
    if not checking:
        before = {path: (directory / path).read_bytes() if (directory / path).exists() else None for path in updates}
        try:
            for path, data in updates.items():
                atomic_file.write_bytes(directory / path, data)
        except OSError:
            for path, data in before.items():
                if data is None:
                    (directory / path).unlink(missing_ok=True)
                else:
                    atomic_file.write_bytes(directory / path, data)
            raise
    if not updates:
        return 0, [f"{directory}: test participation declarations are current."]
    return 0, [f"{directory}: {'would write' if checking else 'wrote'} {', '.join(sorted(updates))}.",
               "Review the declarations and their job mappings, then commit and run make check."]




def mentions(root: Path, app: str) -> list[str]:
    """Tracked SeedDesk lines outside apps/<id> naming apps/<id> or app-<id>: jobs,
    seeddesk-app-<id> executable, and runtime artifact.
    """

    words = (application_path(app), f"app-{app}")
    pattern = re.compile("(?:" + "|".join(re.escape(word) for word in words) + r")(?![A-Za-z0-9_-])")
    try:
        output = git(root, "grep", "-n", "-I", "--no-color", "-F",
                     *(argument for word in words for argument in ("-e", word)),
                     "--", ".", f":(exclude){application_path(app)}/")
    except ModelError:
        # `git grep` answers 1 when nothing matched.
        return []
    lines = []
    for line in output.decode("utf-8", "replace").splitlines():
        _path, _, rest = line.partition(":")
        _number, _, text = rest.partition(":")
        if pattern.search(text):
            lines.append(line if len(line) <= 240 else line[:237] + "...")
    return lines




def _shown(problem: Problem, name: str, app: str) -> str:
    """Rewrite repository paths for the app's own files back to apps/<id>/ because the person edits
    them in SeedDesk before the move.
    """

    text = str(problem)
    app_prefix = re.compile(re.escape(repository_path(name, app)) + r"(?![A-Za-z0-9_-])")
    text = app_prefix.sub(application_path(app), text)
    top = repository_path(name) + "/"
    if top in text:
        text = text.replace(top, "")
        text = f"{text} (in the repository)"
    return text


ENTRY = re.compile(r"(?P<mapping>\S+/" + re.escape(MAPPING_FILE) + r"|" + re.escape(MAPPING_FILE)
                   + r") entry '(?P<entry>[^']+)' names (?P<rest>.*)\Z", re.DOTALL)


def grouped(lines: Iterable[str]) -> list[str]:
    """`lines`, with the same complaint about several entries of one
    `tjm.json` said once, naming them all."""

    groups: dict[tuple[str, str], list[str]] = {}
    order: list[tuple[str, str] | str] = []
    for line in dict.fromkeys(lines):
        match = ENTRY.match(line)
        if match is None:
            order.append(line)
            continue
        key = (match["mapping"], match["rest"])
        if key not in groups:
            groups[key] = []
            order.append(key)
        groups[key].append(match["entry"])
    result: list[str] = []
    for item in order:
        if isinstance(item, str):
            result.append(item)
            continue
        mapping, rest = item
        entries = groups[item]
        if len(entries) == 1:
            result.append(f"{mapping} entry '{entries[0]}' names {rest}")
        else:
            named = ", ".join(f"'{entry}'" for entry in entries)
            result.append(f"{mapping} entries {named} name {rest}")
    return result


def plan_move(root: Path, app: str, repository: Path) -> Plan:
    if not APP_IDENTIFIER.fullmatch(app):
        raise Unusable(f"{app!r} is not an app identifier")
    root = toplevel(root)
    repository = repository.absolute()
    if not repository.is_dir():
        raise Unusable(f"{repository} is not a directory")
    if toplevel(repository) != repository.resolve():
        raise Unusable(f"{repository} is not the top of a Git checkout; name the checkout's top directory")
    repository = repository.resolve()
    if common_directory(repository) == common_directory(root):
        raise Unusable(f"{repository} is a checkout of SeedDesk itself, not of an asset repository")

    commit = head(root)
    if commit is None:
        raise Unusable(f"{root} has no commit to move the app out of")
    directory = application_path(app)
    entries = app_entries(root, commit, app)
    if APP_MANIFEST not in entries:
        raise Unusable(f"SeedDesk's commit {commit[:12]} has no app {app}: {directory}/{APP_MANIFEST} is not tracked")

    reasons: list[str] = []
    changed = uncommitted(root, directory + "/")
    if changed:
        reasons.append(
            f"{directory}/ holds uncommitted changes ({', '.join(changed[:5])}"
            f"{', ...' if len(changed) > 5 else ''}); commit or discard them first, because the app moves exactly "
            "as SeedDesk's commit has it")
    if uncommitted(repository):
        reasons.append(f"{repository} holds uncommitted changes; commit or discard them first, so that its commit "
                       "holds the move and nothing else")
    if os.path.lexists(repository / app):
        reasons.append(f"{repository / app} already exists; the repository cannot take a second app {app}")
    if reasons:
        raise Refusal(reasons)

    blobs = read_blobs(root, (blob for blob, _executable in entries.values()))
    files = {f"{app}/{inner}": (blobs[blob], executable) for inner, (blob, executable) in sorted(entries.items())}
    plan = Plan(app=app, title=app_title(files[f"{app}/{APP_MANIFEST}"][0], app), seeddesk=root,
                repository=repository, commit=commit, files=files)

    try:
        registry = read_registry(root)
    except InventoryError as error:
        registry = {}
        plan.notes.append(f"The VM cases could not be read, so none was checked for launching {app}: {error}")

    seeddesk_now = WorkingTree(root)
    seeddesk_snapshot = read_snapshot(seeddesk_now)
    jobs_by_source = {job.id: seeddesk_snapshot.definitions.source(job.id)
                      for job in seeddesk_snapshot.definitions.jobs}
    try:
        app_updates, plan.seeddesk_files = participation_updates(
            seeddesk_now, app, {path[len(app) + 1:]: data for path, (data, _) in plan.files.items()},
            (job.id for job in seeddesk_snapshot.definitions.jobs
             if job.kind == "tests" and lies_under(jobs_by_source[job.id], directory)))
    except (ValueError, KeyError, TypeError) as error:
        raise Refusal([f"test participation declarations cannot move: {error}"]) from error
    if plan.seeddesk_files and uncommitted(root, *plan.seeddesk_files):
        raise Refusal(["central participation files hold uncommitted changes; commit them before moving their entries"])
    for path, data in app_updates.items():
        target = f"{app}/{path}"
        plan.files[target] = (data, plan.files.get(target, (b"", False))[1])
    seeddesk_after = _With(_Without(seeddesk_now, directory), plan.seeddesk_files)

    repository_now = WorkingTree(repository)
    tracked = repository_now.files()
    if not tracked:
        own_jobs = settings_jobs(jobs_by_source, app)
        plan.files[".gitignore"] = (GITIGNORE.encode(), False)
        plan.files["README.md"] = (README.encode(), False)
        plan.files[REPOSITORY_SETTINGS] = (SETTINGS.encode(), False)
        plan.files[MAPPING_FILE] = (mapping_text({
            ".gitignore": {"jobs": []},
            "README.md": {"jobs": []},
            REPOSITORY_SETTINGS: {"jobs": own_jobs},
        }).encode(), False)
        plan.created_root_files = ROOT_FILES
    elif REPOSITORY_SETTINGS in tracked and MAPPING_FILE in tracked:
        try:
            document = json.loads(repository_now.read(MAPPING_FILE))
        except (ModelError, ValueError) as error:
            raise Refusal([f"the repository's {MAPPING_FILE} cannot be read: {error}"]) from None
        entry = document.get(REPOSITORY_SETTINGS) if isinstance(document, dict) else None
        if isinstance(entry, dict) and isinstance(entry.get("jobs"), list):
            missing = [job for job in settings_jobs(jobs_by_source, app) if job not in entry["jobs"]]
            if missing:
                entry["jobs"].extend(missing)
                plan.files[MAPPING_FILE] = (mapping_text(document).encode(), False)
                plan.settings_entry_changed = True

    name = composition_name(repository)
    host = HostRepository(name, repository)
    repository_after = _With(repository_now, {path: content for path, (content, _executable) in plan.files.items()})
    composed_now = tree_problems(root, CompositeTree(seeddesk_now, [(host, repository_now)]), registry)
    composed_after = tree_problems(root, CompositeTree(seeddesk_after, [(host, repository_after)]), registry)
    alone_now = tree_problems(root, seeddesk_now, registry)
    alone_after = tree_problems(root, seeddesk_after, registry)

    before = set(composed_now)
    top = repository_path(name)
    for problem in composed_after:
        if problem in before:
            continue
        if lies_under(problem.path, top):
            plan.refusals.append(_shown(problem, name, app))
        else:
            plan.seeddesk_problems.append(_shown(problem, name, app))
    before = set(alone_now)
    plan.seeddesk_problems.extend(str(problem) for problem in alone_after if problem not in before)
    plan.refusals = grouped(plan.refusals)
    plan.seeddesk_problems = grouped(plan.seeddesk_problems)
    plan.mentions = [line for line in mentions(root, app) if line.partition(":")[0] not in plan.seeddesk_files]
    return plan




def carry_out(plan: Plan) -> list[str]:
    """Move the app as planned and stage the move in both checkouts. Answers
    what the old directory still held that Git ignores, which goes with it."""

    written: list[Path] = []
    central_before: dict[Path, bytes] = {}
    try:
        for path, (content, executable) in plan.files.items():
            target = plan.repository / path
            target.parent.mkdir(parents=True, exist_ok=True)
            existed = target.exists()
            atomic_file.write_bytes(target, content)
            if not existed:
                written.append(target)
            if executable:
                target.chmod(target.stat().st_mode | 0o111)
        for path, content in plan.seeddesk_files.items():
            target = plan.seeddesk / path
            central_before[target] = target.read_bytes()
            atomic_file.write_bytes(target, content)
    except OSError:
        for target, content in central_before.items():
            atomic_file.write_bytes(target, content)
        for target in written:
            target.unlink(missing_ok=True)
        app_directory = plan.repository / plan.app
        if app_directory.is_dir():
            shutil.rmtree(app_directory, ignore_errors=True)
        raise
    # Every one of these files was tracked in SeedDesk, so a repository's
    # ignore rules must not leave one behind.
    git(plan.repository, "add", "--force", "--", *sorted(plan.files))
    if plan.seeddesk_files:
        git(plan.seeddesk, "add", "--", *sorted(plan.seeddesk_files))
    directory = application_path(plan.app)
    git(plan.seeddesk, "rm", "-r", "-q", "--", directory)
    leftover = plan.seeddesk / directory
    ignored: list[str] = []
    if leftover.is_dir() and not leftover.is_symlink():
        ignored = sorted(entry.name for entry in leftover.iterdir())
        shutil.rmtree(leftover)
    return ignored




def commits(plan: Plan) -> list[str]:
    repository_message = (
        f"The source comes from {application_path(plan.app)}/ of SeedDesk commit {plan.commit}, unchanged. "
        "Its central test participation declarations travel in app-owned files. "
        "Its history before this commit stays in SeedDesk's.")
    seeddesk_message = (
        f"{application_path(plan.app)}/ leaves SeedDesk and continues in an asset repository, "
        "together with its own jobs and test participation declarations.")
    return [
        "1. The repository's, which starts the app's history there:",
        "",
        "   " + shlex.join(["git", "-C", os.fspath(plan.repository), "commit",
                            "-m", f"Add {plan.title}, moved out of SeedDesk", "-m", repository_message]),
        "",
        "2. SeedDesk's, once it also changes everything above that still names the app"
        if plan.seeddesk_problems or plan.mentions else "2. SeedDesk's:",
        "   (stage those changes too). Its message names no repository, because SeedDesk"
        if plan.seeddesk_problems or plan.mentions else "   Its message names no repository, because SeedDesk",
        "   records nothing about any:",
        "",
        "   " + shlex.join(["git", "-C", os.fspath(plan.seeddesk), "commit",
                            "-m", f"Move {plan.title} out of SeedDesk", "-m", seeddesk_message]),
        "",
        "Then run `make check`: it gates both commits together and builds and tests the app",
        "from the repository. `docs/agents/reference/ASSET_REPOSITORIES.md`, under \"Moving an app out of",
        "SeedDesk\", says what previews and lands them.",
    ]


def report(plan: Plan, *, checking: bool, ignored: list[str]) -> list[str]:
    lines: list[str] = []
    verb = "would move" if checking else "moved"
    lines.append(f"{plan.app}: {verb} {application_path(plan.app)}/ of SeedDesk commit {plan.commit[:12]}, "
                 f"source unchanged, to {plan.repository / plan.app}/.")
    if plan.seeddesk_files:
        lines.append("Its test participation declarations move into the app's own files and leave "
                     f"SeedDesk's central files: {', '.join(sorted(plan.seeddesk_files))}.")
    if plan.created_root_files:
        lines.append(f"The repository has no tracked file yet, so it {'would gain' if checking else 'gained'} its "
                     f"root files too: {', '.join(plan.created_root_files)}.")
    if plan.settings_entry_changed:
        lines.append(f"The repository's {MAPPING_FILE} {'would name' if checking else 'names'} the app's own checks "
                     f"in its entry for {REPOSITORY_SETTINGS}.")
    if not checking:
        lines.append("Both checkouts have the move staged.")
    if ignored:
        lines.append(f"What Git ignored in {application_path(plan.app)}/ went with it: {', '.join(ignored)}.")
    lines.extend(plan.notes)
    lines.extend(seeddesk_side(plan))
    lines.append("")
    lines.append("Make two commits:" if not checking else "Moving it asks for two commits:")
    lines.append("")
    lines.extend(commits(plan))
    return lines


def seeddesk_side(plan: Plan) -> list[str]:
    lines: list[str] = []
    if plan.seeddesk_problems:
        lines.append("")
        lines.append(f"Without {plan.app}, SeedDesk's own checks would still say this; change it in SeedDesk's commit:")
        lines.extend(f"  - {problem}" for problem in plan.seeddesk_problems)
    if plan.mentions:
        lines.append("")
        lines.append(f"These lines of SeedDesk's tracked files still name {plan.app}; change or remove each one "
                     "that needs the app:")
        lines.extend(f"  {line}" for line in plan.mentions[:MAX_LISTED_MENTIONS])
        if len(plan.mentions) > MAX_LISTED_MENTIONS:
            lines.append(f"  ... and {len(plan.mentions) - MAX_LISTED_MENTIONS} more lines; "
                         f"`git grep -n -e {application_path(plan.app)} -e app-{plan.app}` lists them all.")
    return lines


def refusal_report(plan: Plan) -> list[str]:
    lines = [f"{plan.app} cannot move into {plan.repository} yet. Change this in SeedDesk's "
             f"{application_path(plan.app)}/ and commit it, then run this again:"]
    lines.extend(f"  - {reason}" for reason in plan.refusals)
    lines.extend(plan.notes)
    lines.extend(seeddesk_side(plan))
    return lines


def move_out(root: Path, app: str, repository: Path, *, checking: bool) -> tuple[int, list[str]]:
    try:
        plan = plan_move(root, app, repository)
    except Refusal as refusal:
        return 1, [f"{app} cannot move into {repository} yet:", *(f"  - {reason}" for reason in refusal.reasons)]
    if plan.refusals:
        return 1, refusal_report(plan)
    ignored = [] if checking else carry_out(plan)
    return 0, report(plan, checking=checking, ignored=ignored)


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__.split("\n\n", 1)[0])
    commands = parser.add_subparsers(dest="command", required=True)
    move = commands.add_parser("move-out", help="move one of SeedDesk's apps into an asset repository's checkout")
    move.add_argument("app", help="the app's identifier, its directory's name below apps/")
    move.add_argument("repository", type=Path, help="the top of the asset repository's checkout")
    move.add_argument("--root", type=Path, default=SCRIPTS.parent,
                      help="the SeedDesk checkout to move the app out of (default: this script's)")
    move.add_argument("--check", action="store_true", help="report what the move would do and change nothing")
    declare = commands.add_parser("declare-tests", help="generate an existing repository app's test participation inventory")
    declare.add_argument("directory", type=Path, help="the app directory holding seeddesk-app.toml")
    declare.add_argument("--root", type=Path, default=SCRIPTS.parent,
                         help="the SeedDesk checkout providing the shared policy (default: this script's)")
    declare.add_argument("--check", action="store_true", help="validate and report proposed files without writing")
    arguments = parser.parse_args(argv)
    # The move composes exactly the two checkouts it is given; a host's list
    # of repositories, which a chat's own shell is shown, has no part in it.
    os.environ.pop(HOST_REPOSITORIES_ENVIRONMENT, None)
    try:
        if arguments.command == "declare-tests":
            status, lines = declare_tests(arguments.root, arguments.directory, checking=arguments.check)
        else:
            status, lines = move_out(arguments.root, arguments.app, arguments.repository, checking=arguments.check)
    except (Unusable, ModelError, OSError) as error:
        print(f"asset_repository.py: {error}", file=sys.stderr)
        return 2
    print("\n".join(lines), file=sys.stdout if status == 0 else sys.stderr)
    return status


if __name__ == "__main__":
    raise SystemExit(main())
