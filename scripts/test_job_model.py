#!/usr/bin/env python3
"""
The Test Jobs model: reads TestJobDefinitions.json, app definitions (slotted via app_job_slots with
<prefix><app-id> names), and tjm.json as written without deriving mappings.
With host asset repositories (scripts/app_location.py), repos mount under app-repositories/<name>/,
shadow matching built-in apps, and fall back to WorkingTree when dirty.
"""

from __future__ import annotations

from collections.abc import Iterable, Mapping
from dataclasses import dataclass, field, replace
import hashlib
import json
import os
from pathlib import Path, PurePosixPath
import re
import shlex
import stat
import subprocess

from app_location import (
    APP_MANIFEST,
    APPS_DIRECTORY,
    REPOSITORIES_DIRECTORY,
    HostRepository,
    app_directories,
    application_of,
    applications_directory,
    host_repositories,
    repository_apps,
    repository_of,
)
import theme_assets
from host_requirements import REQUIREMENTS_FILE, RequirementsError, validated_profiles


DEFINITIONS_FILE = "TestJobDefinitions.json"
MAPPING_FILE = "tjm.json"
APP_DEFINITIONS = re.compile(
    "(?:" + re.escape(APPS_DIRECTORY) + "|" + re.escape(REPOSITORIES_DIRECTORY) + r"/[a-z0-9][a-z0-9._-]{0,63})"
    r"/([a-z0-9-]+)/TestJobDefinitions\.json\Z")


def is_definitions(path: str) -> bool:

    return path == DEFINITIONS_FILE or APP_DEFINITIONS.fullmatch(path) is not None


def is_configuration(path: str) -> bool:
    """Whether `path` configures Test Jobs itself: a definitions file or any
    `tjm.json`. No mapping names these; their edits reach gates through job
    keys, never by making a job pending on their own account."""

    return is_definitions(path) or PurePosixPath(path).name == MAPPING_FILE


KINDS = ("build", "check", "format", "tests", "vm")
# A job of these kinds proves nothing unless it ran at least one test or case.
EXECUTING_KINDS = frozenset({"tests", "vm"})

IDENTIFIER = re.compile(r"[a-z0-9]+(?:-[a-z0-9]+)*\Z")
MAX_IDENTIFIER_BYTES = 96
MAX_DOCUMENT_BYTES = 8 * 1024 * 1024
MAX_COMMAND_BYTES = 16 * 1024
MAX_DESCRIPTION_BYTES = 4096
MAX_JOBS = 4096
TOP_LEVEL_FIELDS = frozenset({"jobs", "groups", "hub_files"})
# Optional in the root definitions only: where each family of app jobs stands.
SLOTS_FIELD = "app_job_slots"
# In the root definitions only: the SeedDesk packages an app may depend on,
# which is the whole of what SeedDesk offers its apps to build on.
APP_API_FIELD = "app_api_crates"
# In the root definitions only: the root jobs an app's files may name besides
# the app's own, which is the whole of what SeedDesk's jobs offer an app.
APP_FACING_FIELD = "app_facing_jobs"
PACKAGE_NAME = re.compile(r"[a-z0-9][a-z0-9_-]*\Z")
# In the root definitions only: the jobs every app's `standard_jobs`
# declaration stands for, written once with placeholders (`_expand_standard`).
TEMPLATE_FIELD = "app_job_template"
ASSET_TEMPLATE_FIELD = "asset_job_template"
STANDARD_FIELD = "standard_jobs"
APP_TOP_LEVEL_FIELDS = frozenset({"jobs", "groups", STANDARD_FIELD})
SLOT_PREFIX = re.compile(r"(?:[a-z0-9]+-)+(?:app|theme)-\Z")
# A job's host needs: the neutral need ids of `config/host-requirements.json`
# whose packages enter a verdict key by upstream version, or an output key
# by exact installed version (SDScheduler's keys, `sdscheduler/src/selection.cpp`).
HOST_NEEDS_FIELD = "host_needs"
BUILT_WHEN_NEEDED_FIELD = "built_when_needed"
CHECKS_INPUTS_OF_FIELD = "checks_inputs_of"
# Measured peak scratch RAM (MiB) and optional max tmpfs size (default 4 GiB) read by SDScheduler;
# counts toward job memory only for bytes actually written.
PRIVATE_SCRATCH_FIELD = "private_scratch_mib"
PRIVATE_SCRATCH_SIZE_FIELD = "private_scratch_size_mib"
# Fallback RAM/disk peak estimates (MiB) used with a +50% margin only before local SDScheduler
# history exists; excluded from Job.identity() so updates never invalidate proofs.
ESTIMATED_RAM_FIELD = "estimated_ram_mib"
ESTIMATED_DISK_FIELD = "estimated_disk_mib"
JOB_FIELDS = frozenset({"id", "kind", "command", "description", "depends_on", "skip_hashing", HOST_NEEDS_FIELD,
                        BUILT_WHEN_NEEDED_FIELD, CHECKS_INPUTS_OF_FIELD, "memory_mib",
                        PRIVATE_SCRATCH_FIELD, PRIVATE_SCRATCH_SIZE_FIELD,
                        ESTIMATED_RAM_FIELD, ESTIMATED_DISK_FIELD})
REQUIRED_JOB_FIELDS = ("id", "kind", "command", "description")
# A need id, as `config/host-requirements.json` spells one.
NEED_ID = re.compile(r"[a-z0-9]+(?:-[a-z0-9]+)*\Z")
ENTRY_FIELDS = frozenset({"jobs", "flake"})
GROUP_PREFIX = "@"
# A `hub_files` entry ending in this names every file below that directory, so
# a shared crate becomes one hub instead of a list of its files.
HUB_DIRECTORY_SUFFIX = "/"


class ModelError(RuntimeError):
    """A tree or document could not be read at all."""


JOB_MEMORY_CEILING_BYTES = 16 * 1024 ** 3


def job_memory_ceiling(memory_mib=None):
    if memory_mib is None:
        return JOB_MEMORY_CEILING_BYTES
    if type(memory_mib) is not int or not 0 < memory_mib * 1024 ** 2 <= JOB_MEMORY_CEILING_BYTES:
        raise ValueError("memory_mib must be a positive integer no larger than the standing job memory ceiling")
    return memory_mib * 1024 ** 2


class Problem(str):
    """Validation failure string subclass tagged with the offending repository file path so reports
    can be scoped (missing/bad entry, uncovered test, or definitions file).
    """

    path: str

    def __new__(cls, path: str, text: str) -> Problem:
        problem = super().__new__(cls, text)
        problem.path = path
        return problem


def lies_under(path: str, prefix: str) -> bool:

    return not prefix or path == prefix or path.startswith(prefix + "/")




@dataclass(frozen=True)
class Job:

    id: str
    kind: str
    command: str
    description: str
    depends_on: tuple[str, ...] = ()
    skip_hashing: bool = False
    index: int = 0
    #: The host needs whose packages this job's key covers beside the
    #: `test_environment` (`HOST_NEEDS_FIELD`).
    host_needs: tuple[str, ...] = ()
    #: Build job run only when needed by a pending dependent or gate handover; its key still hashes
    #: every mapped input for runtime component store exactness while checks_inputs_of handles
    #: compile checks.
    built_when_needed: bool = False
    #: Job whose inputs this job checks (inheriting all mapped files and ways, plus direct entries
    #: such as its runner script); used for cheap compile checks of built_when_needed builds and
    #: split tests shares, never named by groups.
    checks_inputs_of: str | None = None
    #: An optional smaller, enforced whole-job ceiling, covered by the recipe key.
    memory_mib: int | None = None

    def identity(self) -> dict[str, object]:
        """The part of this job's own entry that decides its outcome.

        Everything but its prose and its host needs: a reworded description
        changes what a person reads about the job, never what it runs, so it
        must not retire a proof. The host needs reach the job's key through
        its environment, as the packages they name and their installed
        versions, and only there: in a definition key they would change the
        key of every job that depends on this one, so declaring what a build
        links would rerun every VM job that boots its output. Neither does
        `built_when_needed`, which says when the job runs, never what it
        produces, nor `checks_inputs_of`, whose files reach the key as its
        files. An absent `depends_on` and an empty one, and an absent
        `skip_hashing` and a false one, are the same job and serialize the
        same way.
        """

        entry: dict[str, object] = {"id": self.id, "kind": self.kind, "command": self.command}
        if self.depends_on:
            entry["depends_on"] = list(self.depends_on)
        if self.skip_hashing:
            entry["skip_hashing"] = True
        if self.memory_mib is not None:
            entry["memory_mib"] = self.memory_mib
        return entry


@dataclass(frozen=True)
class Definitions:

    jobs: tuple[Job, ...]
    groups: Mapping[str, tuple[str, ...]]
    hub_files: tuple[str, ...]
    host_packages: tuple[str, ...]
    # The SeedDesk packages an app's own packages may depend on outside its
    # directory (`app_api_crates`); `None` where the definitions declare none.
    app_api_crates: tuple[str, ...] | None = None
    # The root jobs an app's files may name besides the app's own
    # (`app_facing_jobs`); `None` where the definitions declare none.
    app_facing_jobs: tuple[str, ...] | None = None
    asset_theme_input_jobs: tuple[str, ...] = ()
    # The definitions file each job is declared in, for a job an app declares;
    # every other job is the root's.
    sources: Mapping[str, str] = field(default_factory=dict, compare=False)
    by_id: Mapping[str, Job] = field(init=False, repr=False, compare=False)

    def source(self, job_id: str) -> str:

        return self.sources.get(job_id, DEFINITIONS_FILE)

    def is_hub(self, path: str) -> bool:

        return any(
            path.startswith(hub) if hub.endswith(HUB_DIRECTORY_SUFFIX) else path == hub
            for hub in self.hub_files
        )

    def __post_init__(self) -> None:
        object.__setattr__(self, "by_id", {job.id: job for job in self.jobs})

    def expand(self, name: str) -> tuple[str, ...]:

        if name.startswith(GROUP_PREFIX):
            return self.groups.get(name[len(GROUP_PREFIX):], ())
        return (name,) if name in self.by_id else ()

    def dependency_closure(self, job_id: str) -> tuple[str, ...]:

        seen: set[str] = set()
        pending = list(self.by_id[job_id].depends_on)
        while pending:
            dependency = pending.pop()
            if dependency in seen or dependency not in self.by_id:
                continue
            seen.add(dependency)
            pending.extend(self.by_id[dependency].depends_on)
        return tuple(job.id for job in self.jobs if job.id in seen)


