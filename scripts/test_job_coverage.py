#!/usr/bin/env python3
"""Checks declared job commands against tree declarations (`inventory_problems` runs first in `make
tree-check` without test listings to stay cheap). Host-only `uncovered` compares against the newest
clean full-route gate via `scripts/check_history.py --job-coverage [--build]`.
"""

# fixture-dependency: config/test-exclusions.json

from __future__ import annotations

from collections import Counter
from collections.abc import Iterable, Mapping
from dataclasses import dataclass, field
from fnmatch import fnmatchcase
import json
import os
from pathlib import Path, PurePosixPath
import re
import shlex
import subprocess
import sys
import tomllib

SCRIPTS = Path(__file__).resolve().parent
if os.fspath(SCRIPTS) not in sys.path:
    sys.path.insert(0, os.fspath(SCRIPTS))
from test_job_model import (  # noqa: E402
    DEFINITIONS_FILE,
    Definitions,
    ModelError,
    Problem,
    STANDARD_FIELD,
    Snapshot,
    Tree,
    crates_left_to_shared_builds,
    directory_of,
    files_by_job,
    lies_under,
    repository_only_apps,
)
import app_api  # noqa: E402
import app_workloads  # noqa: E402
from app_location import (  # noqa: E402
    APPS_DIRECTORY,
    app_directories,
    app_directory_of,
    application_named_by,
    application_of,
    application_path,
    repository_of,
)
import third_party_notices  # noqa: E402


OPERATORS = frozenset({"&&", "||", ";", "|", "&"})
CARGO_WRAPPER_OPTIONS_WITH_VALUES = frozenset({
    "--manifest-path", "--target-dir", "--build-id", "--app-directory", "--app-cargo-jobs",
    "--native-test-workers", "--clippy-configuration",
})
# What the gate's Python lane discovers: `checkpoint_unittest.py
# --start-directory tests/vm` with its default pattern.
PYTHON_LANE_DIRECTORY = "tests/vm"
PYTHON_LANE_PATTERN = "test_*.py"
# SeedDesk's mandatory test roots, independent of the jobs currently declared.
# Asset repositories set their own policy; these paths are relative to SeedDesk.
MANDATORY_PYTHON_TEST_ROOTS = ("tests/vm", "root/tests", "tools/fresh-install")


@dataclass(frozen=True)
class RustBuild:
    job: str
    record: str
    app: str | None
    invocations: tuple[str, ...]
    # The shared crate a `--shared` build compiles in every app graph.
    shared: str | None = None


@dataclass(frozen=True)
class RustRun:
    job: str
    record: str
    package: str
    kind: str
    name: str
    modules: tuple[str, ...]
    excepted: tuple[str, ...]
    test_list: str | None


@dataclass(frozen=True)
class PythonRun:
    job: str
    modules: tuple[str, ...]
    start_directory: str = PYTHON_LANE_DIRECTORY
    patterns: tuple[str, ...] = (PYTHON_LANE_PATTERN,)
    # `--share MODULE:K/N`: the shares of modules split into N jobs that this
    # run holds.
    shares: tuple[str, ...] = ()


@dataclass(frozen=True)
class VmRun:
    job: str
    mode: str
    cases: tuple[str, ...]


@dataclass(frozen=True)
class CargoRun:
    """One `scripts/cargo.sh` invocation: which manifest, app and command."""

    job: str
    manifest: str | None
    app_directory: str | None
    command: str
    packages: tuple[str, ...]
    arguments: tuple[str, ...]


@dataclass(frozen=True)
class OsvRun:
    """One `scripts/dependency_security.py` check of one manifest's lockfile."""

    job: str
    manifest: str


@dataclass(frozen=True)
class AppProbe:
    """One `scripts/test_job_apps.py probe` of one app's release payload."""

    job: str
    app: str


@dataclass(frozen=True)
class AppCheck:
    """One `scripts/app_checks.py` check of one app's directory."""

    job: str
    directory: str


@dataclass(frozen=True)
class ComponentBuild:
    """One `scripts/release-builds.py --component` build of root workspace executables."""

    job: str
    component: str


@dataclass(frozen=True)
class ProductionCheck:
    """One `scripts/production_check.py COMPONENT` check of a runtime
    component's production configuration."""

    job: str
    component: str


@dataclass(frozen=True)
class FaultPublication:
    """One `scripts/runtime_components.py fault BUILD` step: the job that runs
    it and the checked build whose executables it publishes."""

    job: str
    build: str


@dataclass(frozen=True)
class Declared:
    rust_builds: tuple[RustBuild, ...]
    rust_runs: tuple[RustRun, ...]
    python_runs: tuple[PythonRun, ...]
    vm_runs: tuple[VmRun, ...]
    cargo_runs: tuple[CargoRun, ...]
    osv_runs: tuple[OsvRun, ...] = ()
    app_probes: tuple[AppProbe, ...] = ()
    # The jobs that compose the release runtime a gate hands over
    # (`scripts/runtime_components.py compose`).
    runtime_builds: tuple[str, ...] = ()
    component_builds: tuple[ComponentBuild, ...] = ()
    x_server_builds: tuple[str, ...] = ()
    # The checks of what SeedDesk requires of each app on its own.
    app_checks: tuple[AppCheck, ...] = ()
    # The jobs that compare every app with each other
    # (`scripts/app_catalog.py validate`).
    app_comparisons: tuple[str, ...] = ()
    fault_publications: tuple[FaultPublication, ...] = ()
    # The jobs that lay the fault executables over the release runtime and
    # publish the runtime VM runs stage (`scripts/runtime_components.py compose-fault`).
    fault_runtime_builds: tuple[str, ...] = ()
    production_checks: tuple[ProductionCheck, ...] = ()
    # Compositions explicitly omitting the unused fault Mutator.
    fault_runtime_without_mutator: tuple[str, ...] = ()


def segments(command: str) -> list[list[str]]:

    lexer = shlex.shlex(command, posix=True, punctuation_chars=True)
    lexer.whitespace_split = True
    result: list[list[str]] = []
    current: list[str] = []
    try:
        for token in lexer:
            if token in OPERATORS:
                if current:
                    result.append(current)
                current = []
            else:
                current.append(token)
    except ValueError:
        return result
    if current:
        result.append(current)
    return result


# `${NAME:+"NAME=value"}`, as `segments` reads it once the quotes are gone:
# NAME assigned only where it is set, as the osv jobs hand a gate runner
# server's supplied crate standing through `env -i`. Only its own name.
_CONDITIONAL_ASSIGNMENT = re.compile(r"\$\{([A-Za-z_][A-Za-z0-9_]*):\+\1=[^{}]*\}")


def _is_assignment(word: str) -> bool:
    return ("=" in word and not word.startswith("-") and word.split("=", 1)[0].isidentifier()
            or _CONDITIONAL_ASSIGNMENT.fullmatch(word) is not None)


def _without_assignments(words: list[str]) -> list[str]:
    index = 0
    while index < len(words) and _is_assignment(words[index]):
        index += 1
    return words[index:]


def _program(words: list[str]) -> tuple[str, list[str]]:

    rest = _without_assignments(words)
    if rest and PurePosixPath(rest[0]).name == "env":
        rest = rest[1:]
        while rest and rest[0].startswith("-"):
            rest = rest[1:]
        rest = _without_assignments(rest)
    if not rest:
        return "", []
    program, rest = rest[0], rest[1:]
    if PurePosixPath(program).name.startswith("python"):
        while rest and rest[0].startswith("-"):
            rest = rest[1:]
        if not rest:
            return "", []
        program, rest = rest[0], rest[1:]
    return program, rest


def _strip_root(path: str) -> str:
    for prefix in ('"$PWD"/', "$PWD/", "./"):
        if path.startswith(prefix):
            return path[len(prefix):]
    return path


def _values(arguments: list[str], option: str) -> list[str]:
    return [arguments[index + 1] for index, word in enumerate(arguments[:-1]) if word == option]


def _cargo_run(job: str, arguments: list[str]) -> CargoRun | None:
    manifest = app_directory = None
    index = 0
    while index < len(arguments) and arguments[index].startswith("--"):
        option = arguments[index]
        if option in CARGO_WRAPPER_OPTIONS_WITH_VALUES and index + 1 < len(arguments):
            value = _strip_root(arguments[index + 1])
            if option == "--manifest-path":
                manifest = value
            elif option == "--app-directory":
                app_directory = value
            index += 2
        else:
            index += 1
    if index >= len(arguments):
        return None
    command, rest = arguments[index], arguments[index + 1:]
    packages = []
    for position, word in enumerate(rest):
        if word == "--":
            break
        if word in ("-p", "--package") and position + 1 < len(rest):
            packages.append(rest[position + 1])
        elif word.startswith("--package="):
            packages.append(word.split("=", 1)[1])
        elif word.startswith("-p") and len(word) > 2:
            packages.append(word[2:])
    return CargoRun(job, manifest, app_directory, command, tuple(packages), tuple(rest))


def declared(definitions: Definitions) -> Declared:

    from test_job_rust import argument_parser

    rust_builds: list[RustBuild] = []
    rust_runs: list[RustRun] = []
    python_runs: list[PythonRun] = []
    vm_runs: list[VmRun] = []
    cargo_runs: list[CargoRun] = []
    osv_runs: list[OsvRun] = []
    app_probes: list[AppProbe] = []
    runtime_builds: list[str] = []
    component_builds: list[ComponentBuild] = []
    x_server_builds: list[str] = []
    app_checks: list[AppCheck] = []
    app_comparisons: list[str] = []
    fault_publications: list[FaultPublication] = []
    fault_runtime_builds: list[str] = []
    fault_runtime_without_mutator: list[str] = []
    production_checks: list[ProductionCheck] = []
    parser = argument_parser()
    for job in definitions.jobs:
        for words in segments(job.command):
            program, arguments = _program(words)
            name = _strip_root(program)
            if name == "scripts/test_job_rust.py":
                try:
                    parsed = parser.parse_args(arguments)
                except SystemExit:
                    continue
                if parsed.command == "build":
                    rust_builds.append(RustBuild(job.id, parsed.record, parsed.app, tuple(parsed.invocation),
                                                 parsed.shared))
                else:
                    kind, _, target = parsed.target.partition(":")
                    rust_runs.append(RustRun(
                        job.id, parsed.record, parsed.package, kind, target,
                        tuple(parsed.module), tuple(parsed.except_module),
                        None if parsed.test_list is None else os.fspath(parsed.test_list),
                    ))
            elif name == "scripts/checkpoint_unittest.py":
                patterns = tuple(_values(arguments, "--pattern")) or (PYTHON_LANE_PATTERN,)
                starts = _values(arguments, "--start-directory")
                python_runs.append(PythonRun(
                    job.id,
                    tuple(pattern.removesuffix(".py") for pattern in patterns),
                    _strip_root(starts[-1]).rstrip("/") if starts else "",
                    patterns,
                    tuple(_values(arguments, "--share")),
                ))
            elif name == "scripts/run-vm-layer.sh":
                modes = _values(arguments, "--mode")
                vm_runs.append(VmRun(job.id, modes[0] if len(modes) == 1 else "",
                                     tuple(_values(arguments, "--case"))))
            elif name == "scripts/cargo.sh":
                run = _cargo_run(job.id, arguments)
                if run is not None:
                    cargo_runs.append(run)
            elif name == "scripts/dependency_security.py":
                osv_runs.extend(OsvRun(job.id, _strip_root(manifest))
                                for manifest in _values(arguments, "--manifest"))
            elif name == "scripts/test_job_apps.py" and arguments[:1] == ["probe"] and len(arguments) == 2:
                app_probes.append(AppProbe(job.id, arguments[1]))
            elif name == "scripts/app_checks.py" and len(arguments) == 1:
                app_checks.append(AppCheck(job.id, _strip_root(arguments[0]).rstrip("/")))
            elif name == "scripts/app_catalog.py" and arguments[:1] == ["validate"] \
                    and job.id not in app_comparisons:
                app_comparisons.append(job.id)
            elif name == "scripts/runtime_components.py" and arguments[:1] == ["compose"] \
                    and job.id not in runtime_builds:
                runtime_builds.append(job.id)
            elif name == "scripts/runtime_components.py" and arguments[:1] == ["compose-fault"] \
                    and job.id not in fault_runtime_builds:
                fault_runtime_builds.append(job.id)
                if "--without-mutator" in arguments:
                    fault_runtime_without_mutator.append(job.id)
            elif name == "scripts/runtime_components.py" and arguments[:1] == ["fault"] and len(arguments) == 2:
                fault_publications.append(FaultPublication(job.id, arguments[1]))
            elif name == "scripts/release-builds.py":
                component_builds.extend(ComponentBuild(job.id, component)
                                        for component in _values(arguments, "--component"))
            elif name == "scripts/production_check.py" and len(arguments) == 1:
                production_checks.append(ProductionCheck(job.id, arguments[0]))
            elif name == "scripts/xwayland_server.py" and arguments[:1] == ["build"] \
                    and job.id not in x_server_builds:
                x_server_builds.append(job.id)
    return Declared(
        tuple(rust_builds), tuple(rust_runs), tuple(python_runs), tuple(vm_runs), tuple(cargo_runs),
        tuple(osv_runs), tuple(app_probes), tuple(runtime_builds), tuple(component_builds),
        tuple(x_server_builds), tuple(app_checks), tuple(app_comparisons), tuple(fault_publications),
        tuple(fault_runtime_builds), tuple(production_checks), tuple(fault_runtime_without_mutator),
    )




