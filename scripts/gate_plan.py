#!/usr/bin/env python3
"""
SDScheduler alone selects, keys, and proves jobs (`sdscheduler/src/selection.cpp`,
`docs/agents/reference/GATE_RESOURCE_SCHEDULING.md`); a gate never selects/keys itself and refuses
incomplete answers (needs Restart SeedDesk).
Base compares via `SEEDDESK_GATE_BASE_OID`, chat merge-base keeping recorded base, or linked
worktree shared HEAD (canonical has none); asset-repo dirty jobs are unkeyed.
"""

from __future__ import annotations

from collections.abc import Iterable, Mapping, Sequence
from dataclasses import dataclass, field
import os
from pathlib import Path

from app_location import HostRepository
import sdscheduler_client as sds
from test_job_model import CommitTree, Definitions, Job, ModelError, Snapshot, Tree, git, with_repositories


GATE_BASE_ENVIRONMENT = "SEEDDESK_GATE_BASE_OID"
# A job's private fixture checkouts have their own histories. Only the standing
# check of the job's sources takes this input from the gate's plan.
STANDING_BASE_ENVIRONMENT = "SEEDDESK_STANDING_GUARD_BASE"
WORKTREE_ENVIRONMENT = "SEEDDESK_MUTATOR_WORKTREE"
RECORDED_BASE_ENVIRONMENT = "SEEDDESK_MUTATOR_BASE_OID"
BASE_BRANCH_ENVIRONMENT = "SEEDDESK_MUTATOR_BASE_BRANCH"
ISOLATED_VALIDATION_ENVIRONMENT = "SEEDDESK_ISOLATED_VALIDATION"


#: Where a gate's proofs are kept: the shared store SDScheduler writes, which a gate names
#: in what it says and which decides whether it reads and records proofs at all.
STORE_ENVIRONMENT = "SEEDDESK_PROOF_STORE"
#: Passing runs that make one flake proof; SDScheduler fixes the number itself
#: (`ProofStore::flakeRequiredRuns`) and says it in every `flake-plan` answer.
FLAKE_REQUIRED_RUNS = 5


def proof_store_directory(environment: Mapping[str, str] | None = None) -> Path | None:
    """The proof store `SEEDDESK_PROOF_STORE` names to this gate, or None: it reads and records no proof."""

    values = os.environ if environment is None else environment
    value = values.get(STORE_ENVIRONMENT, "")
    if not value:
        return None
    path = Path(value)
    if not path.is_absolute():
        raise PendingError(f"{STORE_ENVIRONMENT} must name an absolute directory, not {value!r}")
    return path


class PendingError(RuntimeError):
    """The comparison base could not be established without guessing."""


def _text(root: Path, *arguments: str) -> str:
    try:
        return git(root, *arguments).decode("utf-8", "replace").strip()
    except ModelError as error:
        raise PendingError(str(error)) from error


def _succeeds(root: Path, *arguments: str) -> bool:
    try:
        git(root, *arguments)
    except ModelError:
        return False
    return True


def head_commit(root: Path) -> str:
    return _text(root, "rev-parse", "--verify", "HEAD^{commit}")


def _commit(root: Path, value: str, declaration: str) -> str:

    try:
        return _text(root, "rev-parse", "--verify", "--quiet", f"{value}^{{commit}}")
    except PendingError:
        raise PendingError(f"{declaration} {value[:80]!r} names no commit in this repository") from None