EMPTY_DEFINITIONS = Definitions(jobs=(), groups={}, hub_files=(), host_packages=())


def _valid_identifier(value: object) -> bool:
    return (
        isinstance(value, str)
        and value.isascii()
        and len(value) <= MAX_IDENTIFIER_BYTES
        and IDENTIFIER.fullmatch(value) is not None
    )


def _valid_repository_path(value: object) -> bool:
    if not isinstance(value, str) or not value or "\0" in value or value != value.strip():
        return False
    path = PurePosixPath(value)
    return (
        not path.is_absolute()
        and path.as_posix() == value
        and all(part not in ("", ".", "..") for part in path.parts)
    )


def parse_definitions(
    data: bytes, apps: Mapping[str, bytes] | None = None
) -> tuple[Definitions | None, list[Problem]]:
    """Parse root and apps/<id>/TestJobDefinitions.json best-effort without guessing, so base-tree
    pending checks can still key well-formed jobs while every problem is reported at its file.
    """

    problems: list[Problem] = []
    document = _load_document(DEFINITIONS_FILE, data, problems)
    if document is None:
        return None, problems
    optional = {SLOTS_FIELD, APP_API_FIELD, APP_FACING_FIELD, TEMPLATE_FIELD, ASSET_TEMPLATE_FIELD}
    for key in sorted(set(document) - TOP_LEVEL_FIELDS - optional):
        problems.append(Problem(DEFINITIONS_FILE, f"{DEFINITIONS_FILE} has an unknown top-level field {key!r}"))
    for key in sorted(TOP_LEVEL_FIELDS - set(document)):
        problems.append(Problem(DEFINITIONS_FILE, f"{DEFINITIONS_FILE} is missing its {key!r} field"))
    merged, sources = _merge_apps(document, apps or {}, problems)
    definitions, parse_problems = _parse_definitions(merged, sources)
    problems.extend(parse_problems)
    return definitions, problems


def with_host_requirements(
    definitions: Definitions, requirements: bytes | None
) -> tuple[Definitions, list[Problem]]:
    """Attach the union of test_environment packages across all validated
    config/host-requirements.json profiles for host-independent validation; host probing selects one
    profile and never queries this union.
    """

    declaring = [job for job in definitions.jobs if job.host_needs]
    if requirements is None:
        return definitions, [Problem(definitions.source(job.id),
                                     f"{definitions.source(job.id)} job {job.id!r} names host needs, "
                                     f"but the tree has no {REQUIREMENTS_FILE} to declare them")
                             for job in declaring]
    problems: list[Problem] = []
    try:
        profiles = validated_profiles(requirements)
    except RequirementsError as error:
        problems.append(Problem(REQUIREMENTS_FILE, str(error)))
        packages = ()
    else:
        packages = tuple(dict.fromkeys(name for parsed, _rules in profiles.values()
                                       for name in parsed.test_environment))
        # Every profile maps every need it declares, so a need one profile
        # knows is one each of them resolves (or explains why it cannot).
        needs = {package.need_id for parsed, _rules in profiles.values()
                 for package in parsed.packages if package.need_id is not None}
        for job in declaring:
            for need in job.host_needs:
                if need not in needs:
                    problems.append(Problem(
                        definitions.source(job.id),
                        f"{definitions.source(job.id)} job {job.id!r} names host need {need!r}, "
                        f"which {REQUIREMENTS_FILE} does not declare"))
    return replace(definitions, host_packages=packages), problems


def app_definition_files(root: Path) -> dict[str, Path]:
    """Every app's definitions file on disk, by its repository path: SeedDesk's
    own apps' below `root`, and those of every asset repository the host names,
    with a built-in app a repository's app takes the place of left out."""

    repositories = host_repositories()
    found: dict[str, Path] = {}
    offered: set[str] = set()
    for repository in repositories:
        themes, _problems = theme_assets.discover(repository.checkout)
        for selected in themes:
            path = selected.directory / DEFINITIONS_FILE
            if path.is_file():
                found[f"{repository.path}/{selected.id}/{DEFINITIONS_FILE}"] = path
        for app in repository_apps(repository):
            offered.add(app)
            path = repository.checkout / app / DEFINITIONS_FILE
            if path.is_file():
                found[f"{repository.path}/{app}/{DEFINITIONS_FILE}"] = path
    for path in sorted(applications_directory(root).glob(f"*/{DEFINITIONS_FILE}")):
        if path.parent.name not in offered:
            found[path.relative_to(root).as_posix()] = path
    return found


def parse_tree_definitions(root: Path) -> tuple[Definitions | None, list[Problem]]:

    definitions, problems = parse_definitions(
        (root / DEFINITIONS_FILE).read_bytes(),
        {path: file.read_bytes() for path, file in app_definition_files(root).items()},
    )
    requirements = root / REQUIREMENTS_FILE
    if definitions is not None and requirements.is_file():
        definitions, requirement_problems = with_host_requirements(definitions, requirements.read_bytes())
        problems.extend(requirement_problems)
    return definitions, problems


def definitions_document(root: Path) -> dict:

    document = json.loads((root / DEFINITIONS_FILE).read_bytes())
    apps = {path: file.read_bytes() for path, file in app_definition_files(root).items()}
    merged, _sources = _merge_apps(document, apps, [])
    return merged


def _load_document(path: str, data: bytes, problems: list[Problem]) -> dict | None:
    if len(data) > MAX_DOCUMENT_BYTES:
        problems.append(Problem(path, f"{path} is larger than {MAX_DOCUMENT_BYTES} bytes"))
        return None
    try:
        document = json.loads(data.decode("utf-8"))
    except (UnicodeDecodeError, ValueError) as error:
        problems.append(Problem(path, f"{path} is not valid JSON: {error}"))
        return None
    if not isinstance(document, dict):
        problems.append(Problem(path, f"{path} must be a JSON object"))
        return None
    return document


STANDARD_PARTS = frozenset({"uses", "formatted", "unit", "tests", "host_needs", "test_host_needs"})
STANDARD_SUFFIX = re.compile(r"(?:-[a-z0-9]+)*\Z")
# A Cargo test target, as `scripts/test_job_rust.py run --target` takes it.
STANDARD_TARGET = re.compile(r"(?:bin|lib|test|bench|example):[A-Za-z0-9_-]+\Z")
# One `cargo test` invocation of an app's unit goal: words a shell passes
# through a single-quoted argument unchanged.
STANDARD_INVOCATION = re.compile(r"[A-Za-z0-9_=:.,/+-]+(?: [A-Za-z0-9_=:.,/+-]+)*\Z")
# Template entry fields excluding host_needs (which apps declare in standard_jobs instead of
# duplicating checked builds); must stay in sync with
# crates/seeddesk-mutator-test-jobs/src/test_jobs/app_template.rs.
TEMPLATE_ENTRY_FIELDS = (JOB_FIELDS - {HOST_NEEDS_FIELD}) | {"each", "groups", "builtin_groups"}
TEMPLATE_EACH = ("app", "formatted", "tests")
# The placeholder a group name stands for several groups with; a group it
# names that the root does not define is skipped, because which shared crates
# have groups is the root's decision rather than the app's.
TEMPLATE_GROUP_PLACEHOLDER = "{uses}"


def shared_crate_tested_alone(invocation: str, uses: Iterable[str]) -> str | None:
    """Return the shared crate if invocation is `-p CRATE` for a used crate, else None (compiled by
    the app's own test build); shared crate invocations compile once per distinct dependency graph
    via scripts/test_job_rust.py build --shared.
    """

    words = invocation.split()
    if len(words) == 2 and words[0] == "-p" and words[1] in uses:
        return words[1]
    return None


def crates_left_to_shared_builds(declaration: object) -> list[str]:
    """Shared crates tested alone by standard_jobs.unit in declaration order (left to shared
    builds); returns [] for malformed declarations so expansion reports the errors.
    """

    if not isinstance(declaration, dict):
        return []
    uses, unit = declaration.get("uses", []), declaration.get("unit")
    if not isinstance(uses, list) or not isinstance(unit, list):
        return []
    tested = (shared_crate_tested_alone(invocation, uses) for invocation in unit if isinstance(invocation, str))
    return list(dict.fromkeys(crate for crate in tested if crate is not None))


def expanded_app_document(path: str, document: dict, root: dict, problems: list[Problem]) -> dict:
    """Expand an app's standard_jobs ahead of its own jobs and groups (no-op if absent); mirrors
    expanded() in crates/seeddesk-mutator-test-jobs/src/test_jobs/app_template.rs.
    """

    if STANDARD_FIELD not in document:
        return document
    match = APP_DEFINITIONS.fullmatch(path)
    app = match.group(1) if match else PurePosixPath(path).parent.name
    defined = set(root.get("groups", {})) if isinstance(root.get("groups"), dict) else set()
    jobs, groups = _expand_standard(path, app, document[STANDARD_FIELD], root.get(TEMPLATE_FIELD), defined, problems)
    result = {key: value for key, value in document.items() if key != STANDARD_FIELD}
    own_jobs = document.get("jobs", [])
    result["jobs"] = [*jobs, *own_jobs] if isinstance(own_jobs, list) else own_jobs
    own_groups = document.get("groups", {})
    if isinstance(own_groups, dict):
        merged = dict(own_groups)
        for name, members in groups.items():
            declared = merged.get(name, [])
            if isinstance(declared, list):
                merged[name] = [*members, *(member for member in declared if member not in members)]
        result["groups"] = merged
    return result


