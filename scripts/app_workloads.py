"""
App-owned `#[ignore]` performance workloads in `performance.json` (keeping
`performance/catalog.json` app-free), read by `scripts/performance.py`, `scripts/app_checks.py`, and
`scripts/test_job_apps.py workloads`.
Paths are relative to the app directory and `scripts/app_api.py` shared-crate names so apps move
between `apps/` and asset repositories unedited.
"""

from __future__ import annotations

import json
from pathlib import Path, PurePosixPath

import app_api

APP_WORKLOADS = "performance.json"
APP_PACKAGE_PREFIX = "app:"
REQUIRED_FIELDS = frozenset({"id", "package", "test", "component", "units", "description", "sources", "tags"})
OPTIONAL_FIELDS = frozenset({"test_source", "shared_sources"})
# The reason every opt-in workload test is ignored for, as the runner finds it.
IGNORE_REASON = "opt-in performance workload"


class WorkloadError(ValueError):
    """An app's workload declaration is not one the runner can use."""


def app_package(app: str) -> str:

    return f"{APP_PACKAGE_PREFIX}{app}"


def _relative_path(value: object) -> bool:
    if not isinstance(value, str) or not value or "\0" in value:
        return False
    path = PurePosixPath(value)
    return not path.is_absolute() and path.as_posix() == value and all(
        part not in ("", ".", "..") for part in path.parts)


def _document(directory: Path) -> list | None:
    path = directory / APP_WORKLOADS
    if not path.is_file():
        return None
    try:
        document = json.loads(path.read_text(encoding="utf-8"))
    except (OSError, UnicodeDecodeError, ValueError) as error:
        raise WorkloadError(f"{path} is not readable JSON: {error}") from error
    if not isinstance(document, dict) or set(document) != {"cases"} or not isinstance(document["cases"], list):
        raise WorkloadError(f"{path} must hold one 'cases' list")
    return document["cases"]


def declared_identifiers(directory: Path) -> list[str]:
    """Read workload IDs in order for cross-app collision checks; full schema and path validation is
    deferred to `read` in the app's own job.
    """

    cases = _document(directory) or []
    identifiers = [case.get("id") if isinstance(case, dict) else None for case in cases]
    if not all(isinstance(identifier, str) and identifier for identifier in identifiers):
        raise WorkloadError(f"{directory / APP_WORKLOADS}: every workload needs an identifier")
    return identifiers


def _shared_directories(root: Path, path: Path) -> dict[str, Path]:
    try:
        return app_api.offered(root)
    except app_api.InterfaceError as error:
        raise WorkloadError(f"{path}: the shared crates a workload measures cannot be found: {error}") from error


def read(root: Path, directory: Path, app: str) -> list[dict]:

    path = directory / APP_WORKLOADS
    cases = _document(directory)
    if cases is None:
        return []
    package = app_package(app)
    identifiers: set[str] = set()
    shared: dict[str, Path] | None = None
    for case in cases:
        if not isinstance(case, dict) or case.get("kind") == "command" or case.get("package") != package:
            raise WorkloadError(f"{path} may only declare workloads of package {package}")
        missing = sorted(REQUIRED_FIELDS - set(case))
        unknown = sorted(set(case) - REQUIRED_FIELDS - OPTIONAL_FIELDS)
        if missing or unknown:
            raise WorkloadError(f"{path}: workload {case.get('id')!r} "
                                + (f"lacks {', '.join(missing)}" if missing else f"has unknown {', '.join(unknown)}"))
        identifier = case["id"]
        if not isinstance(identifier, str) or not identifier:
            raise WorkloadError(f"{path}: every workload needs an identifier")
        if identifier in identifiers:
            raise WorkloadError(f"{path} declares workload {identifier!r} twice")
        identifiers.add(identifier)
        test = case["test"]
        if not isinstance(test, str) or not all(part.isidentifier() for part in test.split("::")):
            raise WorkloadError(f"{path}: workload {identifier!r} must name its test as module::function")
        sources = case["sources"]
        own = [*sources, *([case["test_source"]] if "test_source" in case else [])] \
            if isinstance(sources, list) else None
        if own is None or not all(_relative_path(source) for source in own):
            raise WorkloadError(f"{path}: workload {identifier!r} must name its own sources by their paths "
                                "below the app's directory")
        for source in own:
            if not (directory / source).exists():
                raise WorkloadError(f"{path}: workload {identifier!r} has a missing source: {source} "
                                    "(its own sources are named by their paths below the app's directory)")
        crates = case.get("shared_sources", {})
        if not isinstance(crates, dict) or "shared_sources" in case and not crates or not all(
                isinstance(sources, list) and sources and all(_relative_path(source) for source in sources)
                for sources in crates.values()):
            raise WorkloadError(f"{path}: workload {identifier!r} must name each shared crate it measures "
                                "with the paths of its sources below that crate's directory")
        if crates and shared is None:
            shared = _shared_directories(root, path)
        for crate, sources in crates.items():
            if crate not in shared:
                raise WorkloadError(f"{path}: workload {identifier!r} measures {crate!r}, which is not a crate "
                                    "SeedDesk offers apps ('app_api_crates' in TestJobDefinitions.json)")
            for source in sources:
                if not (shared[crate] / source).exists():
                    raise WorkloadError(f"{path}: workload {identifier!r} has a missing source of {crate}: {source}")
    return list(cases)


def catalog_case(root: Path, app_path: str, case: dict) -> dict:

    shared = _shared_directories(root, Path(app_path) / APP_WORKLOADS) if case.get("shared_sources") else {}
    entry = {key: value for key, value in case.items() if key != "shared_sources"}
    entry["sources"] = [f"{app_path}/{source}" for source in case["sources"]] + [
        f"{shared[crate].relative_to(root).as_posix()}/{source}"
        for crate, sources in case.get("shared_sources", {}).items() for source in sources]
    if "test_source" in case:
        entry["test_source"] = f"{app_path}/{case['test_source']}"
    return entry