def resolve_base(root: Path, environment: Mapping[str, str] | None = None) -> str | None:
    """
    Resolves HEAD's comparison base (`None` for canonical) matching chat-range/merge-manager
    declarations or `private_worktree_base` for linked worktrees.
    Isolated validations without a declaration never receive a base, and an unhonourable declaration
    is refused rather than guessed.
    """

    values = os.environ if environment is None else environment
    gate_base = values.get(GATE_BASE_ENVIRONMENT) or None
    worktree = values.get(WORKTREE_ENVIRONMENT) or None
    recorded = values.get(RECORDED_BASE_ENVIRONMENT) or None
    branch = values.get(BASE_BRANCH_ENVIRONMENT) or None
    if gate_base is None and worktree is None:
        if values.get(ISOLATED_VALIDATION_ENVIRONMENT) == "1":
            return None
        return private_worktree_base(root)
    if worktree is not None and Path(worktree).resolve() != root.resolve():
        raise PendingError(f"the declared Mutator worktree {worktree} is not this checkout {root}")
    head = head_commit(root)
    if gate_base is not None:
        if recorded is not None or branch is not None:
            raise PendingError("the gate received both merge-manager and Mutator base declarations")
        base = _commit(root, gate_base, "the merge-manager gate base")
        if base != gate_base:
            raise PendingError("the merge-manager gate base is not an exact commit id")
        if not _succeeds(root, "merge-base", "--is-ancestor", base, head):
            raise PendingError("the checkout no longer descends from its merge-manager gate base")
        return base
    if recorded is None:
        raise PendingError(f"a Mutator checkout is missing {RECORDED_BASE_ENVIRONMENT}")
    if (
        branch is not None
        and _succeeds(root, "rev-parse", "--verify", "--quiet", f"refs/heads/{branch}")
        and not _succeeds(root, "rev-parse", "--verify", "--quiet", f"{recorded}^{{commit}}")
    ):
        # Canonical history rewrite removed the recorded base commit, so ancestry cannot be checked
        # and only the base branch answers (or refuses below if missing).
        return _base_without_recorded_commit(root, head, branch)
    recorded_commit = _commit(root, recorded, "the recorded Mutator base")
    if not _succeeds(root, "merge-base", "--is-ancestor", recorded_commit, head):
        raise PendingError("the checkout no longer descends from its recorded base")
    if branch is None:
        return recorded_commit
    reference = f"refs/heads/{branch}"
    if not _succeeds(root, "rev-parse", "--verify", "--quiet", reference):
        # The base branch is gone: the recorded base stands in for it.
        return recorded_commit
    base = _newest_merge_base_above(root, head, reference, recorded_commit)
    if base is None:
        raise PendingError(f"the current {branch} history no longer descends from the recorded base")
    return base


@dataclass(frozen=True)
class ComposedBase:

    commit: str
    tree: Tree
    files: Mapping[str, str]


def composed_base(root: Path, environment: Mapping[str, str] | None = None, *,
                  repositories: tuple[HostRepository, ...] | None = None) -> ComposedBase | None:
    """
    Composes `resolve_base` with asset-repo bases, returning `None` if unbased, refused, or any tree
    is unreadable.
    Read once by tree check to both compare and key the working tree (`test_jobs.BaseChanges`,
    `scripts/tree_check_memo.py`).
    """

    try:
        base = resolve_base(root, environment)
    except PendingError:
        return None
    if base is None:
        return None
    try:
        tree = with_repositories(root, CommitTree(root, base), side="base", repositories=repositories)
        return ComposedBase(base, tree, dict(tree.files()))
    except ModelError:
        return None


def is_linked_worktree(root: Path) -> bool:

    return (Path(_text(root, "rev-parse", "--absolute-git-dir")).resolve()
            != Path(_text(root, "rev-parse", "--path-format=absolute", "--git-common-dir")).resolve())


def primary_checkout_head(root: Path) -> tuple[str, str]:
    """Returns the primary checkout's commit and branch (or commit if detached) by reading the
    shared `--git-common-dir` `HEAD`, requiring no stored branch name.
    """

    common = _text(root, "rev-parse", "--path-format=absolute", "--git-common-dir")
    try:
        reference = git(root, f"--git-dir={common}", "symbolic-ref", "--quiet", "HEAD").decode(
            "utf-8", "replace").strip()
    except ModelError:
        reference = ""
    commit = _text(root, f"--git-dir={common}", "rev-parse", "--verify", "HEAD^{commit}")
    return commit, reference.removeprefix("refs/heads/") or commit[:12]


def private_worktree_base(root: Path) -> str | None:
    """Returns a linked worktree's merge-base with the primary checkout's HEAD, or `None` for the
    primary checkout or when HEAD already lies on that history (gates as canonical).
    """

    if not is_linked_worktree(root):
        return None
    head = head_commit(root)
    canonical, name = primary_checkout_head(root)
    try:
        base = git(root, "merge-base", head, canonical).decode("utf-8", "replace").strip()
    except ModelError:
        base = ""
    if not base:
        raise PendingError(
            f"this linked worktree's HEAD shares no history with {name}, which the primary checkout stands on, "
            "so its gate has no base to compare with")
    return None if base == head else base


def _newest_merge_base_above(root: Path, head: str, reference: str, floor: str) -> str | None:
    """
    Newest merge-base of `head` and `reference` descending from `floor` (matching Mutator's
    `proposal_base_oid`).
    Plain `git merge-base` returns one arbitrary point in crisscross history that can miss `floor`;
    `None` means `reference` lost `floor` or shares no history.
    """

    try:
        bases = git(root, "merge-base", "--all", head, reference).decode("utf-8", "replace").split()
    except ModelError:
        return None
    for base in bases:
        if _succeeds(root, "merge-base", "--is-ancestor", floor, base):
            return base
    return None


