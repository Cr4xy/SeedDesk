#!/usr/bin/env python3
"""
Detect when an unopened asset-repo clone was first built against a newer SeedDesk commit than HEAD
(via SDScheduler record-first-build; gate records and check history are not build proof, and
canonical tips are linear so first build suffices).
Advises merging canonical when app_api_crates or path-reached packages changed since merge-base,
failing open on missing evidence and never blocking gates.
"""

from __future__ import annotations

from collections.abc import Iterable, Mapping
from dataclasses import dataclass
import json
import os
from pathlib import Path, PurePosixPath
import subprocess
import sys
import tomllib

SCRIPTS = Path(__file__).resolve().parent
if os.fspath(SCRIPTS) not in sys.path:
    sys.path.insert(0, os.fspath(SCRIPTS))

import app_api  # noqa: E402
from gate_plan import BASE_BRANCH_ENVIRONMENT  # noqa: E402
import sdscheduler_client as sds  # noqa: E402
from test_job_model import CommitTree, ModelError, git  # noqa: E402

#: How many app-facing packages one finding names; the rest are counted.
MAX_NAMED = 4


@dataclass(frozen=True)
class Finding:
    """A clone commit first built against a SeedDesk commit HEAD lacks."""

    repository: str
    #: The clone's commit, which the gate composes.
    commit: str
    built_against: str
    #: The newest commit HEAD shares with `built_against`.
    shared: str
    #: What to merge: the base branch's tip when it holds `built_against`,
    #: otherwise `built_against` itself.
    merge: str
    #: The app-facing packages whose `Cargo.toml` changed on the way.
    manifests: tuple[str, ...]
    #: Every app-facing package with any change on the way.
    packages: tuple[str, ...]

    @property
    def before_gate(self) -> bool:
        """Whether it is said before queueing: an app-facing package changed."""

        return bool(self.packages)

    def _built(self) -> str:
        return (f"SeedDesk's builder of repository apps first built it whole against SeedDesk "
                f"{self.built_against[:12]}, which this commit does not contain")

    def _between(self) -> str:
        return f"since {self.shared[:12]}, the newest commit this one shares with it"

    def _needs(self) -> str:
        changed = (f"the manifest of {named(self.manifests)}" if self.manifests == self.packages
                   else f"app-facing packages {named(self.packages)}")
        return (f"Asset repository {self.repository} at {self.commit[:12]} needs a newer SeedDesk than this commit: "
                f"{self._built()}, and canonical changed {changed} "
                f"{self._between()}.")

    def line(self, *, diagnostic: bool = False) -> str:
        """What a gate or diagnostic says before queueing, and gate-info says."""

        action = "running this diagnostic" if diagnostic else "gating"
        return (f"{self._needs()} Its apps may fail here through no change of this chat's: a missing import or "
                "method, Cargo.lock not matching its manifests in an osv check, a lockfile Cargo refuses to "
                "update under --locked, or make tree-check finding a shared crate its apps no longer reach. "
                f"Merge canonical before {action}: git merge {self.merge}")

    def failure_line(self) -> str:
        """What a gate says under a failed job of this repository, and
        `make tree-check` under a problem in it."""

        return (f"{self._needs()} Merge canonical (git merge {self.merge}) and run the check again before "
                "repairing this chat's work.")

    def document(self) -> dict[str, object]:
        return {
            "repository": self.repository,
            "commit": self.commit,
            "built_against": self.built_against,
            "shared": self.shared,
            "merge": self.merge,
            "manifests": list(self.manifests),
            "packages": list(self.packages),
            "before_gate": self.before_gate,
            "text": self.line() if self.before_gate else self.failure_line(),
        }


def named(packages: tuple[str, ...]) -> str:
    shown = list(packages[:MAX_NAMED])
    if len(packages) > MAX_NAMED:
        shown.append(f"{len(packages) - MAX_NAMED} more")
    if len(shown) == 1:
        return shown[0]
    return ", ".join(shown[:-1]) + " and " + shown[-1]


def contained(root: Path, head: str, commits: Iterable[str]) -> set[str]:
    """Those of `commits` that are `head` or its ancestors; an object this
    repository does not hold is none of them."""

    candidates = list(dict.fromkeys(commits))
    if not candidates:
        return set()
    listing = git(root, "cat-file", "--batch-check", stdin="".join(f"{commit}\n" for commit in candidates).encode())
    known = [commit for commit, line in zip(candidates, listing.decode().splitlines())
             if line.split()[1:2] == ["commit"]]
    if not known:
        return set()
    outside = set(git(root, "rev-list", f"^{head}", *known, "--").decode().split())
    return {commit for commit in known if commit not in outside}