REGISTRY_FILE = "tests/vm/vm_acceptance/registry.py"
# The kind of VM case every gate must run. Any other kind the registry marks,
# today `stress`, stays opt-in: no job may run it (AGENTS.md).
ACCEPTANCE = "acceptance"
REGISTRY_PROBE = """
import json
import sys
sys.path[:0] = ["scripts", "tests/vm"]
from vm_acceptance.registry import VM_SCENARIO_GRAPHS
print(json.dumps({
    mode: [[case.case_id, case.kind.value, list(case.depends_on),
            None if getattr(case, "applications", None) is None else list(case.applications)]
           for case in graph.cases]
    for mode, graph in VM_SCENARIO_GRAPHS.items()
}))
"""
PROBE_TIMEOUT_SECONDS = 60


class InventoryError(RuntimeError):
    """What the tree declares could not be read."""


@dataclass(frozen=True)
class DeclaredCase:
    case_id: str
    kind: str
    depends_on: tuple[str, ...] = ()
    #: The apps the case declares it launches; `None` for a case that
    #: declares none and takes the whole catalog.
    applications: tuple[str, ...] | None = None


# Every VM case the registry declares, by mode, in declared order.
Registry = Mapping[str, tuple[DeclaredCase, ...]]


def read_registry(root: Path) -> Registry:
    """The VM cases this checkout's registry declares, read in a process of its own, from the registry's sources:
    the probe compiles them in a private directory that starts empty, so no bytecode beside them, planted or stale,
    stands in for them (scripts/tree_check_memo.py)."""

    import tempfile
    try:
        with tempfile.TemporaryDirectory(prefix="seeddesk-registry-bytecode-") as bytecode:
            completed = subprocess.run(
                ["/usr/bin/python3", "-I", "-B", "-X", f"pycache_prefix={bytecode}", "-c", REGISTRY_PROBE],
                cwd=root, capture_output=True, text=True, timeout=PROBE_TIMEOUT_SECONDS, check=False,
            )
    except (OSError, subprocess.TimeoutExpired) as error:
        raise InventoryError(f"the VM registry could not be read: {error}") from error
    if completed.returncode != 0:
        raise InventoryError("the VM registry could not be read: " + completed.stderr.strip()[-2000:])
    try:
        document = json.loads(completed.stdout)
        return {
            mode: tuple(DeclaredCase(case_id, kind, tuple(depends_on),
                                     None if applications is None else tuple(applications))
                        for case_id, kind, depends_on, applications in cases)
            for mode, cases in document.items()
        }
    except (ValueError, TypeError, AttributeError) as error:
        raise InventoryError(f"the VM registry probe printed an unreadable answer: {error}") from error


def vm_closure(registry: Registry, mode: str, cases: Iterable[str]) -> tuple[str, ...]:

    declared_cases = registry.get(mode, ())
    by_id = {case.case_id: case for case in declared_cases}
    included: set[str] = set()
    pending = list(cases)
    while pending:
        case = pending.pop()
        if case in included or case not in by_id:
            continue
        included.add(case)
        pending.extend(by_id[case].depends_on)
    return tuple(case.case_id for case in declared_cases if case.case_id in included)


def _discoverable(path: str, start: str, files: Mapping[str, object]) -> bool:
    """Whether unittest discovery from `start` reaches `path`: every directory
    between them must be a package."""

    parts = PurePosixPath(path).relative_to(start).parts if start else PurePosixPath(path).parts
    directory = start
    for part in parts[:-1]:
        directory = f"{directory}/{part}" if directory else part
        if f"{directory}/__init__.py" not in files:
            return False
    return True


def discoverable_modules(files: Mapping[str, object], start: str) -> list[str]:

    return sorted(
        path for path in files
        if path.endswith(".py") and lies_under(path, start) and path != start and _discoverable(path, start, files)
    )


def matching(modules: Iterable[str], pattern: str) -> list[str]:
    """The modules a `--pattern` selects: it matches file names, as discovery does."""

    return [path for path in modules if fnmatchcase(path.rsplit("/", 1)[-1], pattern)]


@dataclass(frozen=True)
class RustPackage:
    name: str
    manifest: str
    # "root" for the root workspace, "app" below apps/, "shared" below crates/apps/.
    family: str
    # The local packages it requires: every non-optional path dependency, and
    # every non-optional crate it names from SeedDesk's app interface.
    requires: tuple[str, ...] = ()
    # The directory of every non-optional path dependency, a package or not.
    required_paths: tuple[str, ...] = ()
    # The directory of every path dependency, optional or not.
    paths: tuple[str, ...] = ()
    # Every crate it names from SeedDesk's app interface (scripts/app_api.py),
    # optional or not.
    interface: tuple[str, ...] = ()
    # Exact committed manifest facts for selected optional local edges.
    document: dict = field(default_factory=dict, compare=False, repr=False)
    test_selections: tuple[str, ...] = ()


DEPENDENCY_TABLES = ("dependencies", "dev-dependencies", "build-dependencies")
RELEASE_DEPENDENCY_TABLES = ("dependencies", "build-dependencies")


def _dependencies(document: dict, tables: tuple[str, ...] = DEPENDENCY_TABLES) -> list[tuple[str, object]]:

    found = [document.get(key, {}) for key in tables]
    targets = document.get("target", {})
    if isinstance(targets, dict):
        found.extend(specification.get(key, {}) for specification in targets.values()
                     if isinstance(specification, dict) for key in tables)
    return [item for table in found if isinstance(table, dict) for item in table.items()]


def _optional(value: object) -> bool:
    return isinstance(value, dict) and bool(value.get("optional", False))


def _required_paths(manifest: str, document: dict, *, optional: bool = False) -> list[str]:

    directories = []
    for _, value in _dependencies(document):
        if isinstance(value, dict) and isinstance(value.get("path"), str) and (optional or not _optional(value)):
            directory = os.path.normpath(os.path.join(directory_of(manifest), value["path"]))
            directories.append("" if directory == "." else directory)
    return directories


def _interface_crates(document: dict, *, optional: bool) -> list[str]:

    return [crate for key, value in _dependencies(document)
            if (crate := app_api.interface_crate(key, value)) is not None and (optional or not _optional(value))]


def rust_packages(tree: Tree) -> tuple[list[RustPackage], list[Problem]]:

    files = tree.files()
    problems: list[Problem] = []
    families: dict[str, str] = {}
    if "Cargo.toml" in files:
        families["Cargo.toml"] = "root"
    for path in files:
        if PurePosixPath(path).name != "Cargo.toml":
            continue
        if lies_under(path, APPS_DIRECTORY) or app_directory_of(path) is not None:
            families[path] = "app"
        elif lies_under(path, "crates/apps"):
            families[path] = "shared"
    # Standalone native setup packages are actual Cargo programs declared by
    # the installer, not members of the broad desktop workspace.
    declaration = "config/programs.json" if "config/programs.json" in files else "host/programs.json"
    if declaration in files:
        try:
            programs = json.loads(tree.read_many([declaration])[declaration])["programs"]
            for program in programs:
                manifest = program["manifest"]
                if manifest != "Cargo.toml" and manifest in files:
                    families[manifest] = "root"
        except (ValueError, KeyError, TypeError) as error:
            problems.append(Problem(declaration, f"Native program declarations could not be read: {error}"))
    documents: dict[str, dict] = {}

    def load(paths: Iterable[str]) -> None:
        present = [path for path in paths if path in files and path not in documents]
        for path, data in tree.read_many(present).items():
            try:
                documents[path] = tomllib.loads(data.decode("utf-8"))
            except (UnicodeDecodeError, tomllib.TOMLDecodeError) as error:
                problems.append(Problem(path, f"{path} is not a readable Cargo manifest: {error}"))

    load(["Cargo.toml"])
    members = documents.get("Cargo.toml", {}).get("workspace", {}).get("members", [])
    for member in members if isinstance(members, list) else []:
        if isinstance(member, str):
            families.setdefault(f"{member.rstrip('/')}/Cargo.toml", "root")
    load(families)

    # Native workspaces own independent support and test packages too.
    for manifest in tuple(families):
        if manifest == "Cargo.toml":
            continue
        for member in documents.get(manifest, {}).get("workspace", {}).get("members", []):
            if isinstance(member, str):
                child = (PurePosixPath(manifest).parent / member / "Cargo.toml").as_posix()
                families.setdefault(child, families[manifest])
    load(families)

    for manifest, document in documents.items():
        if families.get(manifest) == "app":
            try:
                app_api.check_direct_dependencies(document, manifest)
            except app_api.InterfaceError as error:
                problems.append(Problem(manifest, str(error)))

    named = {
        directory_of(manifest): document["package"]["name"]
        for manifest, document in documents.items()
        if isinstance(document.get("package"), dict) and isinstance(document["package"].get("name"), str)
    }
    selections = {}
    definitions = tree.read_many(f"{directory_of(manifest)}/TestJobDefinitions.json"
                                 for manifest, family in families.items() if family == "app"
                                 and f"{directory_of(manifest)}/TestJobDefinitions.json" in files)
    for manifest, family in families.items():
        if family != "app":
            continue
        definition = f"{directory_of(manifest)}/TestJobDefinitions.json"
        if definition in files:
            try:
                selected = json.loads(definitions[definition]).get("standard_jobs", {}).get("unit", [])
                selections[manifest] = tuple(item for item in selected if isinstance(item, str))
            except (ValueError, AttributeError):
                pass  # The definitions reader reports malformed declarations.
    packages: list[RustPackage] = []
    for manifest, family in sorted(families.items()):
        if directory_of(manifest) not in named or manifest not in documents:
            continue
        document = documents[manifest]
        required_paths = tuple(dict.fromkeys(_required_paths(manifest, document)))
        requires = tuple(dict.fromkeys([*(named[directory] for directory in required_paths if directory in named),
                                        *_interface_crates(document, optional=False)]))
        packages.append(RustPackage(named[directory_of(manifest)], manifest, family, requires,
                                    required_paths,
                                    tuple(dict.fromkeys(_required_paths(manifest, document, optional=True))),
                                    tuple(dict.fromkeys(_interface_crates(document, optional=True))),
                                    document, selections.get(manifest, ())))
    return packages, problems