def _base_without_recorded_commit(root: Path, head: str, branch: str) -> str:

    try:
        base = git(root, "merge-base", head, f"refs/heads/{branch}").decode("utf-8", "replace").strip()
    except ModelError:
        base = ""
    if not base:
        raise PendingError(
            f"the recorded Mutator base names no commit in this repository and {branch} "
            "shares no history with this checkout"
        )
    return base




@dataclass(frozen=True)
class Reason:

    kind: str
    subject: str = ""
    group: str | None = None
    change: str = ""

    @classmethod
    def from_document(cls, document: Mapping[str, object]) -> "Reason":
        group = document.get("group")
        return cls(str(document.get("kind", "")), str(document.get("subject", "") or ""),
                   str(group) if group else None, str(document.get("change", "") or ""))

    def describe(self) -> str:
        if self.kind == "file":
            through = f" (through @{self.group})" if self.group else ""
            return f"{self.subject} {self.change}{through}"
        if self.kind == "pulled":
            return f"pulled in by {self.subject}"
        if self.kind == "new":
            return "new job: the base defines no job of this name"
        if self.kind == "definition":
            return "its definition changed"
        if self.kind == "dependency":
            return f"the definition of its dependency {self.subject} changed"
        if self.kind == "canonical":
            return f"no base (canonical checkout): {self.change}"
        if self.kind == "compiler":
            return f"the Rust release it is built and run with changed: {self.change}"
        if self.kind == "host-needs":
            return f"the host needs its key covers changed: {self.change}"
        if self.kind == "every-job":
            return "every job runs"
        return self.kind

    def document(self) -> dict[str, object]:
        document: dict[str, object] = {"kind": self.kind}
        if self.subject:
            document["subject"] = self.subject
        if self.group:
            document["group"] = self.group
        if self.change:
            document["change"] = self.change
        return document


@dataclass(frozen=True)
class PendingJob:
    job: Job
    #: Its key; None when an asset repository's uncommitted changes reach it.
    key: str | None
    reasons: tuple[Reason, ...]
    #: Why this host cannot judge it (a broken capability, an unavailable guest), if it cannot.
    host_condition: str | None = None


@dataclass(frozen=True)
class PendingPlan:
    head: str
    base: str | None
    definitions: Definitions
    # The exact composed committed inputs whose definitions the jobs come from.
    snapshot: Snapshot
    keys: Mapping[str, str]
    pending: tuple[PendingJob, ...]
    # Jobs whose key changed but another gate already proved it.
    proven: tuple[str, ...]
    problems: tuple[str, ...]
    # Pending jobs a named asset repository's uncommitted changes reach.
    unkeyed: frozenset[str] = frozenset()
    host_conditions: Mapping[str, str] = field(default_factory=dict)
    # The environment document each pending job's key covers, when asked for.
    environments: Mapping[str, Mapping[str, object]] = field(default_factory=dict)
    # Keys and environment documents of the jobs a plan named, whether or not they are pending.
    named_keys: Mapping[str, str] = field(default_factory=dict)
    named_environments: Mapping[str, Mapping[str, object]] = field(default_factory=dict)


def run_order(definitions: Definitions, jobs: Iterable[str], failed: Iterable[str] = ()) -> list[str]:
    """`jobs` in definition order, the previously failed ones and what they depend on first, for a run of
    every job that no comparison selected (the Full Repository diagnostic, a dirty checkout). Dependencies
    precede their dependents: every job depends only on jobs listed before it."""

    wanted = set(jobs)
    boosted: set[str] = set()
    for identifier in failed:
        if identifier in wanted and identifier not in boosted:
            boosted.add(identifier)
            boosted.update(dependency for dependency in definitions.dependency_closure(identifier)
                           if dependency in wanted)
    ordered = [job.id for job in definitions.jobs if job.id in wanted]
    return [identifier for identifier in ordered if identifier in boosted] + [
        identifier for identifier in ordered if identifier not in boosted]


def require_selection_authority(root: Path) -> None:

    try:
        features = sds.status(root=root, auto_start=True).get("features")
    except sds.SchedulerUnavailable as error:
        # A chat's sandbox asks through its build broker (`sdscheduler_client.ask_through_broker`); a process
        # with neither a socket nor a broker, such as a focused command's run on a gate runner server, has none.
        raise PendingError(
            f"this process reaches no SDScheduler, which alone says which jobs are pending ({error}); "
            "make check and make flake-gate, which the build broker runs, plan through it") from None
    except sds.SchedulerError as error:
        raise PendingError(f"SDScheduler did not say what it supports: {error}") from None
    if not isinstance(features, list) or sds.SELECTION_AUTHORITY_FEATURE not in features:
        raise PendingError(
            "the running SDScheduler cannot say which jobs are pending and why (it predates "
            f"{sds.SELECTION_AUTHORITY_FEATURE}); Restart SeedDesk to run the SDScheduler this checkout's gate needs")