def _expand_standard(
    path: str, app: str, declaration: object, template: object, defined: set[str], problems: list[Problem]
) -> tuple[list[dict], dict[str, list[str]]]:
    """
    Expand standard_jobs from app_job_template using {app}, {directory}, {suffix}, {package},
    {target}, {unit_arguments}, {unit_commands}, and {uses} (excluding solo shared-crate
    invocations).
    Must stay in sync with crates/seeddesk-mutator-test-jobs/src/test_jobs/app_template.rs and
    shared fixture scripts/app_job_template_fixture.json.
    """

    where = f"{path} {STANDARD_FIELD!r}"
    if not isinstance(template, list) or not template:
        problems.append(Problem(path, f"{path} declares {STANDARD_FIELD!r}, but {DEFINITIONS_FILE} has no "
                                      f"{TEMPLATE_FIELD!r} to make them from"))
        return [], {}
    if not isinstance(declaration, dict):
        problems.append(Problem(path, f"{where} must be an object"))
        return [], {}
    valid = True
    for key in sorted(set(declaration) - STANDARD_PARTS):
        problems.append(Problem(path, f"{where} has an unknown part {key!r}"))
        valid = False
    uses = declaration.get("uses", [])
    host_needs = declaration.get("host_needs", [])
    if not isinstance(host_needs, list) or not all(
            isinstance(need, str) and NEED_ID.fullmatch(need) for need in host_needs
    ) or len(set(host_needs)) != len(host_needs):
        problems.append(Problem(path, f"{where} 'host_needs' must list checked-build host needs, each once"))
        valid = False
    test_host_needs = declaration.get("test_host_needs", [])
    if not isinstance(test_host_needs, list) or not all(
            isinstance(need, str) and NEED_ID.fullmatch(need) for need in test_host_needs
    ) or len(set(test_host_needs)) != len(test_host_needs):
        problems.append(Problem(path, f"{where} 'test_host_needs' must list test runtime host needs, each once"))
        valid = False
    if not isinstance(uses, list) or not all(isinstance(crate, str) and PACKAGE_NAME.fullmatch(crate)
                                             for crate in uses) or len(set(uses)) != len(uses):
        problems.append(Problem(path, f"{where} 'uses' must list Cargo package names, each once"))
        valid = False
    formatted = declaration.get("formatted")
    if not isinstance(formatted, list) or not formatted or not all(
            isinstance(entry, dict) and set(entry) == {"suffix", "package"}
            and isinstance(entry["suffix"], str) and STANDARD_SUFFIX.fullmatch(entry["suffix"])
            and isinstance(entry["package"], str) and PACKAGE_NAME.fullmatch(entry["package"])
            for entry in formatted) or len({entry["suffix"] for entry in formatted}) != len(formatted):
        problems.append(Problem(path, f"{where} 'formatted' must list, each under its own job-id 'suffix', the "
                                      "Cargo 'package' whose formatting a job checks"))
        valid = False
    unit = declaration.get("unit")
    if not isinstance(unit, list) or not unit or not all(
            isinstance(invocation, str) and STANDARD_INVOCATION.fullmatch(invocation) for invocation in unit):
        problems.append(Problem(path, f"{where} 'unit' must list the app's `cargo test` invocations, each "
                                      "plain words"))
        valid = False
    tests = declaration.get("tests")
    if not isinstance(tests, list) or not tests or not all(
            isinstance(entry, dict) and set(entry) == {"suffix", "package", "target"}
            and isinstance(entry["suffix"], str) and STANDARD_SUFFIX.fullmatch(entry["suffix"])
            and isinstance(entry["package"], str) and PACKAGE_NAME.fullmatch(entry["package"])
            and isinstance(entry["target"], str) and STANDARD_TARGET.fullmatch(entry["target"])
            for entry in tests) or len({entry["suffix"] for entry in tests}) != len(tests):
        problems.append(Problem(path, f"{where} 'tests' must list, each under its own job-id 'suffix', a test "
                                      "target's 'package' and 'target'"))
        valid = False
    if not valid:
        return [], {}
    built = [invocation for invocation in unit if shared_crate_tested_alone(invocation, uses) is None]
    if not built:
        problems.append(Problem(path, f"{where} 'unit' must hold an invocation the app's own test build compiles; "
                                      "each one names a shared crate the app uses alone, which that crate's own "
                                      "build compiles"))
        return [], {}
    values = {
        "app": app,
        "directory": directory_of(path),
        "unit_arguments": "".join(f" --invocation='{invocation}'" for invocation in built),
        "unit_commands": "; ".join(f"cargo test {invocation}" for invocation in built),
    }

    jobs: list[dict] = []
    groups: dict[str, list[str]] = {}
    for position, entry in enumerate(template):
        label = f"{DEFINITIONS_FILE} {TEMPLATE_FIELD!r} entry {position + 1}"
        if not isinstance(entry, dict) or set(entry) - TEMPLATE_ENTRY_FIELDS \
                or entry.get("each", "app") not in TEMPLATE_EACH \
                or any(not isinstance(entry.get(field, []), list) or
                       not all(isinstance(name, str) for name in entry.get(field, []))
                       for field in ("groups", "builtin_groups")):
            problems.append(Problem(DEFINITIONS_FILE, f"{label} must be a job with 'each' "
                                                      f"({', '.join(TEMPLATE_EACH)}) and a list of 'groups'"))
            continue
        each = entry.get("each", "app")
        if each == "formatted":
            instances = [{"suffix": entry["suffix"], "package": entry["package"], "target": ""} for entry in formatted]
        elif each == "tests":
            instances = [{"suffix": entry["suffix"], "package": entry["package"], "target": entry["target"]}
                         for entry in tests]
        else:
            instances = [{"suffix": "", "package": "", "target": ""}]
        for instance in instances:
            filled = {**values, **instance}

            def fill(text: object, filled=filled) -> object:
                if not isinstance(text, str):
                    return text
                for name, value in filled.items():
                    text = text.replace("{" + name + "}", value)
                return text

            job = {
                key: [fill(item) for item in value] if isinstance(value, list) else fill(value)
                for key, value in entry.items() if key in JOB_FIELDS
            }
            # Every native compilation path consumes the app's build tools
            # and headers. Test executions have their own runtime-only needs.
            if job.get("id") in {f"{family}-{app}" for family in (
                    "build-rust-app", "build-app", "check-production-app", "clippy-app")} and host_needs:
                job[HOST_NEEDS_FIELD] = list(host_needs)
            if each == "tests" and test_host_needs:
                job[HOST_NEEDS_FIELD] = list(test_host_needs)
            jobs.append(job)
            memberships = list(entry.get("groups", []))
            if repository_of(path) is None:
                memberships.extend(entry.get("builtin_groups", []))
            for name in memberships:
                optional = TEMPLATE_GROUP_PLACEHOLDER in name
                if optional:
                    names = [name.replace(TEMPLATE_GROUP_PLACEHOLDER, crate) for crate in uses]
                else:
                    names = [fill(name)]
                for group in names:
                    if optional and group not in defined:
                        continue
                    members = groups.setdefault(group, [])
                    if job["id"] not in members:
                        members.append(job["id"])
    return jobs, groups


def expanded_asset_document(path: str, document: dict, root: dict, problems: list[Problem]) -> dict:
    """Expand a repository theme's validation jobs from asset_job_template; forbids own jobs or
    groups so theme-only repositories run only SeedDesk's checker commands.
    """
    repository = repository_of(path)
    declaration = document.get(STANDARD_FIELD)
    template = root.get(ASSET_TEMPLATE_FIELD)
    own = sorted(field for field in ("jobs", "groups") if field in document)
    if own:
        problems.append(Problem(path, (
            f"{path}: a theme package declares no {' or '.join(repr(field) for field in own)} of its own; "
            "its only job is the theme check SeedDesk's asset job template defines")))
        return {"jobs": [], "groups": {}}
    if repository is None or declaration != {"kind": "theme"} or not isinstance(template, list) or not template:
        problems.append(Problem(path, f"{path}: theme standard_jobs must be {{'kind': 'theme'}} in a named repository with an asset job template"))
        return {"jobs": [], "groups": {}}
    directory = str(PurePosixPath(path).parent)
    asset = PurePosixPath(directory).name
    try:
        asset_key = theme_assets.job_id(repository[0], asset).removeprefix("check-theme-")
    except ValueError as error:
        problems.append(Problem(path, f"{path}: {error}"))
        return {"jobs": [], "groups": {}}
    values = {"asset": asset, "directory": directory,
              "repository_key": hashlib.sha256(repository[0].encode()).hexdigest()[:16],
              "asset_key": asset_key}
    jobs, groups = [], {}
    for entry in template:
        if not isinstance(entry, dict):
            problems.append(Problem(path, "the asset job template needs job objects"))
            continue
        def format_value(value):
            if isinstance(value, str):
                return value.format(**values)
            if isinstance(value, list):
                return [format_value(item) for item in value]
            return value
        try:
            job = {key: format_value(value) for key, value in entry.items() if key not in ("groups", "input_jobs")}
        except (KeyError, ValueError) as error:
            problems.append(Problem(path, f"invalid asset job template: {error}"))
            continue
        jobs.append(job)
        for group in entry.get("groups", []):
            groups.setdefault(group, []).append(job["id"])
    return {"jobs": jobs, "groups": groups}