def package_users(packages: list[RustPackage], apps: Iterable[str]) -> dict[str, list[str]]:

    users: dict[str, list[str]] = {}
    for app, selections in selected_app_packages(packages, apps).items():
        for name in sorted(set().union(*(found for _, found in selections))):
            users.setdefault(name, []).append(app)
    return users


def selected_app_packages(packages: list[RustPackage], apps: Iterable[str]) -> dict[str, list[tuple[str, set[str]]]]:
    """Conservative local consumers for each app's default and declared test
    selections. Shared builds replay feature selections; actual Cargo units
    remain the authority for whether two compilations share one graph."""
    by_name = {package.name: package for package in packages}
    app_package = {
        application_of(package.manifest): package.name
        for package in packages
        if package.family == "app"
        and package.manifest == f"{app_directory_of(package.manifest)}/Cargo.toml"
    }
    documents = {package.manifest: package.document for package in packages}
    manifests = {package.name: package.manifest for package in packages}
    result: dict[str, list[tuple[str, set[str]]]] = {}
    for app in apps:
        if app not in app_package:
            continue
        root = by_name[app_package[app]]
        selections = []
        # Production defaults and every declared test selection form the
        # coverage union. Target tables retain the existing conservative union;
        # the compiler, rather than this inventory, decides exact unit graphs.
        for selection in ("", *root.test_selections):
            features, defaults, all_features = _selection_features(selection)
            command = _cargo_run("", ["test", *shlex.split(selection)])
            selected = command.packages if command and command.packages else (root.name,)
            requested = {root.manifest: {"default"} if root.name not in selected or defaults else set()}
            for name in selected:
                package = by_name.get(name)
                if package is None:
                    continue  # Selection validity is checked by the inventory/Cargo.
                wanted = requested.setdefault(package.manifest, set())
                if defaults:
                    wanted.add("default")
                wanted.update(feature for feature in features if "/" not in feature)
                if all_features:
                    wanted.update(package.document.get("features", {}))
                    wanted.update(alias for alias, value in _dependencies(package.document) if _optional(value))
            for feature in features:
                if "/" not in feature:
                    continue
                name, asked = feature.split("/", 1)
                if name in selected and name in by_name:
                    requested.setdefault(by_name[name].manifest, set()).add(asked)
                else:
                    requested[root.manifest].add(feature)
            reached = _local_feature_manifests(documents, requested, manifests, DEPENDENCY_TABLES)
            selections.append((selection, {package.name for package in packages
                                           if package.manifest in reached and package.name != root.name}))
        result[app] = selections
    return result


def _selection_features(selection: str) -> tuple[set[str], bool, bool]:
    words = shlex.split(selection)
    features: set[str] = set()
    for flag in ("--features", "-F"):
        for value in _values(words, flag):
            features.update(value.replace(",", " ").split())
    for word in words:
        if word.startswith("--features=") or (word.startswith("-F") and len(word) > 2):
            value = word.split("=", 1)[1] if word.startswith("--features=") else word[2:]
            features.update(value.replace(",", " ").split())
    return features, "--no-default-features" not in words, "--all-features" in words


def _local_feature_manifests(documents: Mapping[str, dict], requested: dict[str, set[str]],
                             named: Mapping[str, str], tables: tuple[str, ...]) -> list[str]:
    """Shared by app coverage and production root audits (no source or job choices derived here):
    resolves aliases, defaults, and explicit/weak feature forwarding to a fixed point. Features
    unify only within one selection (never across apps), and target tables remain a conservative
    union.
    """
    requested = {manifest: set(features) for manifest, features in requested.items()}
    grown = True
    while grown:
        grown = False
        for current in list(requested):
            document = documents.get(current, {})
            features = document.get("features", {})
            features = features if isinstance(features, dict) else {}
            dependencies = _dependencies(document, tables)
            enabled = {name for name, value in dependencies if not _optional(value)}
            active: set[str] = set()
            forwarded: dict[str, set[str]] = {}
            pending = list(requested[current])
            while pending:
                feature = pending.pop()
                if feature in active:
                    continue
                active.add(feature)
                if "/" in feature:
                    name, asked = feature.split("/", 1)
                    if not name.endswith("?"):
                        enabled.add(name)
                    forwarded.setdefault(name.removesuffix("?"), set()).add(asked)
                elif feature.startswith("dep:"):
                    enabled.add(feature.removeprefix("dep:"))
                elif feature not in features:
                    enabled.add(feature)
                else:
                    listed = features[feature]
                    if isinstance(listed, list):
                        pending.extend(item for item in listed if isinstance(item, str))
            for name, value in dependencies:
                if not isinstance(value, dict) or (_optional(value) and name not in enabled):
                    continue
                path = value.get("path")
                if isinstance(path, str):
                    dependency = os.path.normpath(os.path.join(directory_of(current), path, "Cargo.toml"))
                else:
                    dependency = named.get(app_api.interface_crate(name, value), "")
                if dependency not in documents:
                    continue
                listed = value.get("features", [])
                wanted = {*(listed if isinstance(listed, list) else ()), *forwarded.get(name, ())}
                if value.get("default-features", value.get("default_features", True)):
                    wanted.add("default")
                if dependency not in requested or not wanted <= requested[dependency]:
                    requested.setdefault(dependency, set()).update(wanted)
                    grown = True
    return sorted(requested)


def apps_reaching(tree: Tree, package: str) -> list[str]:
    """The apps whose Cargo.toml reaches `package`: every app graph that builds
    it, and so every graph whose build of its tests a `--shared` build compiles."""

    packages, problems = rust_packages(tree)
    if problems:
        raise ModelError("; ".join(problems))
    return package_users(packages, repository_apps(tree.files())).get(package, [])


def root_library_packages(packages: list[RustPackage]) -> set[str]:

    root = next((package.name for package in packages if package.manifest == "Cargo.toml"), None)
    if root is None:
        return set()
    found = {root}
    grown = True
    while grown:
        grown = False
        for package in packages:
            if package.name not in found and found.intersection(package.requires):
                found.add(package.name)
                grown = True
    return found


APP_MANIFEST = "seeddesk-app.toml"


def repository_apps(files: Mapping[str, object]) -> dict[str, str]:

    return dict(sorted(app_directories(files).items()))


def app_path(apps: Mapping[str, str], app: str, *parts: str) -> str:

    return "/".join((apps.get(app) or application_path(app), *parts))




# The groups hub files name for a whole family of jobs. A job missing from its
# family's group is a job that group's hub edits never reach.
FAMILY_GROUPS = {
    "all": "every job",
    "vm": "every job that boots a VM guest",
    "python-tests": "every job that runs Python test modules",
    "rust-tests": "every job that builds or runs Rust test executables",
}


def inventory_problems(root: Path, snapshot: Snapshot, *, registry: Registry | None = None) -> list[Problem]:
    """Checks how this tree's jobs fail to cover its declarations. Reads VM cases from the
    checkout's disk registry unless `registry` is given, and everything else from `snapshot.tree`.
    """

    definitions = snapshot.definitions
    tree = snapshot.tree
    jobs = declared(definitions)
    problems = _kind_problems(definitions, jobs)
    try:
        cases = read_registry(root) if registry is None else registry
    except InventoryError as error:
        problems.append(Problem(REGISTRY_FILE, str(error)))
    else:
        problems.extend(_vm_problems(definitions, jobs, cases))
        problems.extend(_repository_app_case_problems(tree, cases))
    problems.extend(_python_problems(tree.files(), jobs))
    problems.extend(_python_share_problems(tree.files(), jobs))
    try:
        packages, package_problems = rust_packages(tree)
    except ModelError as error:
        packages, package_problems = [], [Problem(DEFINITIONS_FILE, f"the Rust packages could not be read: {error}")]
    problems.extend(package_problems)
    problems.extend(_rust_target_problems(definitions, tree, jobs, packages))
    problems.extend(_rust_problems(definitions, jobs, packages, repository_apps(tree.files())))
    problems.extend(_desktop_registration_problems(tree, jobs, definitions))
    problems.extend(_app_problems(definitions, tree, jobs, packages))
    problems.extend(_runtime_problems(definitions, jobs, {
        app: directory for app, directory in repository_apps(tree.files()).items()
        if repository_of(directory) is None
    }))
    problems.extend(_group_problems(definitions, jobs))
    problems.extend(_consumer_problems(definitions, jobs, packages, repository_apps(tree.files())))
    problems.extend(_app_api_problems(definitions, packages))
    problems.extend(_shared_graph_problems(snapshot, jobs, packages, repository_apps(tree.files())))
    problems.extend(_app_facing_problems(snapshot, jobs, repository_apps(tree.files())))
    problems.extend(_root_library_problems(definitions, jobs, packages))
    problems.extend(_runtime_component_input_problems(snapshot, jobs, packages))
    problems.extend(_notice_problems(snapshot, jobs))
    return problems


def _desktop_registration_problems(tree: Tree, jobs: Declared, definitions: Definitions) -> list[Problem]:
    """Ensures every nonempty Desktop list has a job executing that target/configuration. Cheap
    pre-build check of policy and execution jobs; the build runner checks executable names after
    compilation/restoration.
    """

    from desktop_test_registration import (DIRECTORY, LISTS, configuration, policy,
                                            selected_packages, target_package)
    from desktop_tests import TestListError

    if "crates/seeddesk-desktop/Cargo.toml" not in tree.files():
        return []
    try:
        lists, _exemptions = policy(tree.read)
    except (OSError, ValueError, KeyError) as error:
        return [Problem(DIRECTORY, f"Desktop test registration policy is unusable: {error}")]
    problems = []
    packages = {"seeddesk-desktop"} | {
        target_package((target["kind"], target["name"]))
        for targets in lists.values() for target in targets
    }
    builders = {config: {package: set() for package in packages} for config in LISTS}
    for build in jobs.rust_builds:
        for invocation in build.invocations:
            selected = selected_packages(invocation) & packages
            if not selected:
                continue
            words = shlex.split(invocation)
            checks = [_program(segment) for segment in segments(definitions.by_id[build.job].command)]
            if not any(_strip_root(program) == "scripts/desktop_test_registration.py"
                       and _values(arguments, "--record") == [build.record]
                       for program, arguments in checks):
                problems.append(_definitions_problem(
                    f"job {build.job!r} builds Desktop tests but does not check their registration; "
                    f"append python3 -B scripts/desktop_test_registration.py --record {build.record}"))
            if "--all-targets" not in words:
                problems.append(_definitions_problem(
                    f"job {build.job!r} must compile Desktop --all-targets so registration checks every target"))
            try:
                config = configuration(invocation)
                for package in selected:
                    builders[config][package].add(build.record)
            except TestListError as error:
                problems.append(_definitions_problem(f"job {build.job!r}: {error}"))
    for config, targets in lists.items():
        for package in packages:
            if not builders[config][package]:
                problems.append(_definitions_problem(
                    f"Desktop tests need a --{config} build job for {package} even when its execution list is empty"))
        for target in targets:
            if not target["tests"]:
                continue
            package = target_package((target["kind"], target["name"]))
            selected = [run.job for run in jobs.rust_runs if run.package == package
                        and run.record in builders[config][package] and run.test_list == LISTS[config]
                        and (run.kind, run.name) == (target["kind"], target["name"])]
            if len(selected) != 1:
                problems.append(Problem(
                    LISTS[config], f"Desktop {target['kind']}:{target['name']} under --{config} registers "
                    f"{len(target['tests'])} tests but has {len(selected)} execution jobs; exactly one job "
                    f"must run this target with --test-list {LISTS[config]} from its --{config} build record"))

    return problems