def committed_snapshot(root: Path, head: str):

    from test_job_model import keep, read_snapshot

    return read_snapshot(keep(with_repositories(root, CommitTree(root, head), side="head")))


def plan_document(root: Path, *, base: str | None, failed: Iterable[str] = (), dirty: bool = False,
                  skip_clean_check: bool = False, ignore_proofs: bool = False, select_all: bool = False,
                  assets: Sequence[dict] | None = None, environments: bool = False, key_jobs: Sequence[str] = (),
                  head_tree: str | None = None, asset_trees: Mapping[str, str] | None = None,
                  skip_unreadable_apps: bool = False) -> dict:
    """SDScheduler's `plan` answer for this checkout, refused as a PendingError when it cannot give one.
    `skip_unreadable_apps` (the app builder alone) leaves out an asset repository's app whose jobs cannot be read
    instead."""

    require_selection_authority(root)
    try:
        return sds.plan(root, base=base or "", assets=sds.asset_entries(root) if assets is None else assets,
                        select_all=select_all, dirty=dirty, skip_clean_check=skip_clean_check,
                        ignore_proofs=ignore_proofs, failed=tuple(failed),
                        key_jobs=tuple(key_jobs), environments=environments, head_tree=head_tree,
                        asset_trees=asset_trees, skip_unreadable_apps=skip_unreadable_apps, root=root)
    except sds.SchedulerError as error:
        raise PendingError(f"SDScheduler cannot plan this checkout's jobs: {error}") from error


def pending_plan(document: Mapping[str, object], snapshot: Snapshot) -> PendingPlan:

    definitions = snapshot.definitions
    pending: list[PendingJob] = []
    environments: dict[str, Mapping[str, object]] = {}
    host_conditions = {str(job): str(condition) for job, condition in
                       dict(document.get("host_conditions") or {}).items()}
    for entry in document.get("pending") or ():
        identifier = str(entry["id"])
        job = definitions.by_id.get(identifier)
        if job is None:
            raise PendingError(f"SDScheduler planned {identifier}, which HEAD's definitions do not declare")
        reasons = tuple(Reason.from_document(reason) for reason in entry.get("reasons") or ())
        if isinstance(entry.get("environment"), Mapping):
            environments[identifier] = entry["environment"]
        key = entry.get("key")
        pending.append(PendingJob(job, str(key) if key else None, reasons, host_conditions.get(identifier)))
    base = document.get("base")
    return PendingPlan(
        head=str(document["head"]),
        base=str(base) if base else None,
        definitions=definitions,
        snapshot=snapshot,
        keys={str(job): str(key) for job, key in dict(document.get("keys") or {}).items()},
        pending=tuple(pending),
        proven=tuple(str(job) for job in document.get("proven") or ()),
        problems=tuple(snapshot.problems),
        unkeyed=frozenset(str(job) for job in document.get("unkeyed") or ()),
        host_conditions=host_conditions,
        environments=environments,
        named_keys={str(job): str(key) for job, key in dict(document.get("named_keys") or {}).items()},
        named_environments=dict(document.get("named_environments") or {}),
    )


def scheduler_plan(root: Path, head: str, base: str | None, *, failed: Iterable[str] = (),
                   snapshot: Snapshot | None = None, ignore_proofs: bool = False,
                   environments: bool = False) -> PendingPlan:

    snapshot = committed_snapshot(root, head) if snapshot is None else snapshot
    document = plan_document(root, base=base, failed=failed, ignore_proofs=ignore_proofs, environments=environments)
    if document.get("head") != head:
        raise PendingError(f"the checkout moved to {str(document.get('head'))[:12]} while its jobs were planned")
    return pending_plan(document, snapshot)


def named_keys(root: Path, jobs: Iterable[str], *, head_tree: str | None = None,
               asset_trees: Mapping[str, str] | None = None, assets: Sequence[dict] | None = None,
               skip_unreadable_apps: bool = False) -> dict[str, str]:
    """SDScheduler's exact keys of `jobs` at HEAD, or of a tree read in place of HEAD such as a trial merge's,
    composed with the asset repositories the host names unless `assets` names others (`[]`: none)."""

    wanted = sorted(set(jobs))
    if not wanted:
        return {}
    document = plan_document(root, base=None, ignore_proofs=True, key_jobs=wanted, head_tree=head_tree,
                             asset_trees=asset_trees, assets=assets, skip_unreadable_apps=skip_unreadable_apps)
    return {str(job): str(key) for job, key in dict(document.get("named_keys") or {}).items()}