def app_facing_packages(root: Path, commit: str) -> dict[str, str]:
    """SeedDesk's app-facing packages at `commit`, by directory: the crates
    its `app_api_crates` offers and every package below `app_api`'s package
    parents they reach by path."""

    tree = CommitTree(root, commit)
    files = tree.files()
    manifests = sorted(path for path in files
                       if any(PurePosixPath(path).parent.parent == PurePosixPath(parent)
                              for parent in app_api.PACKAGE_PARENTS)
                       and PurePosixPath(path).name == "Cargo.toml")
    contents = tree.read_many([app_api.DEFINITIONS, *manifests])
    definitions = json.loads(contents[app_api.DEFINITIONS])
    offered = definitions.get(app_api.OFFERED_FIELD) if isinstance(definitions, dict) else None
    if not isinstance(offered, list):
        return {}
    by_name: dict[str, tuple[str, dict]] = {}
    for manifest in manifests:
        try:
            document = tomllib.loads(contents[manifest].decode("utf-8"))
        except (UnicodeDecodeError, tomllib.TOMLDecodeError):
            continue
        package = document.get("package")
        if isinstance(package, dict) and isinstance(package.get("name"), str):
            by_name.setdefault(package["name"], (str(PurePosixPath(manifest).parent), document))
    by_directory = {directory: name for name, (directory, _document) in by_name.items()}
    reached: dict[str, str] = {}
    pending = [name for name in offered if isinstance(name, str) and name in by_name]
    while pending:
        name = pending.pop()
        directory, document = by_name[name]
        if directory in reached:
            continue
        reached[directory] = name
        for _key, specification in app_api._dependencies(document):
            if isinstance(specification, dict) and isinstance(specification.get("path"), str):
                target = os.path.normpath(f"{directory}/{specification['path']}")
                if target in by_directory:
                    pending.append(by_directory[target])
    return reached


def canonical_tip(root: Path, environment: Mapping[str, str] | None = None) -> str | None:

    branch = (os.environ if environment is None else environment).get(BASE_BRANCH_ENVIRONMENT) or ""
    if not branch:
        return None
    try:
        tip = git(root, "rev-parse", "--verify", "--quiet", f"refs/heads/{branch}^{{commit}}").decode().strip()
    except ModelError:
        return None
    return tip or None


def merge_target(root: Path, built_against: str, environment: Mapping[str, str] | None = None) -> str:
    """The base branch's tip when it holds `built_against`, which merges
    everything canonical has; `built_against` otherwise."""

    tip = canonical_tip(root, environment)
    if tip is not None and built_against in contained(root, tip, [built_against]):
        return tip
    return built_against


def assess(root: Path, head: str, repository: str, commit: str, built_against: str | None,
           environment: Mapping[str, str] | None = None) -> Finding | None:

    if built_against is None or contained(root, head, [built_against]):
        return None
    shared = git(root, "merge-base", head, built_against).decode().strip()
    if not shared:
        return None
    packages = app_facing_packages(root, built_against)
    if not packages:
        return None
    changed = git(root, "diff", "--name-only", "-z", "--no-renames", shared, built_against, "--",
                  *packages).decode("utf-8", "surrogateescape").split("\0")
    touched = sorted({packages[directory] for directory in packages
                      if any(path == directory or path.startswith(f"{directory}/") for path in changed if path)})
    manifests = sorted({packages[directory] for directory in packages if f"{directory}/Cargo.toml" in changed})
    if not touched:
        return None
    return Finding(repository, commit, built_against, shared, merge_target(root, built_against, environment),
                   tuple(manifests), tuple(touched))


def first_builds(root: Path, repositories: Mapping[str, str]) -> dict[str, str]:
    """The SeedDesk commit each named clone commit was first built against,
    by repository name, where SDScheduler records one. A running SDScheduler
    is asked, never started; without one nothing is known."""

    found = {}
    for name, commit in repositories.items():
        try:
            record = sds.first_build(name, commit, root=root, auto_start=False)
        except sds.SchedulerError:
            return found
        seeddesk = record.get("seeddesk") if record is not None else None
        if isinstance(seeddesk, str):
            found[name] = seeddesk
    return found


def assess_repositories(root: Path, head: str, repositories: Mapping[str, str], *,
                        environment: Mapping[str, str] | None = None) -> dict[str, Finding]:
    """Every finding about the clones `repositories` names, by name, each at
    the commit given, from the first builds SDScheduler records. Nothing is
    found without them, and a clone whose assessment fails says nothing."""

    if not repositories:
        return {}
    built = first_builds(root, repositories)
    findings = {}
    for name, commit in sorted(repositories.items()):
        try:
            finding = assess(root, head, name, commit, built.get(name), environment)
        except (ModelError, OSError, ValueError, KeyError, subprocess.SubprocessError):
            finding = None
        if finding is not None:
            findings[name] = finding
    return findings


def diagnostic_findings(root: Path) -> dict[str, Finding]:
    """
    Compatibility advice for fleet diagnostics on unopened host clones using first-build records
    only—never plans jobs, probes the host, or reads/writes acceptance proofs.
    Returns empty outside a chat or without readable evidence.
    """

    import app_location
    from test_job_gate import WORKSPACE_ENVIRONMENT, opened_repository_worktrees
    from test_job_model import repository_head

    if not os.path.isabs(os.environ.get(WORKSPACE_ENVIRONMENT, "")):
        return {}
    try:
        repositories = app_location.host_repositories()
        opened = {name for name, _path in opened_repository_worktrees(root)}
        head = repository_head(root)
    except (app_location.HostInputError, ModelError, OSError):
        return {}
    commits = {}
    for repository in repositories:
        if repository.name in opened:
            continue
        try:
            commits[repository.name] = repository_head(repository.checkout)
        except (ModelError, OSError):
            continue
    return assess_repositories(root, head, commits)