def _merge_apps(
    root: dict, apps: Mapping[str, bytes], problems: list[Problem]
) -> tuple[dict, dict[str, str]]:
    """Merge root and app definitions: app jobs enter their family slots in id then local order, app
    groups merge into root groups, and @group in depends_on expands to the merged members.
    """

    where = DEFINITIONS_FILE
    raw_slots = root.get(SLOTS_FIELD, {})
    slots: dict[str, str] = {}
    if not isinstance(raw_slots, dict):
        problems.append(Problem(where, f"{where}: {SLOTS_FIELD!r} must map job-id prefixes to root job ids"))
        raw_slots = {}
    root_jobs = root.get("jobs", [])
    root_jobs = root_jobs if isinstance(root_jobs, list) else []
    root_ids = {job.get("id") for job in root_jobs if isinstance(job, dict)}
    for prefix, anchor in raw_slots.items():
        if not isinstance(prefix, str) or SLOT_PREFIX.fullmatch(prefix) is None:
            problems.append(Problem(where, f"{where}: app job slot {prefix!r} is not a job-id prefix ending in 'app-'"))
        elif not isinstance(anchor, str) or anchor not in root_ids:
            problems.append(Problem(where, f"{where}: app job slot {prefix!r} follows {anchor!r}, which is not a root job"))
        else:
            slots[prefix] = anchor
    raw_groups = root.get("groups", {})
    groups: dict[str, list] = (
        {name: list(members) if isinstance(members, list) else members for name, members in raw_groups.items()}
        if isinstance(raw_groups, dict) else raw_groups
    )

    sources: dict[str, str] = {}
    placed: dict[str, list[dict]] = {anchor: [] for anchor in slots.values()}
    for path in sorted(apps, key=lambda path: (repository_of(path) is not None, path)):
        match = APP_DEFINITIONS.fullmatch(path)
        if match is None:
            problems.append(Problem(path, f"{path} is not one app's definitions file"))
            continue
        app = match.group(1)
        document = _load_document(path, apps[path], problems)
        if document is None:
            continue
        for key in sorted(set(document) - APP_TOP_LEVEL_FIELDS):
            problems.append(Problem(
                path, f"{path} has a field {key!r} only {DEFINITIONS_FILE} at the top of the tree may declare"))
        theme = isinstance(document.get(STANDARD_FIELD), dict) and document[STANDARD_FIELD].get("kind") == "theme"
        if theme:
            document = expanded_asset_document(path, document, root, problems)
            try:
                app = theme_assets.job_id(repository_of(path)[0], app).removeprefix("check-theme-") if repository_of(path) else app
            except ValueError as error:
                problems.append(Problem(path, f"{path}: {error}"))
                continue
        else:
            document = expanded_app_document(path, document, root, problems)
        jobs = document.get("jobs", [])
        if not isinstance(jobs, list) or not jobs:
            problems.append(Problem(path, f"{path}: 'jobs' must be a non-empty list, or "
                                          f"{STANDARD_FIELD!r} must declare the app's jobs"))
            jobs = []
        own: set[str] = set()
        for position, job in enumerate(jobs):
            identifier = job.get("id") if isinstance(job, dict) else None
            label = f"{path} job {identifier!r}" if isinstance(identifier, str) else f"{path} job {position + 1}"
            family = next(
                (
                    prefix for prefix in slots
                    if isinstance(identifier, str)
                    and (identifier == prefix + app or identifier.startswith(prefix + app + "-"))
                ),
                None,
            )
            if family is None:
                problems.append(Problem(path, (
                    f"{label} is named outside this app's families: an app job's id is one of "
                    f"{', '.join(sorted(slots)) or 'no prefix (the root declares no app job slots)'} "
                    f"followed by {app!r}"
                )))
                continue
            if identifier in sources or identifier in root_ids:
                problems.append(Problem(path, f"{label} repeats a job id"))
                continue
            sources[identifier] = path
            own.add(identifier)
            placed[slots[family]].append(job)
        app_groups = document.get("groups", {})
        if not isinstance(app_groups, dict):
            problems.append(Problem(path, f"{path}: 'groups' must map root group names to this app's jobs"))
            app_groups = {}
        for name, members in app_groups.items():
            if not isinstance(groups, dict) or name not in groups:
                problems.append(Problem(path, f"{path} joins group {name!r}, which {DEFINITIONS_FILE} does not define"))
            elif not isinstance(members, list) or not all(member in own for member in members):
                problems.append(Problem(path, f"{path} group {name!r} must list jobs this app declares"))
            elif isinstance(groups[name], list):
                groups[name].extend(members)

    merged_jobs: list = []
    for job in root_jobs:
        merged_jobs.append(job)
        if isinstance(job, dict):
            merged_jobs.extend(placed.get(job.get("id"), ()))

    def expanded(job):
        if not isinstance(job, dict) or not isinstance(job.get("depends_on"), list):
            return job
        dependencies: list = []
        for name in job["depends_on"]:
            if isinstance(name, str) and name.startswith(GROUP_PREFIX) and isinstance(groups, dict):
                members = groups.get(name[len(GROUP_PREFIX):])
                if isinstance(members, list):
                    dependencies.extend(member for member in members if member not in dependencies)
                    continue
            dependencies.append(name)
        return {**job, "depends_on": dependencies}

    merged = {key: value for key, value in root.items() if key not in (SLOTS_FIELD, TEMPLATE_FIELD)}
    merged["jobs"] = [expanded(job) for job in merged_jobs]
    merged["groups"] = groups
    return merged, sources


def share_of(kind: object, command: object) -> tuple[str, str] | None:
    """Return (module, N) for a tests job running scripts/checkpoint_unittest.py --share MODULE:K/N;
    the first listed share is the base job that later shares must check via checks_inputs_of and
    from which the scheduler charges unrun shares.
    """
    if kind != "tests" or not isinstance(command, str):
        return None
    try:
        words = shlex.split(command)
    except ValueError:
        return None
    for flag, value in zip(words, words[1:]):
        if flag == "--share":
            module, _, part = value.partition(":")
            count = part.partition("/")[2]
            return (module, count) if module and count else None
    return None