def _definitions_problem(text: str) -> Problem:
    return Problem(DEFINITIONS_FILE, text)


def _kind_problems(definitions: Definitions, jobs: Declared) -> list[Problem]:
    """Tests run in `tests` jobs and guests boot in `vm` jobs, one guest each:
    only those kinds fail a run that executed nothing."""

    problems: list[Problem] = []
    testing = dict.fromkeys(run.job for run in (*jobs.python_runs, *jobs.rust_runs))
    for identifier in testing:
        kind = definitions.by_id[identifier].kind
        if kind != "tests":
            problems.append(_definitions_problem(
                f"job {identifier!r} runs tests but is a {kind} job; only a tests job fails when it "
                "executes none"))
    guests: dict[str, list[VmRun]] = {}
    for run in jobs.vm_runs:
        guests.setdefault(run.job, []).append(run)
    for identifier in guests:
        kind = definitions.by_id[identifier].kind
        if kind != "vm":
            problems.append(_definitions_problem(
                f"job {identifier!r} boots a VM guest but is a {kind} job; only a vm job fails when it "
                "runs no case"))
    for job in definitions.jobs:
        runs = guests.get(job.id, [])
        if job.kind == "vm" and (len(runs) != 1 or not runs[0].mode or not runs[0].cases):
            problems.append(_definitions_problem(
                f"vm job {job.id!r} must boot exactly one guest: one scripts/run-vm-layer.sh with one "
                "--mode and at least one --case"))
    return problems


def _vm_problems(definitions: Definitions, jobs: Declared, registry: Registry) -> list[Problem]:
    """Every acceptance case in exactly one VM job; no job runs an opt-in case;
    every guest boots a runtime some job built."""

    problems: list[Problem] = []
    builders = set(jobs.fault_runtime_builds)
    from runtime_snapshots import fault_mutator_required
    complete = builders - set(jobs.fault_runtime_without_mutator)
    owners: dict[tuple[str, str], list[str]] = {}
    for run in jobs.vm_runs:
        if not run.mode:
            continue
        declared_cases = registry.get(run.mode)
        if declared_cases is None:
            problems.append(_definitions_problem(
                f"job {run.job!r} boots a {run.mode!r} guest, a VM mode the registry does not declare"))
            continue
        by_id = {case.case_id: case for case in declared_cases}
        for case in run.cases:
            if case in by_id:
                owners.setdefault((run.mode, case), []).append(run.job)
            else:
                problems.append(_definitions_problem(
                    f"job {run.job!r} selects VM case {run.mode}/{case}, which the registry does not declare"))
        for case in vm_closure(registry, run.mode, run.cases):
            if by_id[case].kind != ACCEPTANCE:
                problems.append(_definitions_problem(
                    f"job {run.job!r} runs VM case {run.mode}/{case}, which the registry marks as a "
                    f"{by_id[case].kind} case; those stay opt-in, so no job may run one"))
        if not builders & set(definitions.dependency_closure(run.job)):
            problems.append(_definitions_problem(
                f"job {run.job!r} boots a VM guest but depends on no job that composes the VM runtime "
                "(scripts/runtime_components.py compose-fault)"))
        elif fault_mutator_required((run.mode,), vm_closure(registry, run.mode, run.cases)) \
                and not complete & set(definitions.dependency_closure(run.job)):
            problems.append(_definitions_problem(
                f"job {run.job!r} runs the fault Mutator but depends on no complete fault composition "
                "(scripts/runtime_components.py compose-fault without --without-mutator)"))
    for mode, declared_cases in registry.items():
        for case in declared_cases:
            if case.kind != ACCEPTANCE:
                continue
            selecting = owners.get((mode, case.case_id), [])
            if not selecting:
                problems.append(Problem(
                    REGISTRY_FILE, f"acceptance VM case {mode}/{case.case_id} is selected by no VM job"))
            elif len(selecting) > 1:
                problems.append(_definitions_problem(
                    f"acceptance VM case {mode}/{case.case_id} is selected by {len(selecting)} VM jobs "
                    f"({', '.join(selecting)}); each case belongs to exactly one"))
    return problems


def _repository_app_case_problems(tree: Tree, registry: Registry) -> list[Problem]:
    """SeedDesk's own VM cases must not launch apps that exist only in asset repositories: a
    composed gate tree holds those apps, but SeedDesk alone does not after an app moves out of
    `apps/`.
    """

    only = repository_only_apps(tree)
    problems: list[Problem] = []
    for mode, declared_cases in registry.items():
        for case in declared_cases:
            for app in case.applications or ():
                if app in only:
                    problems.append(Problem(REGISTRY_FILE, (
                        f"VM case {mode}/{case.case_id} launches {app}, an app of asset repository {only[app]}; "
                        "SeedDesk's own VM cases launch only SeedDesk's own apps, because SeedDesk depends on no "
                        "asset repository")))
    return problems


def _python_problems(files: Mapping[str, object], jobs: Declared) -> list[Problem]:
    """Every test module discoverable under SeedDesk's mandatory roots is in
    a job, and every pattern a job gives matches a module."""

    problems: list[Problem] = []
    candidates: dict[str, list[str]] = {}
    covered: set[str] = set()
    for run in jobs.python_runs:
        if run.start_directory not in candidates:
            candidates[run.start_directory] = discoverable_modules(files, run.start_directory)
        for pattern in run.patterns:
            found = matching(candidates[run.start_directory], pattern)
            if not found:
                problems.append(_definitions_problem(
                    f"job {run.job!r} runs the Python test modules {pattern!r} below "
                    f"{run.start_directory or 'the top of the tree'}, and no module matches"))
            covered.update(found)
    for root in MANDATORY_PYTHON_TEST_ROOTS:
        for path in matching(discoverable_modules(files, root), PYTHON_LANE_PATTERN):
            if path not in covered:
                problems.append(Problem(path, f"Python test module {path} is in no job"))
    return problems


def _module_name(path: str, start: str) -> str:

    relative = PurePosixPath(path).relative_to(start) if start else PurePosixPath(path)
    return ".".join(relative.with_suffix("").parts)


# What `scripts/checkpoint_unittest.py --share` accepts.
PYTHON_SHARE = re.compile(r"(?P<module>[A-Za-z_][\w.]*):(?P<index>[1-9][0-9]*)/(?P<count>[1-9][0-9]*)\Z")


def _python_share_problems(files: Mapping[str, object], jobs: Declared) -> list[Problem]:
    """A module split into N shares must have N jobs holding shares 1..N (one each) and no job
    running it whole. Share membership is a fixed hash of test id, so counts alone guarantee
    coverage.
    """

    problems: list[Problem] = []
    candidates: dict[str, list[str]] = {}
    # module path -> each run that discovers it, with the share it holds or None
    holders: dict[str, list[tuple[str, tuple[int, int] | None]]] = {}
    for run in jobs.python_runs:
        if run.start_directory not in candidates:
            candidates[run.start_directory] = discoverable_modules(files, run.start_directory)
        modules = {
            _module_name(path, run.start_directory): path
            for pattern in run.patterns for path in matching(candidates[run.start_directory], pattern)
        }
        held: dict[str, tuple[int, int]] = {}
        for text in run.shares:
            match = PYTHON_SHARE.match(text)
            if match is None or not 2 <= int(match["count"]) or int(match["index"]) > int(match["count"]):
                problems.append(_definitions_problem(
                    f"job {run.job!r} names --share {text}, which is not MODULE:K/N with 1 <= K <= N and N >= 2"))
                continue
            if match["module"] not in modules:
                problems.append(_definitions_problem(
                    f"job {run.job!r} names --share {text}, but none of its patterns selects a module "
                    f"{match['module']!r} below {run.start_directory or 'the top of the tree'}"))
                continue
            if match["module"] in held:
                problems.append(_definitions_problem(
                    f"job {run.job!r} names more than one share of {match['module']}"))
                continue
            held[match["module"]] = (int(match["index"]), int(match["count"]))
        for name, path in modules.items():
            holders.setdefault(path, []).append((run.job, held.get(name)))
    for path, held in holders.items():
        shares = [(job, share) for job, share in held if share is not None]
        if not shares:
            continue
        whole = [job for job, share in held if share is None]
        if whole:
            problems.append(Problem(path, f"{path} is split into shares, and {', '.join(whole)} runs it whole besides"))
        counts = sorted({count for _, (_, count) in shares})
        if len(counts) > 1:
            problems.append(Problem(path, (
                f"{path} is split into shares of different counts ({', '.join(map(str, counts))}); every job "
                "holding a share of it must divide it the same way")))
            continue
        count = counts[0]
        by_index: dict[int, list[str]] = {}
        for job, (index, _) in shares:
            by_index.setdefault(index, []).append(job)
        for index in range(1, count + 1):
            holding = by_index.get(index, [])
            if not holding:
                problems.append(Problem(path, (
                    f"{path} is split into {count} shares, and no job runs share {index}, so its tests run nowhere")))
            elif len(holding) > 1:
                problems.append(Problem(path, (
                    f"share {index}/{count} of {path} is run by {len(holding)} jobs ({', '.join(holding)}); "
                    "each share runs in exactly one")))
    return problems


@dataclass(frozen=True)
class RustTestTarget:
    kind: str
    name: str
    path: str
    harness: bool = True


def rust_test_targets(package: RustPackage, document: dict, files: Mapping[str, object]) -> tuple[RustTestTarget, ...]:
    """Cargo targets enabled for testing: lib, bins, integration tests, and examples/benches with
    `test=true`. Explicit entries override discovered names and paths (including `test=false`);
    feature requirements are ignored.
    """

    directory = directory_of(package.manifest)

    def path(relative: str) -> str:
        return os.path.normpath(os.path.join(directory, relative))

    settings = document.get("package", {})
    default_auto = settings.get("edition", "2015") != "2015" or not any(
        key in document for key in ("lib", "bin", "test", "bench", "example"))
    targets: list[RustTestTarget] = []
    library = document.get("lib")
    if isinstance(library, dict) or settings.get("autolib", True) is not False:
        library = library if isinstance(library, dict) else {}
        root = path(library.get("path", "src/lib.rs"))
        if library.get("test") is not False and root in files:
            targets.append(RustTestTarget("lib", library.get("name", package.name.replace("-", "_")), root,
                                          library.get("harness") is not False))
    for kind, below, switch, default_test in (("bin", "src/bin", "autobins", True),
                                             ("test", "tests", "autotests", True),
                                             ("example", "examples", "autoexamples", False),
                                             ("bench", "benches", "autobenches", False)):
        inferred: dict[str, str] = {}
        if kind == "bin" and path("src/main.rs") in files:
            inferred[package.name] = path("src/main.rs")
        prefix = path(below) + "/"
        for source in sorted(files):
            if not source.startswith(prefix):
                continue
            relative = source[len(prefix):].split("/")
            if len(relative) == 1 and source.endswith(".rs"):
                inferred[PurePosixPath(source).stem] = source
            elif len(relative) == 2 and relative[1] == "main.rs":
                inferred[relative[0]] = source
        entries = document.get(kind, [])
        entries = entries if isinstance(entries, list) else []
        explicit_names: set[str] = set()
        explicit_paths: set[str] = set()
        for entry in entries:
            if not isinstance(entry, dict) or not isinstance(entry.get("name"), str):
                continue
            name = entry["name"]
            root = path(entry["path"]) if isinstance(entry.get("path"), str) else inferred.get(name)
            if root is None and kind == "bin" and len(entries) == 1 and path("src/main.rs") in files:
                root = path("src/main.rs")
            explicit_names.add(name)
            if root is not None:
                explicit_paths.add(root)
                if entry.get("test", default_test) is True and root in files:
                    targets.append(RustTestTarget(kind, name, root, entry.get("harness") is not False))
        if default_test and settings.get(switch, default_auto) is not False:
            targets.extend(RustTestTarget(kind, name, root) for name, root in inferred.items()
                           if name not in explicit_names and root not in explicit_paths)
    return tuple(targets)


def _cargo_tests_target(run: CargoRun, package: RustPackage, target: RustTestTarget) -> bool:

    arguments = list(run.arguments[:run.arguments.index("--")] if "--" in run.arguments else run.arguments)
    if run.command != "test" or "--doc" in arguments or "--no-run" in arguments:
        return False
    if run.packages:
        if not any(fnmatchcase(package.name, name) for name in run.packages):
            return False
    else:
        manifest = run.manifest or (f"{run.app_directory}/Cargo.toml" if run.app_directory else "Cargo.toml")
        if package.manifest != manifest:
            return False
    # Target filters are additive. --tests includes library and binary unit tests.
    selections = [(kind, pattern) for option, kind in (("--bin", "bin"), ("--test", "test"),
                                                     ("--example", "example"), ("--bench", "bench"))
                  for pattern in _values(arguments, option)]
    selections += [(kind, word.split("=", 1)[1]) for word in arguments
                   for option, kind in (("--bin", "bin"), ("--test", "test"),
                                        ("--example", "example"), ("--bench", "bench"))
                   if word.startswith(option + "=")]
    flags = set(arguments) & {"--lib", "--bins", "--tests", "--examples", "--benches", "--all-targets"}
    if not selections and not flags:
        return True
    return ("--all-targets" in flags or target.kind in ("lib", "bin", "test") and "--tests" in flags
            or target.kind == "lib" and "--lib" in flags
            or target.kind == "bin" and "--bins" in flags
            or target.kind == "example" and "--examples" in flags
            or target.kind == "bench" and "--benches" in flags
            or any(target.kind == kind and fnmatchcase(target.name, pattern) for kind, pattern in selections))


def _rust_target_problems(definitions: Definitions, tree: Tree, jobs: Declared,
                          packages: list[RustPackage]) -> list[Problem]:
    """Every test program with mandatory tests is selected by a tests job."""

    import check_identity

    files = tree.files()
    exclusions_file = "config/test-exclusions.json"
    excluded: set[tuple[str, str]] = set()
    if exclusions_file in files:
        try:
            document = json.loads(tree.read(exclusions_file))
            if document["schema"] != 1 or not isinstance(document["rust_ignored"], list):
                raise ValueError("expected schema 1 and rust_ignored")
            excluded = {(entry["path"], entry["function"]) for entry in document["rust_ignored"]}
        except (ValueError, TypeError, KeyError) as error:
            return [Problem(exclusions_file, f"Rust participation exclusions could not be read: {error}")]
    selected = {(run.package, run.kind, run.name) for run in jobs.rust_runs
                if definitions.by_id[run.job].kind == "tests"}
    cargo_tests = [run for run in jobs.cargo_runs if definitions.by_id[run.job].kind == "tests"]
    sources: dict[str, str | None] = {}
    workloads: dict[str, set[str]] = {}

    def read(path: str) -> str | None:
        if path not in sources:
            sources[path] = tree.read(path).decode("utf-8") if path in files else None
        return sources[path]

    problems: list[Problem] = []

    def workload_selectors(directory: str) -> set[str]:
        if directory not in workloads:
            path = f"{directory}/{app_workloads.APP_WORKLOADS}"
            workloads[directory] = set()
            if path in files:
                try:
                    document = json.loads(tree.read(path))
                    if not isinstance(document, dict) or not isinstance(document.get("cases"), list):
                        raise ValueError("expected a cases list")
                    # The app's own check validates the full declaration. Here
                    # only its exact test selectors can exempt ignored tests.
                    workloads[directory] = {
                        case["test"] for case in document["cases"]
                        if isinstance(case, dict)
                        and case.get("package") == app_workloads.app_package(application_named_by(directory))
                        and isinstance(case.get("test"), str)
                        and all(part.isidentifier() for part in case["test"].split("::"))}
                except (ValueError, TypeError) as error:
                    problems.append(Problem(path, f"App workload inventory could not be read: {error}"))
        return workloads[directory]

    manifests = tree.read_many(package.manifest for package in packages)
    for package in packages:
        document = tomllib.loads(manifests[package.manifest].decode("utf-8"))
        for target in rust_test_targets(package, document, files):
            if (package.name, target.kind, target.name) in selected or any(
                    _cargo_tests_target(run, package, target) for run in cargo_tests):
                continue
            modules = check_identity.rust_module_paths((target.path,), read)
            checks = [check for path, names in modules.items() for name in names
                      for check in check_identity.rust_checks(path, read(path), package=package.name,
                                                             tier="root", container=f"{target.kind}:{target.name}",
                                                             module=name)]
            repository_app = app_directory_of(package.manifest) if package.manifest.startswith(
                "app-repositories/") else None
            # Empty libtest programs cannot run a test. An ignored function
            # exempts its target only when every test is declared in the inventory.
            if target.harness and all(
                    check.excluded is not None and (
                        check.selector in workload_selectors(repository_app) if repository_app else
                        (check.source_path, check.selector.rsplit("::", 1)[-1]) in excluded)
                    for check in checks):
                continue
            remedy = (f"; for ignored workloads, declare every exact test selector in "
                      f"{repository_app}/{app_workloads.APP_WORKLOADS}") if repository_app else ""
            problems.append(Problem(
                target.path, f"Rust test target {target.kind}:{target.name} of package {package.name!r} has tests, "
                "but no tests job runs it; add a job selecting "
                f"scripts/test_job_rust.py run --package {package.name} --target {target.kind}:{target.name}{remedy}"))
    return problems


def _rust_problems(
    definitions: Definitions, jobs: Declared, packages: list[RustPackage], apps: Mapping[str, str] | None = None,
) -> list[Problem]:
    """Each test run uses its build dependency's record, shared tests use a
    shared build, and a binary split by module leaves nothing out."""

    problems: list[Problem] = []
    # `cargo fmt` without `-p` formats the package its manifest declares.
    by_manifest = {package.manifest: package.name for package in packages}
    formatted = {
        package
        for run in jobs.cargo_runs if run.command == "fmt"
        for package in (run.packages or (by_manifest.get(run.manifest or "Cargo.toml", ""),))
    }
    doctested = {package for run in jobs.cargo_runs if run.command == "test" and "--doc" in run.arguments
                 for package in run.packages}
    clippied = {
        package
        for run in jobs.cargo_runs if run.command == "clippy"
        for package in (run.packages or (by_manifest.get(run.manifest or "Cargo.toml", ""),))
    }
    for package in packages:
        if package.name not in formatted:
            problems.append(Problem(
                package.manifest, f"no job checks the formatting of Rust package {package.name!r}"))
        if package.family == "shared" and package.name not in doctested:
            problems.append(Problem(
                package.manifest, f"no job runs the documentation tests of shared app crate {package.name!r}"))
        if package.family == "shared" and package.name not in clippied:
            problems.append(Problem(
                package.manifest, f"no job runs Clippy over shared app crate {package.name!r}"))
        if package.family == "root" and not lies_under(package.manifest, "root") and package.name not in clippied:
            problems.append(Problem(
                package.manifest, f"no job runs Clippy over Rust package {package.name!r}"))

    writers: dict[str, list[str]] = {}
    for build in jobs.rust_builds:
        writers.setdefault(build.record, []).append(build.job)
    for record, building in writers.items():
        if len(building) > 1:
            problems.append(_definitions_problem(
                f"record {record!r} is written by {len(building)} build jobs ({', '.join(building)}); "
                "each record has one"))
    by_name = {package.name: package for package in packages}
    for build in jobs.rust_builds:
        if build.shared is not None and build.shared not in by_name:
            problems.append(_definitions_problem(
                f"job {build.job!r} builds the tests of {build.shared!r} in every app graph, but the tree declares "
                "no Rust package of that name"))
    app_records = {build.record: build for build in jobs.rust_builds if build.app is not None}
    for run in jobs.rust_runs:
        owner = app_records.get(run.record)
        package = by_name.get(run.package)
        if owner is not None and package is not None \
                and not lies_under(package.manifest, app_path(apps or {}, owner.app)):
            problems.append(Problem(
                definitions.source(run.job),
                f"job {run.job!r} runs the tests of {run.package!r} from app {owner.app}'s record; a crate the apps "
                "share has its tests run once in every distinct app graph by a shared build "
                f"(scripts/test_job_rust.py build --shared {run.package}), never once per app"))
    for run in jobs.rust_runs:
        building = writers.get(run.record)
        if not building:
            problems.append(_definitions_problem(
                f"job {run.job!r} runs test executables from record {run.record!r}, which no job builds"))
        elif not set(building) & set(definitions.dependency_closure(run.job)):
            problems.append(_definitions_problem(
                f"job {run.job!r} runs test executables from record {run.record!r} but does not depend on "
                f"{building[0]!r}, which builds them"))

    by_binary: dict[tuple[str, str, str, str], list[RustRun]] = {}
    for run in jobs.rust_runs:
        by_binary.setdefault((run.record, run.package, run.kind, run.name), []).append(run)
    for (record, package, kind, name), runs in by_binary.items():
        binary = f"{kind} target {name!r} of {package!r} (record {record!r})"
        whole = [run.job for run in runs if not run.modules and not run.excepted]
        if len(runs) == 1:
            if not whole:
                problems.append(_definitions_problem(
                    f"job {runs[0].job!r} runs only part of the {binary}, and no other job runs the rest"))
            continue
        if whole:
            problems.append(_definitions_problem(
                f"the {binary} is run whole by {', '.join(whole)} and again by other jobs"))
            continue
        selected: dict[str, list[str]] = {}
        for run in runs:
            for module in run.modules:
                selected.setdefault(module, []).append(run.job)
        for module, selecting in selected.items():
            if len(selecting) > 1:
                problems.append(_definitions_problem(
                    f"module {module!r} of the {binary} is selected by {len(selecting)} jobs "
                    f"({', '.join(selecting)})"))
        rest = [run for run in runs if run.excepted]
        if len(rest) != 1:
            problems.append(_definitions_problem(
                f"the {binary} is split by module, so exactly one job must run the rest with "
                f"--except-module; {len(rest)} do"))
            continue
        remainder = rest[0]
        if remainder.modules:
            problems.append(_definitions_problem(
                f"job {remainder.job!r} both selects and excepts modules of the {binary}"))
        for module in sorted(set(remainder.excepted) - set(selected)):
            problems.append(_definitions_problem(
                f"job {remainder.job!r} leaves module {module!r} of the {binary} to another job, "
                "but no job selects it"))
        for module in sorted(set(selected) - set(remainder.excepted)):
            problems.append(_definitions_problem(
                f"module {module!r} of the {binary} is run by {selected[module][0]!r} and again by "
                f"{remainder.job!r}, which does not except it"))
    return problems