def _parse_definitions(
    document: dict, sources: Mapping[str, str] | None = None
) -> tuple[Definitions | None, list[Problem]]:
    sources = sources or {}
    problems: list[str] = []

    where = DEFINITIONS_FILE
    raw_jobs = document.get("jobs", [])
    if not isinstance(raw_jobs, list):
        problems.append(f"{where}: 'jobs' must be a list")
        raw_jobs = []
    if len(raw_jobs) > MAX_JOBS:
        problems.append(f"{where} declares more than {MAX_JOBS} jobs")
        raw_jobs = raw_jobs[:MAX_JOBS]
    jobs: list[Job] = []
    by_identifier: dict[str, Job] = {}
    seen: set[str] = set()
    for position, raw in enumerate(raw_jobs):
        label = f"{where} job {position + 1}"
        if not isinstance(raw, dict):
            problems.append(f"{label} must be a JSON object")
            continue
        identifier = raw.get("id")
        if _valid_identifier(identifier):
            label = f"{sources.get(identifier, where)} job {identifier!r}"
        for key in sorted(set(raw) - JOB_FIELDS):
            problems.append(f"{label} has an unknown field {key!r}")
        missing = [key for key in REQUIRED_JOB_FIELDS if key not in raw]
        for key in missing:
            problems.append(f"{label} is missing its {key!r} field")
        if not _valid_identifier(identifier):
            problems.append(
                f"{label} has an invalid id: lowercase letters, digits and single "
                f"hyphens, at most {MAX_IDENTIFIER_BYTES} characters"
            )
            continue
        if identifier in seen:
            problems.append(f"{label} repeats a job id")
            continue
        kind = raw.get("kind")
        command = raw.get("command")
        description = raw.get("description")
        depends_on = raw.get("depends_on", [])
        skip_hashing = raw.get("skip_hashing", False)
        host_needs = raw.get(HOST_NEEDS_FIELD, [])
        built_when_needed = raw.get(BUILT_WHEN_NEEDED_FIELD, False)
        checks_inputs_of = raw.get(CHECKS_INPUTS_OF_FIELD)
        memory_mib = raw.get("memory_mib")
        valid = True
        if "memory_mib" in raw:
            try:
                if memory_mib is None:
                    raise ValueError("memory_mib must be a positive integer")
                job_memory_ceiling(memory_mib)
            except ValueError as error:
                problems.append(f"{label}: {error}")
                valid = False
        for field in (PRIVATE_SCRATCH_FIELD, PRIVATE_SCRATCH_SIZE_FIELD):
            value = raw.get(field)
            if field in raw and (isinstance(value, bool) or not isinstance(value, int) or value <= 0):
                problems.append(f"{label}: {field!r} must be a positive whole number of MiB")
                valid = False
        if ESTIMATED_RAM_FIELD in raw:
            value = raw.get(ESTIMATED_RAM_FIELD)
            if isinstance(value, bool) or not isinstance(value, int) or not 0 < value <= 1_048_576:
                problems.append(f"{label}: {ESTIMATED_RAM_FIELD!r} must be a positive whole number of MiB")
                valid = False
        if ESTIMATED_DISK_FIELD in raw:
            value = raw.get(ESTIMATED_DISK_FIELD)
            if isinstance(value, bool) or not isinstance(value, int) or not 0 <= value <= 1_048_576:
                problems.append(f"{label}: {ESTIMATED_DISK_FIELD!r} must be a non-negative whole number of MiB")
                valid = False
        if PRIVATE_SCRATCH_FIELD in raw and kind != "tests":
            problems.append(f"{label}: only a tests job keeps its scratch in memory ({PRIVATE_SCRATCH_FIELD!r})")
            valid = False
        if PRIVATE_SCRATCH_SIZE_FIELD in raw and PRIVATE_SCRATCH_FIELD not in raw:
            problems.append(f"{label}: {PRIVATE_SCRATCH_SIZE_FIELD!r} sizes a scratch in memory, which only "
                            f"{PRIVATE_SCRATCH_FIELD!r} gives")
            valid = False
        if kind not in KINDS:
            problems.append(f"{label} has kind {kind!r}; it must be one of {', '.join(KINDS)}")
            valid = False
        if not isinstance(command, str) or not command.strip():
            problems.append(f"{label} needs a non-empty command")
            valid = False
        elif len(command.encode("utf-8")) > MAX_COMMAND_BYTES or "\0" in command:
            problems.append(f"{label} has a command that is too long or holds a NUL byte")
            valid = False
        if not isinstance(description, str) or not description.strip():
            problems.append(f"{label} needs a non-empty description")
            valid = False
        elif len(description.encode("utf-8")) > MAX_DESCRIPTION_BYTES:
            problems.append(f"{label} has a description longer than {MAX_DESCRIPTION_BYTES} bytes")
            valid = False
        if not isinstance(skip_hashing, bool):
            problems.append(f"{label}: 'skip_hashing' must be true or false")
            valid = False
        if kind == "build" and skip_hashing is not True:
            problems.append(
                f"{label} is a build job; its outputs are local, so it must declare skip_hashing: true"
            )
        if not isinstance(host_needs, list) or not all(
                isinstance(need, str) and NEED_ID.fullmatch(need) for need in host_needs):
            problems.append(f"{label}: {HOST_NEEDS_FIELD!r} must be a list of the need ids "
                            f"{REQUIREMENTS_FILE} declares")
            valid = False
        elif len(set(host_needs)) != len(host_needs):
            problems.append(f"{label} names a host need twice")
            valid = False
        if not isinstance(built_when_needed, bool):
            problems.append(f"{label}: {BUILT_WHEN_NEEDED_FIELD!r} must be true or false")
            valid = False
        elif built_when_needed and kind != "build":
            problems.append(
                f"{label} is a {kind} job; only a build job, whose outputs are its purpose, may be "
                f"{BUILT_WHEN_NEEDED_FIELD}"
            )
        if checks_inputs_of is not None:
            target = by_identifier.get(checks_inputs_of) if isinstance(checks_inputs_of, str) else None
            if not isinstance(checks_inputs_of, str):
                problems.append(f"{label}: {CHECKS_INPUTS_OF_FIELD!r} must name a job")
                valid = False
            elif target is None:
                problems.append(
                    f"{label} checks the inputs of {checks_inputs_of!r}, which is not a job listed before it")
                valid = False
            elif not target.built_when_needed and not (kind == "tests" and target.kind == "tests"
                                                         and target.checks_inputs_of is None):
                problems.append(
                    f"{label} checks the inputs of {checks_inputs_of!r}, which is not {BUILT_WHEN_NEEDED_FIELD}; "
                    "a job that runs whenever its own inputs change is their check already, and only a share of a "
                    "split tests job may stand on another tests job's inputs")
            if skip_hashing is True or kind == "build":
                problems.append(
                    f"{label} checks the inputs of another job, so it keeps proofs: it may be neither a build "
                    "job nor skip_hashing")
            if built_when_needed is True:
                problems.append(f"{label} cannot both check another job's inputs and be {BUILT_WHEN_NEEDED_FIELD}")
        dependencies: list[str] = []
        if not isinstance(depends_on, list) or not all(isinstance(item, str) for item in depends_on):
            problems.append(f"{label}: 'depends_on' must be a list of job ids")
            valid = False
        else:
            for dependency in depends_on:
                if dependency == identifier:
                    problems.append(f"{label} depends on itself")
                elif dependency not in seen:
                    problems.append(
                        f"{label} depends on {dependency!r}, which is not a job listed before it"
                    )
                elif dependency in dependencies:
                    problems.append(f"{label} names dependency {dependency!r} twice")
                else:
                    dependencies.append(dependency)
        seen.add(identifier)
        if not valid:
            continue
        jobs.append(Job(
            id=identifier,
            kind=kind,
            command=command,
            description=description,
            depends_on=tuple(dependencies),
            skip_hashing=skip_hashing,
            index=len(jobs),
            host_needs=tuple(host_needs),
            built_when_needed=built_when_needed is True,
            checks_inputs_of=checks_inputs_of if isinstance(checks_inputs_of, str) else None,
            memory_mib=memory_mib,
        ))
        by_identifier[identifier] = jobs[-1]
    known = {job.id for job in jobs}
    checked = {job.checks_inputs_of for job in jobs if job.checks_inputs_of is not None}
    split_from: dict[tuple[str, str], str] = {}
    for job in jobs:
        share = share_of(job.kind, job.command)
        if share is None:
            continue
        first = split_from.setdefault(share, job.id)
        label, (module, count) = f"{sources.get(job.id, where)} job {job.id!r}", share
        if first != job.id and job.checks_inputs_of != first:
            problems.append(
                f"{label} runs a share of {module} in {count} and must check the inputs of {first!r}, the first job "
                f"listed that runs one, which the scheduler charges it from until it has run (it names "
                f"{job.checks_inputs_of!r})")
        elif first == job.id and job.checks_inputs_of is not None:
            problems.append(
                f"{label} is the first job listed that runs a share of {module} in {count}, so the others are split "
                f"from it and it may check the inputs of no other job (it names {job.checks_inputs_of!r})")
    for job in jobs:
        if job.built_when_needed and job.id not in checked:
            problems.append(
                f"{sources.get(job.id, where)} job {job.id!r} is {BUILT_WHEN_NEEDED_FIELD}, but no job checks its "
                f"inputs ({CHECKS_INPUTS_OF_FIELD}); a change to them would compile nothing until a VM job or a "
                "hand-over needed its outputs"
            )

    raw_groups = document.get("groups", {})
    groups: dict[str, tuple[str, ...]] = {}
    if not isinstance(raw_groups, dict):
        problems.append(f"{where}: 'groups' must be a JSON object")
        raw_groups = {}
    for name, members in raw_groups.items():
        label = f"{where} group {name!r}"
        if not _valid_identifier(name):
            problems.append(f"{label} has an invalid name")
            continue
        if not isinstance(members, list) or not all(isinstance(member, str) for member in members):
            problems.append(f"{label} must be a list of job ids")
            continue
        if len(set(members)) != len(members):
            problems.append(f"{label} names a job twice")
        unknown = [member for member in members if member not in seen]
        for member in unknown:
            problems.append(f"{label} names {member!r}, which is not a defined job")
        for member in members:
            if member in by_identifier and by_identifier[member].checks_inputs_of is not None:
                problems.append(
                    f"{label} names {member!r}, which checks the inputs of "
                    f"{by_identifier[member].checks_inputs_of!r} and so is named wherever that job is")
        groups[name] = tuple(dict.fromkeys(member for member in members if member in known))

    raw_hubs = document.get("hub_files", [])
    hub_files: list[str] = []
    if not isinstance(raw_hubs, list):
        problems.append(f"{where}: 'hub_files' must be a list of repository paths")
        raw_hubs = []
    for path in raw_hubs:
        named = path[:-len(HUB_DIRECTORY_SUFFIX)] if isinstance(path, str) and path.endswith(HUB_DIRECTORY_SUFFIX) \
            else path
        if not _valid_repository_path(named):
            problems.append(f"{where} lists hub file {path!r}, which is not a repository-relative path")
        elif is_configuration(path):
            problems.append(f"{where} lists {path!r} as a hub file; it may never be named by a mapping")
        elif path in hub_files:
            problems.append(f"{where} lists hub file {path!r} twice")
        else:
            hub_files.append(path)

    app_api_crates: list[str] | None = None
    if APP_API_FIELD in document:
        raw_crates = document[APP_API_FIELD]
        app_api_crates = []
        if not isinstance(raw_crates, list):
            problems.append(f"{where}: {APP_API_FIELD!r} must be a list of Cargo package names")
            raw_crates = []
        for crate in raw_crates:
            if not isinstance(crate, str) or PACKAGE_NAME.fullmatch(crate) is None:
                problems.append(f"{where} lists app API crate {crate!r}, which is not a Cargo package name")
            elif crate in app_api_crates:
                problems.append(f"{where} lists app API crate {crate!r} twice")
            else:
                app_api_crates.append(crate)

    app_facing_jobs: list[str] | None = None
    if APP_FACING_FIELD in document:
        raw_facing = document[APP_FACING_FIELD]
        app_facing_jobs = []
        if not isinstance(raw_facing, list):
            problems.append(f"{where}: {APP_FACING_FIELD!r} must be a list of root job ids")
            raw_facing = []
        for identifier in raw_facing:
            if not isinstance(identifier, str) or identifier not in seen:
                problems.append(f"{where} lists app-facing job {identifier!r}, which is not a defined job")
            elif identifier in sources:
                problems.append(f"{where} lists app-facing job {identifier!r}, which "
                                f"{sources[identifier]} declares; an app names its own jobs anyway")
            elif identifier in app_facing_jobs:
                problems.append(f"{where} lists app-facing job {identifier!r} twice")
            else:
                app_facing_jobs.append(identifier)

    theme_inputs = []
    asset_template = document.get(ASSET_TEMPLATE_FIELD, [])
    if not isinstance(asset_template, list):
        problems.append(f"{where}: {ASSET_TEMPLATE_FIELD!r} must list standard asset jobs")
        asset_template = []
    for template in asset_template:
        inputs = template.get("input_jobs", []) if isinstance(template, dict) else []
        if not isinstance(inputs, list) or not all(isinstance(name, str) for name in inputs):
            problems.append(f"{where}: asset input_jobs must list explicit jobs or groups")
            continue
        for name in inputs:
            if name.startswith("@"):
                if name[1:] not in groups:
                    problems.append(f"{where}: asset input group {name!r} is not defined")
                    continue
                # Existing test groups also carry their build prerequisites.
                # Theme data belongs to the test proof, not to payload builds.
                members = (member for member in groups[name[1:]]
                           if member in by_identifier and by_identifier[member].kind == "tests")
            else:
                members = (name,)
            for member in members:
                if member not in by_identifier or by_identifier[member].kind != "tests":
                    problems.append(f"{where}: asset input job {member!r} must be an existing tests job")
                elif member not in theme_inputs:
                    theme_inputs.append(member)

    return Definitions(
        jobs=tuple(jobs),
        groups=groups,
        hub_files=tuple(hub_files),
        host_packages=(),
        app_api_crates=None if app_api_crates is None else tuple(app_api_crates),
        app_facing_jobs=None if app_facing_jobs is None else tuple(app_facing_jobs),
        sources={job.id: sources[job.id] for job in jobs if job.id in sources},
        asset_theme_input_jobs=tuple(theme_inputs),
    ), [_located(problem, sources) for problem in problems]