def _app_problems(
    definitions: Definitions, tree: Tree, jobs: Declared, packages: list[RustPackage]
) -> list[Problem]:
    """Ensures repository apps have lockfile, lint, payload probe, and `scripts/app_checks.py`
    checks, with unit builds matching `standard_jobs` (same list as `make unit`). Solo shared-crate
    tests must use that crate's shared build across every distinct app graph, never the app's own
    build.
    """

    files = tree.files()
    problems: list[Problem] = []
    checked = {run.manifest for run in jobs.osv_runs}
    linted = {run.app_directory for run in jobs.cargo_runs if run.command == "clippy" and run.app_directory}
    probed = {probe.app for probe in jobs.app_probes}
    for probe in jobs.app_probes:
        build = definitions.by_id[probe.job]
        if not build.built_when_needed:
            continue
        directory = app_path(repository_apps(files), probe.app)
        checkers = {job.id for job in definitions.jobs if job.checks_inputs_of == build.id}
        if not any(run.job in checkers and run.app_directory == directory
                   and run.command == "production-check" and not run.arguments
                   for run in jobs.cargo_runs):
            problems.append(Problem(
                definitions.source(build.id),
                f"job {build.id!r} builds app {probe.app}'s payload only where needed, but no job checking "
                "its inputs runs that app's production-check goal"))
    own_checks = {check.directory for check in jobs.app_checks}
    apps = repository_apps(files)
    declarations = tree.read_many(
        path for path in (app_path(apps, app, DEFINITIONS_FILE) for app in apps) if path in files)
    shared_builds = {build.shared for build in jobs.rust_builds if build.shared is not None}
    for app in apps:
        directory = app_path(apps, app)
        manifest = f"{directory}/Cargo.toml"
        if manifest not in checked:
            problems.append(Problem(
                manifest, f"no job checks the lockfile of app {app} against public advisories "
                f"(scripts/dependency_security.py --manifest {manifest})"))
        if directory not in linted:
            problems.append(Problem(manifest, f"no job runs Clippy over app {app}"))
        if app not in probed:
            problems.append(Problem(
                f"{directory}/{APP_MANIFEST}", f"no job builds the release payload of app {app} and probes "
                f"its build identity (scripts/test_job_apps.py probe {app})"))
        if directory not in own_checks:
            problems.append(Problem(
                f"{directory}/{APP_MANIFEST}", f"no job checks what SeedDesk requires of app {app} on its own "
                f"(scripts/app_checks.py {directory})"))
        own = {package.name for package in packages if lies_under(package.manifest, directory)}
        for build in jobs.rust_builds:
            if build.app != app:
                continue
            for invocation in build.invocations:
                words = invocation.split()
                if len(words) == 2 and words[0] == "-p" and words[1] not in own:
                    problems.append(Problem(
                        definitions.source(build.job),
                        f"job {build.job!r} compiles `cargo test {invocation}` in app {app}'s graph; a crate the "
                        "apps share has its tests compiled once in every distinct app graph by a shared build "
                        f"(scripts/test_job_rust.py build --shared {words[1]}), never once per app"))
        path = app_path(apps, app, DEFINITIONS_FILE)
        try:
            document = json.loads(declarations[path]) if path in declarations else None
        except (UnicodeDecodeError, ValueError):
            # Reading the definitions reports a malformed file.
            document = None
        declaration = document.get(STANDARD_FIELD) if isinstance(document, dict) else None
        for crate in crates_left_to_shared_builds(declaration):
            if crate not in shared_builds:
                problems.append(Problem(
                    path, f"{path} declares the unit invocation `-p {crate}`, which app {app}'s own test build "
                    "leaves to the crate's shared build, but no job builds its tests in the apps' graphs "
                    f"(scripts/test_job_rust.py build --shared {crate})"))
    return problems


# The root workspace components `scripts/release-builds.py --component` builds;
# every runtime composes each one.
RUNTIME_COMPONENTS = ("root", "desktop", "renderer", "mutator", "merge-manager")


def _runtime_problems(definitions: Definitions, jobs: Declared, apps: Mapping[str, str]) -> list[Problem]:
    """Release runtime compositions must depend on every component, X server, and app payload build
    (omissions risk reusing stale checkout artifacts) and on no fault build (handed-over gate
    outputs never read fault executables). VM runtime compositions must depend on a release
    composition and the checked builds publishing fault executables.
    """

    from runtime_components import FAULT_EXECUTABLES

    problems: list[Problem] = []
    for publication in jobs.fault_publications:
        # The publication reads the record its own job's build wrote.
        if publication.build != publication.job:
            problems.append(_definitions_problem(
                f"job {publication.job!r} publishes the fault executables of {publication.build!r}; a checked "
                "build publishes only its own (scripts/runtime_components.py fault)"))
    for composition in jobs.runtime_builds:
        # A job may build a component itself before it composes.
        closure = {composition, *definitions.dependency_closure(composition)}
        for component in RUNTIME_COMPONENTS:
            if not any(build.job in closure for build in jobs.component_builds if build.component == component):
                problems.append(_definitions_problem(
                    f"job {composition!r} composes the release runtime but depends on no job that builds its "
                    f"{component} component (scripts/release-builds.py --component {component})"))
        for publication in jobs.fault_publications:
            if publication.job in closure:
                problems.append(_definitions_problem(
                    f"job {composition!r} composes the release runtime a gate hands over but depends on "
                    f"{publication.job!r}, which publishes fault executables no hand-over reads; the VM runtime "
                    "lays them over it (scripts/runtime_components.py compose-fault)"))
        if not closure.intersection(jobs.x_server_builds):
            problems.append(_definitions_problem(
                f"job {composition!r} composes the release runtime but depends on no job that builds the X "
                "server (scripts/xwayland_server.py build)"))
        probed = {probe.app for probe in jobs.app_probes if probe.job in closure}
        for app in apps:
            if app not in probed:
                problems.append(Problem(
                    app_path(apps, app, APP_MANIFEST),
                    f"job {composition!r} composes the release runtime but depends on no job that builds app "
                    f"{app}'s release payload (scripts/test_job_apps.py probe {app})"))
    problems.extend(_production_check_problems(definitions, jobs))
    for composition in jobs.fault_runtime_builds:
        closure = {composition, *definitions.dependency_closure(composition)}
        if not closure.intersection(jobs.runtime_builds):
            problems.append(_definitions_problem(
                f"job {composition!r} composes the VM runtime but depends on no job that composes the release "
                "runtime it lays the fault executables over (scripts/runtime_components.py compose)"))
        # Every fault build the definitions declare: the runtime's own
        # definition test holds the tree to declaring all of them.
        published = {publication.build for publication in jobs.fault_publications if publication.job in closure}
        for build in FAULT_EXECUTABLES:
            if build == "build-rust-mutator-fault" and composition in jobs.fault_runtime_without_mutator:
                continue
            if build in definitions.by_id and build not in published:
                problems.append(_definitions_problem(
                    f"job {composition!r} composes the VM runtime but depends on no job that publishes the fault "
                    f"executables {', '.join(FAULT_EXECUTABLES[build].names)} "
                    f"(scripts/runtime_components.py fault {build})"))
    return problems


def _production_check_problems(definitions: Definitions, jobs: Declared) -> list[Problem]:
    """A `built_when_needed` component build delegates source compile checking to the job checking
    its inputs, which must run `scripts/production_check.py` for that component and nothing else.
    Production checks may stand only beside their own component's build.
    """

    problems: list[Problem] = []
    checks: dict[str, list[ProductionCheck]] = {}
    for check in jobs.production_checks:
        checks.setdefault(check.job, []).append(check)
    built = {build.job: build.component for build in jobs.component_builds}
    for job in definitions.jobs:
        component = built.get(job.id)
        if not job.built_when_needed or component is None:
            continue
        checkers = [checker for checker in definitions.jobs if checker.checks_inputs_of == job.id]
        if not any(check.component == component for checker in checkers for check in checks.get(checker.id, ())):
            problems.append(_definitions_problem(
                f"job {job.id!r} builds the {component} component only where its outputs are needed, but no job "
                f"that checks its inputs runs scripts/production_check.py {component}"))
    for identifier, found in checks.items():
        job = definitions.by_id[identifier]
        target = job.checks_inputs_of
        components = sorted({check.component for check in found})
        if target is None or built.get(target) is None or components != [built[target]]:
            problems.append(_definitions_problem(
                f"job {identifier!r} checks the production configuration of {', '.join(components)}; it must "
                "check exactly the inputs of the job that builds that component (checks_inputs_of)"))
    return problems


def _group_problems(definitions: Definitions, jobs: Declared) -> list[Problem]:
    families = {
        # A check of another job's inputs is reached wherever that job is,
        # so no group names it (`Job.checks_inputs_of`).
        "all": {job.id for job in definitions.jobs if job.checks_inputs_of is None},
        "vm": {job.id for job in definitions.jobs if job.kind == "vm"},
        # A share of a split tests job is reached through the job, like a check.
        "python-tests": {run.job for run in jobs.python_runs} - {
            job.id for job in definitions.jobs if job.checks_inputs_of is not None},
        "rust-tests": {run.job for run in jobs.rust_runs} | {build.job for build in jobs.rust_builds},
    }
    problems: list[Problem] = []
    for name, family in FAMILY_GROUPS.items():
        if name not in definitions.groups:
            continue
        members = set(definitions.groups[name])
        missing = sorted(families[name] - members, key=lambda job: definitions.by_id[job].index)
        extra = sorted(members - families[name], key=lambda job: definitions.by_id[job].index)
        if missing:
            problems.append(_definitions_problem(
                f"group {name!r} must hold {family}; it misses {', '.join(missing)}"))
        if extra:
            problems.append(_definitions_problem(
                f"group {name!r} must hold only {family}; it also holds {', '.join(extra)}"))
    return problems


# Groups joined by each app's `apps/<id>/TestJobDefinitions.json` so SeedDesk files never name apps
# (covering app families and per-crate path-dependency reachability). Ensures apps neither omit nor
# falsely join a crate's groups—a stale mapping no single file reveals.
APP_FAMILY_GROUPS = {
    "app-payloads": "every app's release payload build",
    "builtin-app-payloads": "SeedDesk's own app payload builds, without asset repositories",
    "app-test-builds": "every app's build of its test executables",
    "app-advisories": "every app's advisory check",
    "app-clippy": "every app's Clippy run",
    "app-checks": "every app's check of what SeedDesk requires of it on its own",
}
CONSUMER_GROUPS = (
    "app-payloads-using-",
    "app-test-builds-using-",
)
# Crate tests run once per distinct app dependency graph via the root's shared build and its
# recorded runs. No app joins this group; apps reaching the crate instead name its runs in
# `Cargo.toml` and `Cargo.lock`.
SHARED_TESTS_GROUP = "app-tests-of-"
# The files of an app that decide which graph of a crate it builds.
GRAPH_FILES = ("Cargo.toml", "Cargo.lock")
# For crate files whose behavior app tests observe: every reaching app owes all its test runs
# (auto-joined via `app_job_template` `uses`, no opt-in) plus any Clippy/format job compiling those
# files.
EXERCISING_GROUP = "app-checks-exercising-"
EXERCISING_KINDS = frozenset({"tests", "check", "format"})


def shared_test_jobs(jobs: Declared) -> dict[str, tuple[set[str], set[str]]]:
    """For every shared crate a `--shared` build compiles, that build and the
    jobs that run what it records."""

    found: dict[str, tuple[set[str], set[str]]] = {}
    for build in jobs.rust_builds:
        if build.shared is not None:
            builds, runs = found.setdefault(build.shared, (set(), set()))
            builds.add(build.job)
            runs.update(run.job for run in jobs.rust_runs if run.record == build.record)
    return found


def _consumer_problems(
    definitions: Definitions, jobs: Declared, packages: list[RustPackage], apps: Mapping[str, str]
) -> list[Problem]:
    by_name = {package.name: package for package in packages}
    users_of = package_users(packages, apps)
    probes = {probe.app: probe.job for probe in jobs.app_probes}
    builds = {build.app: build for build in jobs.rust_builds if build.app}
    advisories = {run.manifest: run.job for run in jobs.osv_runs}
    linted = {run.app_directory: run.job for run in jobs.cargo_runs if run.command == "clippy" and run.app_directory}
    own_checks = {check.directory: check.job for check in jobs.app_checks}
    expected: dict[str, dict[str, set[str]]] = {name: {} for name in APP_FAMILY_GROUPS}
    reasons: dict[str, str] = dict(APP_FAMILY_GROUPS)
    for app in apps:
        for name, job in (
            ("app-payloads", probes.get(app)),
            ("builtin-app-payloads", probes.get(app) if repository_of(app_path(apps, app)) is None else None),
            ("app-test-builds", builds[app].job if app in builds else None),
            ("app-advisories", advisories.get(app_path(apps, app, "Cargo.toml"))),
            ("app-clippy", linted.get(app_path(apps, app))),
            ("app-checks", own_checks.get(app_path(apps, app))),
        ):
            if job is not None:
                expected[name][app] = {job}

    shared = shared_test_jobs(jobs)
    crates = sorted({
        name[len(prefix):] for name in definitions.groups
        for prefix in (*CONSUMER_GROUPS, SHARED_TESTS_GROUP, EXERCISING_GROUP)
        if name.startswith(prefix)
    } | set(shared))
    problems: list[Problem] = []
    for crate in crates:
        if crate not in by_name:
            problems.append(_definitions_problem(
                f"groups for the users of {crate!r} name no Rust package the tree declares"))
            continue
        groups = {prefix: f"{prefix}{crate}" for prefix in CONSUMER_GROUPS}
        for name in groups.values():
            expected.setdefault(name, {})
            reasons[name] = f"its Cargo.toml reaches {crate!r}"
        users = set(users_of.get(crate, ()))
        exercising = f"{EXERCISING_GROUP}{crate}"
        for job in definitions.groups.get(exercising, ()):
            source = definitions.source(job)
            app = application_of(source)
            if definitions.by_id[job].kind not in EXERCISING_KINDS or app not in users:
                problems.append(Problem(
                    source, f"group '{exercising}' holds {job!r}, which is not a test, check or "
                    "formatting job of an app whose Cargo.toml reaches that crate"))
        if exercising in definitions.groups:
            members = set(definitions.groups[exercising])
            for app in sorted(users):
                build = builds.get(app)
                runs = [] if build is None else [run.job for run in jobs.rust_runs if run.record == build.record]
                missing = sorted(set(runs) - members, key=lambda job: definitions.by_id[job].index)
                if missing:
                    where = app_path(apps, app, DEFINITIONS_FILE)
                    problems.append(Problem(
                        where, f"{where} must add {', '.join(missing)} to group {exercising!r} (its Cargo.toml "
                        f"reaches {crate!r}, and its tests observe what that crate does); a change to the files "
                        "that name that group would never run them"))
        for app in sorted(users):
            build = builds.get(app)
            if app in probes:
                expected[groups["app-payloads-using-"]][app] = {probes[app]}
            if build is not None:
                expected[groups["app-test-builds-using-"]][app] = {build.job}
        own_tests = bool(_dependencies(by_name[crate].document, ("dev-dependencies",)))
        problems.extend(_shared_tests_group_problems(definitions, crate, shared.get(crate), bool(users) or own_tests))

    for name, by_app in expected.items():
        if name not in definitions.groups:
            # An app family nobody named yet, or a crate's group no app owes
            # a job, asks nothing of anyone.
            if by_app and name not in APP_FAMILY_GROUPS:
                problems.append(_definitions_problem(
                    f"group {name!r} is not defined, but {', '.join(sorted(by_app))} "
                    f"{'reaches' if len(by_app) == 1 else 'reach'} {reasons[name].rsplit(' ', 1)[-1]} "
                    "and must join it"))
            continue
        members = set(definitions.groups[name])
        wanted = set().union(*by_app.values()) if by_app else set()
        for app, owed in sorted(by_app.items()):
            missing = sorted(owed - members, key=lambda job: definitions.by_id[job].index)
            if missing:
                problems.append(Problem(
                    app_path(apps, app, DEFINITIONS_FILE),
                    f"{app_path(apps, app, DEFINITIONS_FILE)} must add {', '.join(missing)} to group {name!r} "
                    f"({reasons[name]}); a change to the files that name that group would never reach it"))
        for job in sorted(members - wanted, key=lambda job: definitions.by_id[job].index):
            problems.append(Problem(
                definitions.source(job),
                f"group {name!r} holds {job!r}, which "
                + (f"is not {APP_FAMILY_GROUPS[name]}" if name in APP_FAMILY_GROUPS
                   else "is not owed by an app whose Cargo.toml reaches that crate")))
    return problems


def _app_api_problems(definitions: Definitions, packages: list[RustPackage]) -> list[Problem]:
    """Enforces app isolation: `apps/<id>/` packages may path-depend only within their own directory
    and reach SeedDesk only through `app_api_crates` (`scripts/app_api.py`), keeping apps movable
    without hardcoding SeedDesk paths. SeedDesk's own packages use paths, never the app interface.
    """

    app_packages = [package for package in packages if package.family == "app"]
    if not app_packages:
        return []
    offered = definitions.app_api_crates
    if offered is None:
        return [_definitions_problem(
            f"{DEFINITIONS_FILE} must list in 'app_api_crates' the SeedDesk packages an app may depend on, "
            "because the tree holds repository apps")]
    by_name = {package.name: package for package in packages}
    problems: list[Problem] = []
    for crate in offered:
        if crate not in by_name:
            problems.append(_definitions_problem(
                f"'app_api_crates' lists {crate!r}, which names no Rust package the tree declares"))
        elif by_name[crate].family == "app":
            problems.append(_definitions_problem(
                f"'app_api_crates' lists {crate!r}, which is an app's own package rather than SeedDesk's"))
    interface = f'{{ version = "*", registry = "{app_api.REGISTRY}" }}'
    for package in packages:
        if package.family != "app":
            if package.interface:
                problems.append(Problem(package.manifest, (
                    f"{package.manifest} names {', '.join(package.interface)} from the app interface "
                    f"(registry {app_api.REGISTRY!r}), which only an app's build supplies; SeedDesk's own "
                    "packages name each other by path")))
            continue
        app = app_directory_of(package.manifest) or ""
        for directory in package.paths:
            if not lies_under(directory, app):
                problems.append(Problem(package.manifest, (
                    f"{package.manifest} depends on {directory} by its path, which says where something outside "
                    f"the app lies; an app takes a SeedDesk package from the app interface instead, as "
                    f"<name> = {interface}, and only one {DEFINITIONS_FILE} lists in 'app_api_crates'")))
        for crate in package.interface:
            if crate not in offered:
                problems.append(Problem(package.manifest, (
                    f"{package.manifest} depends on {crate!r}, which is not one of the SeedDesk packages "
                    f"an app may depend on; {DEFINITIONS_FILE} lists those in 'app_api_crates'")))
    return problems


def _shared_tests_group_problems(
    definitions: Definitions, crate: str, shared: tuple[set[str], set[str]] | None, reached: bool
) -> list[Problem]:
    """`@app-tests-of-<crate>` holds exactly the shared build of the crate's
    tests and the jobs that run what it records."""

    def order(job: str) -> int:
        return definitions.by_id[job].index

    name = f"{SHARED_TESTS_GROUP}{crate}"
    wanted = set() if shared is None else shared[0] | shared[1]
    problems: list[Problem] = []
    if shared is not None and not reached:
        problems.append(_definitions_problem(
            f"{', '.join(sorted(shared[0], key=order))} builds the tests of {crate!r} in every app graph that "
            "reaches it, but no app's Cargo.toml reaches it"))
    if name not in definitions.groups:
        if wanted:
            problems.append(_definitions_problem(
                f"group {name!r} is not defined, but {', '.join(sorted(wanted, key=order))} build or run the "
                f"tests of {crate!r} in the apps' graphs and must join it"))
        return problems
    members = set(definitions.groups[name])
    missing = sorted(wanted - members, key=order)
    if missing:
        problems.append(_definitions_problem(
            f"group {name!r} must hold every job that builds or runs the tests of {crate!r} in the apps' graphs; "
            f"it misses {', '.join(missing)}"))
    for job in sorted(members - wanted, key=order):
        problems.append(Problem(
            definitions.source(job),
            f"group {name!r} holds {job!r}, which neither builds nor runs the tests of {crate!r} in the apps' "
            f"graphs (scripts/test_job_rust.py build --shared {crate})"))
    return problems


def _shared_graph_problems(
    snapshot: Snapshot, jobs: Declared, packages: list[RustPackage], apps: Mapping[str, str]
) -> list[Problem]:
    """Every app reaching a shared-build crate (and no other) must name its shared test runs in its
    graph-deciding files. Changes there can diverge or converge app graphs, which only re-running
    the shared build detects.
    """

    definitions = snapshot.definitions
    files = snapshot.tree.files()
    users_of = package_users(packages, apps)
    problems: list[Problem] = []
    for crate, (_builds, runs) in sorted(shared_test_jobs(jobs).items()):
        users = set(users_of.get(crate, ()))
        for app in apps:
            for name in GRAPH_FILES:
                path = app_path(apps, app, name)
                entry = snapshot.entries.get(path)
                if path not in files or entry is None:
                    continue
                named = set(entry.names)
                if app in users:
                    missing = sorted(runs - named, key=lambda job: definitions.by_id[job].index)
                    if missing:
                        problems.append(Problem(
                            path, f"{path} must name {', '.join(missing)}: it decides which graph of {crate!r} "
                            f"app {app} builds, so a change to it runs that crate's tests again in every graph"))
                else:
                    stale = sorted(runs & named, key=lambda job: definitions.by_id[job].index)
                    if stale:
                        problems.append(Problem(
                            path, f"{path} names {', '.join(stale)}, but app {app}'s Cargo.toml does not reach "
                            f"{crate!r}"))
    return problems


# The group `src/lib.rs` names for every job that compiles the root library.
ROOT_LIBRARY_GROUP = "root-library"


def _root_library_problems(
    definitions: Definitions, jobs: Declared, packages: list[RustPackage]
) -> list[Problem]:
    """Checks the derivable subset of `@root-library` (Cargo feature/target flags like Mutator's
    disabled feature prevent full derivation, so other members are manual). Test builds/runs of
    packages requiring the root library and root component release builds definitely compile
    `src/lib.rs` and must be included.
    """

    if ROOT_LIBRARY_GROUP not in definitions.groups:
        return []
    library = root_library_packages(packages)
    runs = [run for run in jobs.rust_runs if run.package in library]
    writers = {build.record: build.job for build in jobs.rust_builds}
    required = {run.job for run in runs} | {build.job for build in jobs.component_builds}
    required |= {writers[run.record] for run in runs if run.record in writers}
    missing = sorted(required - set(definitions.groups[ROOT_LIBRARY_GROUP]),
                     key=lambda job: definitions.by_id[job].index)
    if not missing:
        return []
    return [_definitions_problem(
        f"group {ROOT_LIBRARY_GROUP!r} must hold every job that builds or runs test executables of a "
        f"package that compiles the root library ({', '.join(sorted(library))}), and every release build of "
        f"a root workspace runtime component; it misses {', '.join(missing)}")]


# Root workspace runtime component packages built alone with default features:
# `scripts/release-builds.py --component` selects root and merge-manager by `-p`
# (`COMPONENT_PACKAGES`), while desktop and mutator use their lane scripts.
RUNTIME_COMPONENT_PACKAGES = {
    "root": "seeddesk",
    "desktop": "seeddesk-desktop",
    "renderer": "seeddesk-renderer",
    "mutator": "seeddesk-mutator",
    "merge-manager": "seeddesk-merge-manager",
}