def _located(problem: str, sources: Mapping[str, str]) -> Problem:

    for path in sorted(set(sources.values())):
        if problem.startswith(path + " "):
            return Problem(path, problem)
    return Problem(DEFINITIONS_FILE, problem)




def git(root: Path, *arguments: str, stdin: bytes | None = None) -> bytes:
    environment = os.environ.copy()
    # Reading a tree never takes Git's optional index lock, so a pending
    # computation beside a running gate can never make that gate's Git wait.
    environment["GIT_OPTIONAL_LOCKS"] = "0"
    completed = subprocess.run(
        ["git", "-C", os.fspath(root), *arguments],
        input=stdin,
        capture_output=True,
        env=environment,
        check=False,
    )
    if completed.returncode != 0:
        detail = completed.stderr.decode("utf-8", "replace").strip()
        raise ModelError(f"git {' '.join(arguments[:2])} failed: {detail[-2000:]}")
    return completed.stdout


class Tree:

    label = "tree"

    def files(self) -> Mapping[str, str | None]:
        raise NotImplementedError

    def input_identities(self) -> Mapping[str, tuple[str, str] | None]:
        """Committed (Git mode, blob id), or no identity for working inputs."""
        return {path: None for path in self.files()}

    def read_many(self, paths: Iterable[str]) -> dict[str, bytes]:
        raise NotImplementedError

    def read(self, path: str) -> bytes:
        return self.read_many((path,))[path]


class CommitTree(Tree):

    def __init__(self, root: Path, commit: str):
        self.root = root
        self.commit = commit
        self.label = f"commit {commit[:12]}"
        listing = git(root, "ls-tree", "-r", "-z", "--full-tree", commit)
        files: dict[str, str] = {}
        identities: dict[str, tuple[str, str]] = {}
        for record in listing.split(b"\0"):
            if not record:
                continue
            meta, _, raw_path = record.partition(b"\t")
            fields = meta.split()
            if len(fields) != 3:
                raise ModelError(f"git ls-tree printed an unreadable record for {commit}")
            mode, _type, oid = fields
            path = raw_path.decode("utf-8", "surrogateescape")
            files[path] = oid.decode("ascii")
            identities[path] = (mode.decode("ascii"), files[path])
        self._files = files
        self._identities = identities

    def input_identities(self) -> Mapping[str, tuple[str, str]]:
        return self._identities

    def files(self) -> Mapping[str, str]:
        return self._files

    def read_many(self, paths: Iterable[str]) -> dict[str, bytes]:
        wanted = [path for path in dict.fromkeys(paths)]
        if not wanted:
            return {}
        missing = [path for path in wanted if path not in self._files]
        if missing:
            raise ModelError(f"{self.label} has no file {missing[0]!r}")
        request = b"".join(self._files[path].encode("ascii") + b"\n" for path in wanted)
        output = git(self.root, "cat-file", "--batch", stdin=request)
        contents: dict[str, bytes] = {}
        offset = 0
        for path in wanted:
            end = output.index(b"\n", offset)
            header = output[offset:end].split()
            if len(header) != 3 or header[1] != b"blob":
                raise ModelError(f"git cat-file could not read {path!r} from {self.label}")
            size = int(header[2])
            start = end + 1
            contents[path] = output[start:start + size]
            offset = start + size + 1
        return contents


class WorkingTree(Tree):
    """Tracked and unignored working-tree files; hash_inputs produces Git-compatible identities for
    diagnostic comparisons only, as acceptance never attests working-tree content.
    """

    label = "working tree"

    def __init__(self, root: Path, *, hash_inputs: bool = False):
        self.root = root
        self.hash_inputs = hash_inputs
        listing = git(root, "ls-files", "-z", "--cached", "--others", "--exclude-standard")
        files: dict[str, None] = {}
        for raw in listing.split(b"\0"):
            if not raw:
                continue
            path = raw.decode("utf-8", "surrogateescape")
            try:
                metadata = (root / path).lstat()
            except FileNotFoundError:
                # Deleted in the working tree: it leaves with its entry.
                continue
            if stat.S_ISDIR(metadata.st_mode):
                # A nested repository or submodule checkout, not one file.
                continue
            files[path] = None
        self._files = files

    def files(self) -> Mapping[str, None]:
        return self._files

    def input_identities(self) -> Mapping[str, tuple[str, str] | None]:
        if not self.hash_inputs:
            return super().input_identities()
        algorithm = git(self.root, "rev-parse", "--show-object-format").decode().strip()
        if algorithm not in ("sha1", "sha256"):
            raise ModelError(f"unsupported Git object format {algorithm!r}")
        identities = {}
        for path in self.files():
            source = self.root / path
            try:
                metadata = source.lstat()
                if stat.S_ISLNK(metadata.st_mode):
                    content = os.fsencode(os.readlink(source))
                    digest = hashlib.new(algorithm, f"blob {len(content)}\0".encode() + content)
                    mode = "120000"
                elif stat.S_ISREG(metadata.st_mode):
                    with source.open("rb") as stream:
                        digest = hashlib.new(algorithm, f"blob {os.fstat(stream.fileno()).st_size}\0".encode())
                        while chunk := stream.read(1024 * 1024):
                            digest.update(chunk)
                    mode = "100755" if metadata.st_mode & 0o111 else "100644"
                else:
                    raise ModelError(f"cannot hash diagnostic input {path}: not a regular file or symlink")
            except OSError as error:
                raise ModelError(f"cannot hash diagnostic input {path}: {error}") from error
            identities[path] = (mode, digest.hexdigest())
        return identities

    def read_many(self, paths: Iterable[str]) -> dict[str, bytes]:
        contents: dict[str, bytes] = {}
        for path in dict.fromkeys(paths):
            if path not in self._files:
                raise ModelError(f"the working tree has no file {path!r}")
            try:
                with (self.root / path).open("rb") as stream:
                    contents[path] = stream.read(MAX_DOCUMENT_BYTES + 1)
            except OSError as error:
                raise ModelError(f"cannot read {path}: {error}") from error
        return contents


class EmptyTree(Tree):

    label = "no commit"

    def files(self) -> Mapping[str, None]:
        return {}

    def read_many(self, paths: Iterable[str]) -> dict[str, bytes]:
        for path in paths:
            raise ModelError(f"an empty tree has no file {path!r}")
        return {}


class CompositeTree(Tree):
    """Compose SeedDesk with asset repositories mounted under app-repositories/<name>/; repository
    apps shadow matching built-in apps, duplicate apps across later repositories are omitted and
    reported, and SeedDesk files under app-repositories/ are excluded.
    """

    def __init__(self, seeddesk: Tree, parts: Iterable[tuple[HostRepository, Tree]],
                 *, dirty: Iterable[str] = ()):
        self.seeddesk = seeddesk
        self.parts: dict[str, tuple[HostRepository, Tree]] = {}
        self.dirty = frozenset(dirty)
        self.problems: list[Problem] = []
        files: dict[str, str | None] = {}
        offered: dict[str, str] = {}
        for repository, tree in parts:
            self.parts[repository.name] = (repository, tree)
            own = tree.files()
            apps = sorted({path.split("/", 1)[0] for path in own if path.count("/") == 1
                           and path.endswith("/" + APP_MANIFEST) and not path.startswith(".")})
            left_out: set[str] = set()
            for app in apps:
                if app in offered:
                    left_out.add(app)
                    self.problems.append(Problem(
                        f"{repository.path}/{app}/{APP_MANIFEST}",
                        f"repositories {offered[app]} and {repository.name} both offer the app {app}; an app's "
                        "identifier names one app, so the second one is left out until one of them is removed"))
                else:
                    offered[app] = repository.name
            for path, blob in own.items():
                if path.split("/", 1)[0] in left_out and "/" in path:
                    continue
                files[f"{repository.path}/{path}"] = blob
        seeddesk_files = seeddesk.files()
        self.shadowed = frozenset(app for app in offered if f"{APPS_DIRECTORY}/{app}/{APP_MANIFEST}" in seeddesk_files)
        for path, blob in seeddesk_files.items():
            if repository_of(path) is not None:
                # `validate` reports it: SeedDesk keeps nothing there.
                continue
            if path.startswith(APPS_DIRECTORY + "/") and application_of(path) in self.shadowed:
                continue
            files[path] = blob
        self._files = files
        names = ", ".join(sorted(self.parts))
        self.label = f"{seeddesk.label} with asset repositories {names}" if names else seeddesk.label

    def files(self) -> Mapping[str, str | None]:
        return self._files

    def input_identities(self) -> Mapping[str, tuple[str, str] | None]:
        identities = {}
        owners = {id(tree): tree.input_identities() for tree in
                  (self.seeddesk, *(tree for _repository, tree in self.parts.values()))}
        for path in self._files:
            tree, own_path = self.owner(path)
            identities[path] = owners[id(tree)].get(own_path)
        return identities

    def owner(self, path: str) -> tuple[Tree, str]:

        found = repository_of(path)
        if found is None:
            return self.seeddesk, path
        name, rest = found
        if name not in self.parts:
            raise ModelError(f"{self.label} has no file {path!r}")
        return self.parts[name][1], rest

    def read_many(self, paths: Iterable[str]) -> dict[str, bytes]:
        wanted = list(dict.fromkeys(paths))
        missing = [path for path in wanted if path not in self._files]
        if missing:
            raise ModelError(f"{self.label} has no file {missing[0]!r}")
        by_tree: dict[int, tuple[Tree, list[tuple[str, str]]]] = {}
        for path in wanted:
            tree, inner = self.owner(path)
            by_tree.setdefault(id(tree), (tree, []))[1].append((path, inner))
        contents: dict[str, bytes] = {}
        for tree, pairs in by_tree.values():
            read = tree.read_many(inner for _path, inner in pairs)
            contents.update((path, read[inner]) for path, inner in pairs)
        return contents

    def repository_of_path(self, path: str) -> HostRepository | None:
        found = repository_of(path)
        return None if found is None or found[0] not in self.parts else self.parts[found[0]][0]