def release_manifests(tree: Tree, manifest: str) -> list[str]:
    """Local manifests compiled by a release build at `manifest` with default features, following
    dependencies and build-dependencies (optional ones only when enabled) and unifying features per
    Cargo. Reads only manifests; extra compiled files are declared by file entries.
    """

    documents = {}
    for path, data in tree.read_many(path for path in tree.files()
                                     if PurePosixPath(path).name == "Cargo.toml").items():
        try:
            documents[path] = tomllib.loads(data.decode("utf-8"))
        except (UnicodeDecodeError, tomllib.TOMLDecodeError):
            documents[path] = {}  # rust_packages reports malformed manifests.
    return _local_feature_manifests(documents, {manifest: {"default"}}, {}, RELEASE_DEPENDENCY_TABLES)


def _crate_roots(tree: Tree, manifest: str, executables: Iterable[str] = ()) -> list[str]:

    try:
        document = tomllib.loads(tree.read_many([manifest])[manifest].decode("utf-8"))
    except (KeyError, UnicodeDecodeError, tomllib.TOMLDecodeError):
        return [manifest]
    directory = directory_of(manifest)
    package = document.get("package", {}) if isinstance(document.get("package"), dict) else {}
    library = document.get("lib", {}) if isinstance(document.get("lib"), dict) else {}
    roots = [library.get("path") if isinstance(library.get("path"), str) else "src/lib.rs"]
    build = package.get("build", True)
    if isinstance(build, str):
        roots.append(build)
    elif build is not False:
        roots.append("build.rs")
    binaries = document.get("bin", [])
    wanted = set(executables)
    for binary in binaries if isinstance(binaries, list) else ():
        if isinstance(binary, dict) and binary.get("name") in wanted:
            path = binary.get("path")
            roots.append(path if isinstance(path, str)
                         else "src/main.rs" if binary["name"] == package.get("name") else f"src/bin/{binary['name']}.rs")
    if package.get("name") in wanted and not any(isinstance(binary, dict) and binary.get("name") == package["name"]
                                                 for binary in binaries if isinstance(binaries, list)):
        roots.append("src/main.rs")
    files = tree.files()
    return [manifest, *(path for path in (os.path.normpath(os.path.join(directory, root)) for root in roots)
                        if path in files)]


def _runtime_component_input_problems(snapshot: Snapshot, jobs: Declared, packages: list[RustPackage]) -> list[Problem]:
    """Every local package compiled by a runtime component's release build must name that build job
    in its crate-root file entries. The runtime store keys cached outputs only on those entries, so
    omissions risk serving stale pre-change executables.
    """

    from runtime_components import ROOT_WORKSPACE_COMPONENTS

    manifests = {package.name: package.manifest for package in packages}
    named = files_by_job(snapshot)
    problems: list[Problem] = []
    for build in jobs.component_builds:
        manifest = manifests.get(RUNTIME_COMPONENT_PACKAGES.get(build.component, ""))
        if manifest is None:
            continue
        reached = named.get(build.job, {})
        for current in release_manifests(snapshot.tree, manifest):
            executables = ROOT_WORKSPACE_COMPONENTS.get(build.job, ()) if current == manifest else ()
            for path in _crate_roots(snapshot.tree, current, executables):
                if path not in reached:
                    problems.append(Problem(
                        path, f"{path} must name {build.job}: the {build.component} runtime component's release "
                        f"build compiles {directory_of(current) or 'the root package'}, and the runtime component "
                        "store reuses that job's outputs by a key that covers only the files naming it"))
    return problems


# The module whose tests read SeedDesk's own third-party notices; each app's
# notices are its own check job's.
NOTICE_CHECK_MODULE = "tests/vm/test_third_party_notices.py"


def _notice_problems(snapshot: Snapshot, jobs: Declared) -> list[Problem]:
    """Every third-party notice input (lockfile, vendored source, font, data) must name its checker
    (`scripts/app_checks.py` for apps, `NOTICE_CHECK_MODULE` for SeedDesk). Otherwise undeclared
    licenses or unreadable notices pass their own gate and break unrelated later chats.
    """

    files = snapshot.tree.files()
    inputs = third_party_notices.tracked_inputs(files)
    if not inputs:
        return []
    candidates: dict[str, list[str]] = {}
    checkers: list[str] = []
    for run in jobs.python_runs:
        if run.start_directory not in candidates:
            candidates[run.start_directory] = discoverable_modules(files, run.start_directory)
        if run.job not in checkers and any(
                NOTICE_CHECK_MODULE in matching(candidates[run.start_directory], pattern)
                for pattern in run.patterns):
            checkers.append(run.job)
    own_checks: dict[str, list[str]] = {}
    for check in jobs.app_checks:
        own_checks.setdefault(check.directory, []).append(check.job)
    reached = files_by_job(snapshot)
    problems: list[Problem] = []
    for path, scope in sorted(inputs.items()):
        if application_named_by(scope) is not None and scope in own_checks:
            owners, by = own_checks[scope], f"the app's own check (scripts/app_checks.py {scope})"
        elif application_named_by(scope) is None and checkers:
            owners, by = checkers, NOTICE_CHECK_MODULE
        else:
            # Without the module or the app's check there is nothing to name;
            # the Python rule and the app rule report those.
            continue
        if not any(path in reached[job] for job in owners):
            problems.append(Problem(
                path, f"{path} is read into the {scope!r} third-party notices, so its entry must name "
                f"{' or '.join(map(repr, owners))}, which runs {by}; without it a change to the file passes its "
                "gate unchecked"))
    return problems


# The files of an app that decide what it claims beside other apps: its
# identity, title and file kinds, and its performance workloads' identifiers.
CLAIM_FILES = (APP_MANIFEST, "performance.json")


def _app_facing_problems(snapshot: Snapshot, jobs: Declared, apps: Mapping[str, str]) -> list[Problem]:
    """Ensures root jobs required in app files (shared crate test runs and `scripts/app_catalog.py
    validate`) belong to `app_facing_jobs`, since external-repo apps may reference nothing else.
    Also requires app claim files to trigger catalog comparison alongside the app's own check.
    """

    definitions = snapshot.definitions
    if not apps:
        return []
    if definitions.app_facing_jobs is None:
        return [_definitions_problem(
            f"{DEFINITIONS_FILE} must list in 'app_facing_jobs' the root jobs an app's files may name, because "
            "the tree holds repository apps")]
    facing = set(definitions.app_facing_jobs)
    required = sorted(
        {run for _builds, runs in shared_test_jobs(jobs).values() for run in runs} | set(jobs.app_comparisons),
        key=lambda job: definitions.by_id[job].index)
    problems = [
        _definitions_problem(
            f"'app_facing_jobs' must list {job!r}: apps' files are required to name it, so an app in another "
            "repository could not do without it")
        for job in required if job not in facing and definitions.source(job) == DEFINITIONS_FILE
    ]
    files = snapshot.tree.files()
    own_checks = {check.directory: check.job for check in jobs.app_checks}
    problems.extend(_app_participation_mapping_problems(snapshot, apps, own_checks))
    for app in apps:
        own = own_checks.get(app_path(apps, app))
        for name in CLAIM_FILES:
            path = app_path(apps, app, name)
            entry = snapshot.entries.get(path)
            if path not in files or entry is None:
                continue
            missing = [job for job in (own, *jobs.app_comparisons[:1]) if job is not None and job not in entry.names]
            if missing:
                problems.append(Problem(
                    path, f"{path} must name {', '.join(missing)}: it states what app {app} claims beside every "
                    "other app, which its own check and the comparison of every app hold"))
    return problems


def _app_participation_mapping_problems(snapshot, apps, own_checks):
    """Changing an app's own declarations always makes its own check pending."""
    problems = []
    for directory in apps.values():
        for name in ("test-capabilities.json", "test-exclusions.json"):
            path = directory + "/" + name
            entry = snapshot.entries.get(path)
            own = own_checks.get(directory)
            if path in snapshot.tree.files() and entry is not None and own is not None and own not in entry.names:
                problems.append(Problem(path, f"{path} must name {own}: its app's own check validates test participation"))
    return problems




def rust_identities(root: Path, declared_jobs: Declared) -> tuple[dict[str, set[str]], list[str]]:

    import rust_test_runtime
    from test_job_rust import (
        RustJobError, find_executables, listed_tests, read_record, registered_tests, select,
        test_environment,
    )

    covered: dict[str, set[str]] = {}
    problems: list[str] = []
    records: dict[str, dict] = {}
    for run in declared_jobs.rust_runs:
        try:
            if run.record not in records:
                records[run.record] = read_record(root, run.record)
            document = records[run.record]
            registered = None
            if run.test_list is not None:
                registered = registered_tests(root / run.test_list, run.kind, run.name)
            # A shared crate's record holds one executable per graph, each
            # running the same tests under the same identities.
            identities: set[str] = set()
            for _apps, executable in find_executables(document, run.package, run.kind, run.name):
                environment = test_environment(root, document, executable, "coverage")
                names = listed_tests(executable, environment)
                selection = select(names, list(run.modules), list(run.excepted), registered)
                prefix = rust_test_runtime.identity_prefix(environment)
                if prefix is None:
                    raise RustJobError("its executable has no check identity prefix")
                identities.update(prefix + name for name in (names if selection is None else selection))
        except RustJobError as error:
            problems.append(f"{run.job}: {error}")
            continue
        covered[run.job] = identities
    return covered, problems


def uncovered(
    root: Path, executed: Iterable[str], *, build: bool, report=print, registry: Registry | None = None,
) -> tuple[list[str], list[str]]:
    """Returns `(uncovered_identities, listing_problems)` for executed check identities no
    working-tree job covers. Reads Rust coverage from recorded build-job executables; with
    `build=True`, runs every Rust test build job first so each can be listed.
    """

    from test_job_model import WorkingTree, read_snapshot
    from test_job_runner import run_job

    definitions = read_snapshot(WorkingTree(root)).definitions
    if not definitions.jobs:
        return sorted(executed), ["TestJobDefinitions.json defines no job"]
    jobs = declared(definitions)
    if build:
        for rust_build in jobs.rust_builds:
            job = definitions.by_id[rust_build.job]
            report(f"Building {job.id} to list its test executables.")
            result = run_job(root, job)
            if not result.passed:
                return sorted(executed), [f"{result.message}; its log is {result.output_directory}"]
    covered_by: dict[str, set[str]] = {}
    rust, problems = rust_identities(root, jobs)
    for job_id, identities in rust.items():
        for identity in identities:
            covered_by.setdefault(identity, set()).add(job_id)
    try:
        cases = read_registry(root) if registry is None else registry
    except InventoryError as error:
        cases = {}
        problems.append(str(error))
    for vm in jobs.vm_runs:
        for case in vm_closure(cases, vm.mode, vm.cases):
            covered_by.setdefault(f"vm:{vm.mode}/{case}", set()).add(vm.job)
    patterns = [pattern for python in jobs.python_runs for pattern in python.patterns]

    def covering(identity: str) -> bool:
        if identity.startswith("harness:"):
            module = identity.removeprefix("harness:").split(".", 1)[0]
            return any(fnmatchcase(module + ".py", pattern) for pattern in patterns)
        return identity in covered_by

    return sorted(identity for identity in executed if not covering(identity)), problems


def coverage_report(executed: frozenset[str], missing: list[str], problems: list[str]) -> list[str]:
    tiers = Counter(identity.split(":", 1)[0] for identity in executed)
    uncovered_tiers = Counter(identity.split(":", 1)[0] for identity in missing)
    lines = [f"Could not list: {problem}" for problem in problems]
    for tier in sorted(tiers):
        lines.append(f"  {tier:8s} {tiers[tier] - uncovered_tiers[tier]:6d} of {tiers[tier]:6d} covered")
    if missing:
        lines.append(f"{len(missing)} executed check identities are covered by no job:")
        lines.extend(f"  {identity}" for identity in missing)
    else:
        lines.append("Every check identity the run executed belongs to at least one job.")
    return lines