def repository_is_clean(checkout: Path) -> bool:

    return not git(checkout, "status", "--porcelain", "--untracked-files=normal").strip()


def repository_head(checkout: Path) -> str | None:

    try:
        return git(checkout, "rev-parse", "--verify", "--quiet", "HEAD^{commit}").decode("ascii").strip() or None
    except ModelError:
        return None


def with_repositories(
    root: Path, tree: Tree, *, side: str = "head", repositories: tuple[HostRepository, ...] | None = None,
    trees: Mapping[str, str] | None = None,
) -> Tree:
    """Compose SeedDesk's tree with host asset repositories for side ("head" uses WorkingTree if
    dirty so no commit key/proof stands; "base" omits repos without a base commit; "working" checks
    working trees; trees overrides head commits, e.g. for trial merges).
    """

    if side not in ("head", "base", "working"):
        raise ValueError(f"unknown side {side!r}")
    repositories = host_repositories() if repositories is None else repositories
    if not repositories:
        return tree
    trees = trees or {}
    unnamed = set(trees) - {repository.name for repository in repositories}
    if unnamed:
        raise ModelError(f"the host names no asset repository {sorted(unnamed)[0]}")
    parts: list[tuple[HostRepository, Tree]] = []
    dirty: list[str] = []
    for repository in repositories:
        checkout = repository.checkout
        if not checkout.is_dir():
            raise ModelError(f"the checkout of asset repository {repository.name}, {checkout}, is not a directory")
        if side == "head" and repository.name in trees:
            parts.append((repository, CommitTree(checkout, trees[repository.name])))
        elif side == "base":
            if repository.base is not None:
                parts.append((repository, CommitTree(checkout, repository.base)))
        elif side == "working":
            parts.append((repository, WorkingTree(checkout)))
        else:
            head = repository_head(checkout)
            if head is not None and repository_is_clean(checkout):
                parts.append((repository, CommitTree(checkout, head)))
            elif head is None and not WorkingTree(checkout).files():
                parts.append((repository, EmptyTree()))
            else:
                parts.append((repository, WorkingTree(checkout)))
                dirty.append(repository.name)
    return CompositeTree(tree, parts, dirty=dirty)


def dirty_repository_paths(tree: Tree) -> tuple[str, ...]:
    """The repository paths of every named repository a tree reads with its
    uncommitted changes: no key of a job a file below them reaches describes
    a commit."""

    if not isinstance(tree, CompositeTree):
        return ()
    return tuple(tree.parts[name][0].path for name in sorted(tree.dirty))




@dataclass(frozen=True)
class Entry:

    path: str
    names: tuple[str, ...]
    flake: bool = False


def mapping_path(directory: str) -> str:
    return MAPPING_FILE if directory in ("", ".") else f"{directory}/{MAPPING_FILE}"


def directory_of(path: str) -> str:
    parent = PurePosixPath(path).parent.as_posix()
    return "" if parent == "." else parent


def parse_mapping(path: str, data: bytes) -> tuple[dict[str, Entry], list[Problem]]:
    """Parse one tjm.json into Entry records keyed by full path; document-wide problems report at
    the mapping path while entry problems report at the described file.
    """

    problems: list[Problem] = []
    if len(data) > MAX_DOCUMENT_BYTES:
        return {}, [Problem(path, f"{path} is larger than {MAX_DOCUMENT_BYTES} bytes")]
    try:
        document = json.loads(data.decode("utf-8"))
    except (UnicodeDecodeError, ValueError) as error:
        return {}, [Problem(path, f"{path} is not valid JSON: {error}")]
    if not isinstance(document, dict):
        return {}, [Problem(path, f"{path} must be a JSON object mapping file names to entries")]
    directory = directory_of(path)
    entries: dict[str, Entry] = {}
    for name, raw in document.items():
        label = f"{path} entry {name!r}"
        if not isinstance(name, str) or not name or "/" in name or name in (".", "..") or "\0" in name:
            problems.append(Problem(path, f"{label} is not the name of one file in this directory"))
            continue
        full = name if not directory else f"{directory}/{name}"
        if is_configuration(full):
            problems.append(Problem(path, f"{label} names a Test Jobs configuration file, which no mapping may name"))
            continue
        if not isinstance(raw, dict):
            problems.append(Problem(full, f"{label} must be an object with a 'jobs' list"))
            continue
        for key in sorted(set(raw) - ENTRY_FIELDS):
            problems.append(Problem(full, f"{label} has an unknown field {key!r}"))
        jobs = raw.get("jobs")
        flake = raw.get("flake", False)
        if not isinstance(jobs, list) or not all(isinstance(item, str) for item in jobs):
            problems.append(Problem(full, f"{label} needs a 'jobs' list of job ids and @groups"))
            continue
        if len(set(jobs)) != len(jobs):
            problems.append(Problem(full, f"{label} names a job or group twice"))
        if not isinstance(flake, bool):
            problems.append(Problem(full, f"{label}: 'flake' must be true or false"))
            flake = False
        entries[full] = Entry(path=full, names=tuple(dict.fromkeys(jobs)), flake=flake)
    return entries, problems


@dataclass(frozen=True)
class Snapshot:

    tree: Tree
    definitions: Definitions
    entries: Mapping[str, Entry]
    problems: tuple[Problem, ...]


def mapped_files(files: Iterable[str]) -> list[str]:

    return [path for path in files if not is_configuration(path)]


def keep(tree: Tree) -> Tree:
    """Attach a memoization dict to tree for resident observers only; observers must read once at a
    single revision and verify the checkout has not moved before answering.
    """

    tree.kept = {}
    return tree


def kept(tree: Tree) -> dict | None:

    return getattr(tree, "kept", None)


def read_snapshot(tree: Tree) -> Snapshot:

    memo = kept(tree)
    if memo is not None and "snapshot" in memo:
        return memo["snapshot"]
    snapshot = _read_snapshot(tree)
    if memo is not None:
        memo["snapshot"] = snapshot
    return snapshot


def _read_snapshot(tree: Tree) -> Snapshot:
    files = tree.files()
    problems: list[Problem] = []
    definitions = EMPTY_DEFINITIONS
    if DEFINITIONS_FILE in files:
        app_paths = sorted(path for path in files if APP_DEFINITIONS.fullmatch(path))
        policies = [REQUIREMENTS_FILE] if REQUIREMENTS_FILE in files else []
        documents = tree.read_many([DEFINITIONS_FILE, *app_paths, *policies])
        parsed, definition_problems = parse_definitions(
            documents[DEFINITIONS_FILE], {path: documents[path] for path in app_paths}
        )
        problems.extend(definition_problems)
        if parsed is not None:
            definitions, requirement_problems = with_host_requirements(
                parsed, documents.get(REQUIREMENTS_FILE))
            problems.extend(requirement_problems)
    else:
        problems.append(Problem(DEFINITIONS_FILE, f"{DEFINITIONS_FILE} is missing from the top of the tree"))
    mapping_paths = sorted(path for path in files if PurePosixPath(path).name == MAPPING_FILE)
    documents = tree.read_many(mapping_paths)
    entries: dict[str, Entry] = {}
    for path in mapping_paths:
        parsed_entries, mapping_problems = parse_mapping(path, documents[path])
        problems.extend(mapping_problems)
        entries.update(parsed_entries)
    if isinstance(tree, CompositeTree):
        problems.extend(tree.problems)
    return Snapshot(tree=tree, definitions=definitions, entries=entries, problems=tuple(problems))


def validate(snapshot: Snapshot) -> list[Problem]:

    problems = list(snapshot.problems)
    definitions = snapshot.definitions
    files = snapshot.tree.files()

    # Only the host names repositories, so SeedDesk keeps nothing where their
    # files appear.
    own_files = snapshot.tree.seeddesk.files() if isinstance(snapshot.tree, CompositeTree) else files
    for path in sorted(own_files):
        if repository_of(path) is not None:
            problems.append(Problem(path, (
                f"{path} lies below {REPOSITORIES_DIRECTORY}/, where the files of the asset repositories the host "
                "names appear; SeedDesk keeps no file there")))

    for hub in definitions.hub_files:
        if hub.endswith(HUB_DIRECTORY_SUFFIX):
            if not any(path.startswith(hub) for path in files):
                problems.append(Problem(
                    DEFINITIONS_FILE,
                    f"{DEFINITIONS_FILE} lists hub directory {hub!r}, which holds no tracked file"))
        elif hub not in files:
            problems.append(Problem(
                DEFINITIONS_FILE, f"{DEFINITIONS_FILE} lists hub file {hub!r}, which is not a tracked file"))

    directories_with_mapping = {
        directory_of(path) for path in files if PurePosixPath(path).name == MAPPING_FILE
    }
    for path in sorted(mapped_files(files)):
        if path in snapshot.entries:
            continue
        directory = directory_of(path)
        if directory in directories_with_mapping:
            problems.append(Problem(path, f"{path} has no entry in {mapping_path(directory)}"))
        else:
            problems.append(Problem(path, f"{path} has no entry: {mapping_path(directory)} does not exist"))

    # A job a file names itself, and one only a group reaches: every hub
    # names `@all` on behalf of the runner, so only a direct name says which
    # of the job's own sources make it pending.
    named: set[str] = set()
    grouped: set[str] = set()
    for path, entry in sorted(snapshot.entries.items()):
        label = f"{mapping_path(directory_of(path))} entry {PurePosixPath(path).name!r}"
        if path not in files:
            problems.append(Problem(path, f"{label} names a file that does not exist"))
        for name in entry.names:
            if name.startswith(GROUP_PREFIX):
                group = name[len(GROUP_PREFIX):]
                if group not in definitions.groups:
                    problems.append(Problem(
                        path, f"{label} names group {name!r}, which {DEFINITIONS_FILE} does not define"))
                    continue
                if not definitions.is_hub(path):
                    problems.append(Problem(
                        path, f"{label} names group {name!r}, but only files listed in hub_files may name a group"
                    ))
                grouped.update(definitions.groups[group])
            elif name in definitions.by_id:
                named.add(name)
                problem = _repository_name_problem(definitions, path, label, name)
                if problem is not None:
                    problems.append(problem)
            else:
                problems.append(Problem(
                    path, f"{label} names job {name!r}, which {DEFINITIONS_FILE} does not define"))

    for manifest in sorted(path for path in files if path.endswith("/" + theme_assets.MANIFEST) and repository_of(path)):
        directory = str(PurePosixPath(manifest).parent)
        identifier = PurePosixPath(directory).name
        try:
            declared = theme_assets.parse_manifest(identifier, snapshot.tree.read(manifest))
        except ValueError as error:
            problems.append(Problem(manifest, f"{manifest}: {error}"))
            continue
        if f"{directory}/{APP_MANIFEST}" in files:
            problems.append(Problem(manifest, f"{directory} declares both an app and an asset"))
        definitions_path = f"{directory}/{DEFINITIONS_FILE}"
        if definitions_path not in files:
            problems.append(Problem(manifest, f"{directory} needs its theme {DEFINITIONS_FILE}"))
        else:
            try:
                document = json.loads(snapshot.tree.read(definitions_path))
            except (ValueError, ModelError):
                document = None
            if not isinstance(document, dict) or document.get(STANDARD_FIELD) != {"kind": "theme"}:
                problems.append(Problem(definitions_path, f"{definitions_path} must declare standard_jobs with kind theme"))
        job = theme_assets.job_id(repository_of(manifest)[0], identifier)
        if job not in definitions.by_id or definitions.source(job) != definitions_path:
            problems.append(Problem(manifest, f"{definitions_path} must declare standard_jobs with kind theme"))
        for input_path in (manifest, f"{directory}/{declared}"):
            if input_path not in files:
                problems.append(Problem(input_path, f"{input_path} is missing"))
            elif input_path not in snapshot.entries or job not in snapshot.entries[input_path].names:
                problems.append(Problem(input_path, f"{input_path} must name {job!r} in its mapping"))
    # A repository declares jobs only for what it offers: an app or a theme.
    # Every job a repository adds then belongs to something the person can see
    # it offer and that the catalogue checks, never to a folder nothing builds.
    for definitions_path in sorted(path for path in files if repository_of(path) and APP_DEFINITIONS.fullmatch(path)):
        directory = str(PurePosixPath(definitions_path).parent)
        if f"{directory}/{APP_MANIFEST}" not in files and f"{directory}/{theme_assets.MANIFEST}" not in files:
            problems.append(Problem(definitions_path, (
                f"{definitions_path} declares jobs in a folder that is neither an app nor a theme: "
                f"{directory} has no {APP_MANIFEST} or {theme_assets.MANIFEST}")))
    problems.extend(_repository_dependency_problems(snapshot))

    for job in definitions.jobs:
        if job.skip_hashing or job.id in named or job.checks_inputs_of is not None:
            continue
        if job.id in grouped:
            problems.append(Problem(
                definitions.source(job.id),
                f"job {job.id!r} is named only through a group; name it directly in the entries of the "
                "files it builds or tests, or a change to them would never make it pending",
            ))
        else:
            problems.append(Problem(
                definitions.source(job.id),
                f"job {job.id!r} is named by no file; name it directly in the entries of the files it builds "
                "or tests, or its key would never change and one pass would prove it forever",
            ))
    return problems


def repository_only_apps(tree: Tree) -> dict[str, str]:
    """Every app a composed tree has only from a named repository, with that
    repository's name: an app taking a built-in app's place is SeedDesk's own
    as well, and SeedDesk alone still has it."""

    if not isinstance(tree, CompositeTree):
        return {}
    found: dict[str, str] = {}
    for app, directory in app_directories(tree.files()).items():
        repository = repository_of(directory)
        if repository is not None and app not in tree.shadowed:
            found[app] = repository[0]
    return found


def _repository_dependency_problems(snapshot: Snapshot) -> list[Problem]:
    """Verify no root job depends on a repository-only job (which disappears when SeedDesk is read
    without host repositories, e.g. after moving an app out); inspects raw TestJobDefinitions.json
    because merged group memberships reflect the app's choice.
    """

    definitions = snapshot.definitions
    only = repository_only_apps(snapshot.tree)
    if not only:
        return []
    try:
        document = json.loads(snapshot.tree.read(DEFINITIONS_FILE))
    except (ModelError, ValueError):
        # Reading the definitions already said why they cannot be used.
        return []
    jobs = document.get("jobs") if isinstance(document, dict) else None
    problems: list[Problem] = []
    for job in jobs if isinstance(jobs, list) else ():
        named = job.get("depends_on") if isinstance(job, dict) else None
        for dependency in named if isinstance(named, list) else ():
            if not isinstance(dependency, str) or dependency not in definitions.by_id:
                continue
            source = definitions.source(dependency)
            app = application_of(source)
            if app in only and repository_of(source) is not None:
                problems.append(Problem(DEFINITIONS_FILE, (
                    f"job {job.get('id')!r} depends on {dependency!r}, a job of app {app} in asset repository "
                    f"{only[app]}; SeedDesk's own jobs depend on no asset repository, so SeedDesk alone "
                    "would name a job it does not have")))
    return problems


def _repository_name_problem(definitions: Definitions, path: str, label: str, name: str) -> Problem | None:
    """Enforce one-way dependency: repository files may name repository jobs or root
    app_facing_jobs, whereas SeedDesk files may never name repository jobs.
    """

    repository = repository_of(path)
    source = repository_of(definitions.source(name))
    if repository is None:
        if source is None:
            return None
        return Problem(path, f"{label} names {name!r}, a job of asset repository {source[0]}; SeedDesk's own files "
                             "name no job of an asset repository, which SeedDesk does not depend on")
    if source is not None and source[0] == repository[0]:
        return None
    if source is None and name in (definitions.app_facing_jobs or ()):
        return None
    if source is not None:
        return Problem(path, f"{label} names {name!r}, a job of asset repository {source[0]}; a repository's files "
                             "name its own jobs")
    return Problem(path, f"{label} names SeedDesk's job {name!r}, which is not one of the jobs it offers apps "
                         f"('app_facing_jobs' in {DEFINITIONS_FILE}); a repository's files name its own jobs and "
                         "those alone of SeedDesk's")


def files_by_job(snapshot: Snapshot) -> dict[str, dict[str, tuple[str | None, ...]]]:
    """Map each job to files naming it and how (None for direct, or group name); unresolved names in
    unvalidated trees contribute nothing, which can only make a job appear changed.
    """

    definitions = snapshot.definitions
    result: dict[str, dict[str, tuple[str | None, ...]]] = {job.id: {} for job in definitions.jobs}
    for path, entry in snapshot.entries.items():
        if path not in snapshot.tree.files():
            continue
        for name in entry.names:
            if name.startswith(GROUP_PREFIX):
                if not definitions.is_hub(path):
                    continue
                via: str | None = name[len(GROUP_PREFIX):]
                members = definitions.groups.get(via, ())
            else:
                via = None
                members = (name,) if name in definitions.by_id else ()
            for member in members:
                ways = result[member].get(path, ())
                if via not in ways:
                    result[member][path] = (*ways, via)
    # Explicit asset-template policy carries the candidate theme inputs and
    # checking implementation into application colour proofs. It selects no
    # payload build: test jobs pull only their checked-build prerequisites.
    candidates = {}
    for member in definitions.groups.get("asset-theme-checks", ()):
        candidates.update(result.get(member, {}))
    for member in definitions.asset_theme_input_jobs:
        if member in result:
            for path, ways in candidates.items():
                result[member][path] = tuple(dict.fromkeys((*result[member].get(path, ()), *ways, "asset-theme-candidates")))
    for job in definitions.jobs:
        if job.checks_inputs_of is not None and job.checks_inputs_of in result:
            inherited = dict(result[job.checks_inputs_of])
            for path, ways in result[job.id].items():
                inherited[path] = tuple(dict.fromkeys((*inherited.get(path, ()), *ways)))
            result[job.id] = inherited
    return result
