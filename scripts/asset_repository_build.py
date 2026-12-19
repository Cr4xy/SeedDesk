#!/usr/bin/env python3
"""Build one asset repository's apps against this checkout, to be installed.

    asset_repository_build.py run --root ROOT --repository NAME --output DIRECTORY

The Mutator's builder of repositories' apps
(`crates/seeddesk-mutator-backend/src/asset_repositories/builder.rs`) runs this in its
detached checkout of canonical SeedDesk's committed state, with the host input
(`SEEDDESK_APP_REPOSITORIES`) naming the repository's clone, inside a sandbox
that shows it the clone read-only.

An app a gate already accepted with this pair — this checkout's HEAD with the
clone's checked-out commit, as every landing's is, which that gate recorded as
one line per accepted app in SDScheduler's `proofs.txt` (asked with
`repository-acceptance`) — is installed as that gate built it: none of its
jobs runs again, and its payload is taken from the runtime component store
under its job's key (`runtime_components.reuse`). Only an accepted app whose
payload the store no longer keeps runs its payload job; every other app's jobs
run.

Every other pair runs its per-app jobs through SDScheduler in the `main` queue
(at priority `[0, 50]` for a new repository commit or `[0, -50]` when only
SeedDesk moved), exporting each passing app's payload into `root/target` so a
failure in one app never prevents another app from building and installing.

A build that cannot decide anything writes no result: it exits with
ERROR_STATUS and writes why into `failure.json` in the output directory, which
the builder records, because the log saying so too is overwritten by the
repository's next build.
"""

from __future__ import annotations

import argparse
from collections.abc import Collection, Mapping
import json
import os
from pathlib import Path
import re
import sys
from typing import Callable

SCRIPTS = Path(__file__).resolve().parent
if os.fspath(SCRIPTS) not in sys.path:
    sys.path.insert(0, os.fspath(SCRIPTS))

import app_catalog  # noqa: E402
import theme_assets  # noqa: E402
from app_location import (  # noqa: E402
    REPOSITORIES_DIRECTORY,
    HostInputError,
    HostRepository,
    host_repositories,
    repository_apps,
)
import atomic_file  # noqa: E402
from bounded_scheduler import confined_payloads  # noqa: E402
import component_store  # noqa: E402
from process_scope import command_main  # noqa: E402
import repository_state  # noqa: E402
import runtime_components  # noqa: E402
import sdscheduler_client as sds  # noqa: E402
from test_job_gate import (  # noqa: E402
    ERROR_STATUS,
    HOST_UNAVAILABLE_STATUS,
    GateError,
    GateJob,
    GatedRepository,
    checkout_is_clean,
    describe_change,
    log_tail,
    mark_not_run,
    observe,
    observe_finished,
    observe_planned,
    proofs_held,
    source_fingerprint,
)
from gate_plan import PendingError, head_commit, named_keys, proof_store_directory  # noqa: E402
from test_job_model import (  # noqa: E402
    DEFINITIONS_FILE,
    CommitTree,
    Definitions,
    ModelError,
    read_snapshot,
    repository_head,
    repository_is_clean,
    with_repositories,
)
from test_job_runner import LOG_NAME  # noqa: E402

RESULT_SCHEMA = 2
RESULT_NAME = "result.json"
CATALOG_NAME = "catalog.json"
# Why a build that stopped deliberately wrote no result, for the builder to
# record (`FAILURE_FILE` in its `builder.rs`): the log it also says so in is
# overwritten by the repository's next build.
FAILURE_NAME = "failure.json"
FAILURE_SCHEMA = 1
FAILURE_REASON_BYTES = 2 * 1024
LABEL_PREFIX = "asset repository build "
NEW_COMMIT_ENV = "SEEDDESK_APP_REPOSITORY_BUILD_NEW_COMMIT"
APP_BUILD_PREFIX = "build-app-"
DETAIL_LINES = 40
DETAIL_BYTES = 6 * 1024


class BuildError(RuntimeError):
    """Nothing could be decided: no result is written, and the build is tried again."""


class Stopped(Exception):
    """The build was stopped; its status says by which signal."""

    def __init__(self, status: int):
        super().__init__(status)
        self.status = status


def failure(message: str, detail: str | None = None) -> dict[str, str]:
    document = {"message": message}
    if detail:
        document["detail"] = detail[-DETAIL_BYTES:]
    return document


def repository_jobs(definitions: Definitions, name: str) -> dict[str, list[str]]:
    prefix = f"{REPOSITORIES_DIRECTORY}/{name}/"
    suffix = f"/{DEFINITIONS_FILE}"
    by_app: dict[str, list[str]] = {}
    for job in definitions.jobs:
        source = definitions.source(job.id)
        if source.startswith(prefix) and source.endswith(suffix):
            app = source[len(prefix):-len(suffix)]
            if "/" not in app:
                by_app.setdefault(app, []).append(job.id)
    return by_app


def apps_of_jobs(definitions: Definitions, by_app: Mapping[str, list[str]]) -> dict[str, frozenset[str]]:
    serving: dict[str, set[str]] = {}
    for app, identifiers in by_app.items():
        for identifier in identifiers:
            for needed in (identifier, *definitions.dependency_closure(identifier)):
                serving.setdefault(needed, set()).add(app)
    return {identifier: frozenset(apps) for identifier, apps in serving.items()}


def problems_of(problems, name: str, apps: tuple[str, ...]) -> tuple[dict[str, list[str]], list[str]]:
    prefix = f"{REPOSITORIES_DIRECTORY}/{name}/"
    by_app: dict[str, list[str]] = {}
    elsewhere: list[str] = []
    for problem in problems:
        path = getattr(problem, "path", "")
        if not path.startswith(prefix):
            continue
        app, _, inner = path[len(prefix):].partition("/")
        if inner and app in apps:
            by_app.setdefault(app, []).append(str(problem))
        else:
            elsewhere.append(str(problem))
    return by_app, elsewhere


def listing(names: list[str]) -> str:
    if len(names) <= 1:
        return "".join(names)
    return ", ".join(names[:-1]) + " and " + names[-1]


def job_failure(job: GateJob) -> dict[str, str]:
    log = job.log_path or (job.output / LOG_NAME if job.output is not None else None)
    tail, _host = log_tail(log) if log is not None else ([], [])
    lines = [job.message] if job.message else []
    if log is not None:
        lines.append(f"The complete log is {log}.")
    lines.extend(tail[-DETAIL_LINES:])
    return failure(f"{job.id} did not pass", "\n".join(lines))


def scheduler_priority(new_commit: bool) -> list[int]:
    return [
        sds.APP_TIER_MUTATOR,
        sds.TIER_MERGE_MANAGER if new_commit else sds.TIER_APP_REBUILD,
    ]


def _attempt_id(name: str, app: str) -> str:
    sanitized_repo = re.sub(r"[^a-z0-9._-]", "-", name.lower()).strip("._-") or "repo"
    sanitized_app = re.sub(r"[^a-z0-9._-]", "-", app.lower()).strip("._-") or "app"
    return f"asset-build:{sanitized_repo}:{sanitized_app}"[:128]


def payload_launcher(root: Path) -> tuple[str, ...]:
    """Confine third-party built payloads when querying their build identity."""
    try:
        shared = repository_state.shared_state(root)
    except Exception:  # noqa: BLE001
        shared = None
    hidden = [Path.home(), *(() if shared is None else (shared,))]
    arguments = ["/usr/bin/bwrap", "--unshare-user", "--unshare-pid", "--unshare-net", "--unshare-ipc", "--unshare-uts",
                 "--unshare-cgroup-try", "--die-with-parent", "--new-session", "--cap-drop", "ALL",
                 "--ro-bind", "/", "/", "--dev", "/dev", "--proc", "/proc", "--tmpfs", "/tmp", "--tmpfs", "/run"]
    for path in hidden:
        if path.is_dir():
            arguments += ["--tmpfs", os.fspath(path)]
    arguments += ["--ro-bind", os.fspath(root), os.fspath(root)]
    if (root / ".artifacts").is_dir():
        arguments += ["--tmpfs", os.fspath(root / ".artifacts")]
    return (*arguments, "--")


def build(root: Path, name: str, output: Path, *, say: Callable[[str], None] | None = None,
          host: object = None, new_commit: bool = False) -> int:
    say = say or (lambda text: print(text, flush=True))
    try:
        with confined_payloads(payload_launcher(root)):
            result = build_result(root, name, output, say=say, host=host, new_commit=new_commit)
    except BuildError as error:
        reason = f"The apps of {name} could not be built: {error}"
        say(reason)
        hand_over_failure(output, reason, say=say)
        return ERROR_STATUS
    except Stopped as stopped:
        return stopped.status
    if result is None:
        return HOST_UNAVAILABLE_STATUS
    output.mkdir(parents=True, exist_ok=True)
    atomic_file.write_text(output / RESULT_NAME, json.dumps(result, indent=1, sort_keys=True) + "\n",
                           encoding="utf-8")
    return 0


def hand_over_failure(output: Path, reason: str, *, say: Callable[[str], None]) -> None:

    bounded = reason.encode("utf-8")[:FAILURE_REASON_BYTES].decode("utf-8", "ignore")
    try:
        output.mkdir(parents=True, exist_ok=True)
        atomic_file.write_text(output / FAILURE_NAME, json.dumps({"schema": FAILURE_SCHEMA, "reason": bounded},
                                                                  sort_keys=True) + "\n", encoding="utf-8")
    except OSError as error:
        say(f"Why the build stopped could not be handed over ({error}).")


def named_repository(name: str) -> HostRepository:
    try:
        named = [repository for repository in host_repositories() if repository.name == name]
    except HostInputError as error:
        raise BuildError(f"the host input cannot be used: {error}") from None
    if not named:
        raise BuildError(f"the host input does not name the repository {name}")
    return named[0]


def accepted_apps(root: Path, seeddesk: str, name: str, commit: str, apps: Collection[str]) -> set[str]:
    """Which of `apps` a gate accepted with `name` at `commit` and SeedDesk `seeddesk`, as SDScheduler holds it;
    none when it cannot say."""

    try:
        return sds.repository_acceptance(seeddesk, name, commit, sorted(apps), root=root)
    except sds.SchedulerError:
        return set()


def take_payloads(root: Path, apps: list[str], say: Callable[[str], None]) -> set[str]:
    taken: set[str] = set()
    for app in apps:
        job = f"{APP_BUILD_PREFIX}{app}"
        try:
            key = runtime_components.reuse(root, job, os.environ)
        except (runtime_components.NotReused, runtime_components.ComponentError, component_store.StoreError,
                OSError) as error:
            say(f"{job} builds the payload of {app}: {error}.")
            continue
        say(f"{app}'s payload is the one a gate built for its key {key[:12]}, taken from the runtime component "
            "store.")
        taken.add(app)
    return taken


def _check_sources_unchanged(
    root: Path,
    seeddesk: str,
    repository: HostRepository,
    commit: str,
    fingerprints: Mapping[Path, str],
) -> str | None:
    try:
        found_sd = head_commit(root)
    except Exception:  # noqa: BLE001
        found_sd = None
    same_sd = True
    if root in fingerprints:
        try:
            same_sd = source_fingerprint(root) == fingerprints[root]
        except GateError:
            same_sd = False
    detail_sd = describe_change(seeddesk, found_sd, same_sd)
    if detail_sd is not None:
        return (f"checkout {root} changed while the gate ran: it {detail_sd}; "
                "no proof or outputs are kept; the checkout changed while it was built")
    try:
        found_repo = repository_head(repository.checkout)
    except ModelError:
        found_repo = None
    same_repo = True
    if repository.checkout in fingerprints:
        try:
            same_repo = source_fingerprint(repository.checkout) == fingerprints[repository.checkout]
        except GateError:
            same_repo = False
    detail_repo = describe_change(commit, found_repo, same_repo)
    if detail_repo is not None:
        return (f"checkout {repository.checkout} changed while the gate ran: asset repository {repository.name} "
                f"{detail_repo}; no proof or outputs are kept; the clone changed while it was built; "
                "the next build uses its new revision")
    return None


def run_jobs(
    root: Path,
    name: str,
    seeddesk: str,
    jobs: list[GateJob],
    definitions: Definitions,
    *,
    apps_of: Mapping[str, frozenset[str]],
    say: Callable[[str], None],
    new_commit: bool,
    repository: HostRepository,
    commit: str,
    fingerprints: Mapping[Path, str],
    outputs: Path | None,
) -> list[GateJob] | None:
    """Run each app's un-proven jobs through SDScheduler, isolating failures per app."""

    observe("job_plan", proven_earlier=0)
    for job in jobs:
        observe_planned(job)
    for job in jobs:
        if job.state == "proven":
            observe_finished(job, "proven")

    by_id = {job.job.id: job for job in jobs}
    # Group non-proven jobs by app so each app exports its own payload cleanly
    # even when another app in the same repository fails.
    apps_set: set[str] = set()
    for job in jobs:
        apps_set.update(apps_of.get(job.job.id, ()))

    assets = sds.asset_entries(root, include_base=False)
    priority = scheduler_priority(new_commit)
    queue = sds.MAIN_QUEUE
    submitted: list[tuple[str, int, list[GateJob]]] = []

    for app in sorted(apps_set):
        app_jobs = [job for job in jobs if app in apps_of.get(job.job.id, ())]
        build_job_id = f"{APP_BUILD_PREFIX}{app}"
        # Even if build-app-<app> was proven in ProofStore, make sure the binary
        # exists in root/target (via component store reuse or SDScheduler export).
        need_build_export = False
        if build_job_id in by_id:
            if by_id[build_job_id].state == "proven":
                try:
                    runtime_components.reuse(root, build_job_id, os.environ)
                except (runtime_components.NotReused, runtime_components.ComponentError,
                        component_store.StoreError, OSError):
                    need_build_export = True
            else:
                need_build_export = True
        to_run = [job for job in app_jobs if job.state != "proven" or (need_build_export and job.job.id == build_job_id)]
        if not to_run:
            continue
        export_paths: list[str] = []
        if need_build_export:
            try:
                loaded = app_catalog.load_changed_apps(root, {app})
            except (app_catalog.CatalogError, OSError):
                loaded = ()
            if loaded:
                export_paths = [app_catalog.app_artifact(Path("target"), loaded[0]).as_posix()]
            else:
                export_paths = ["target/seeddesk-app-targets"]
        try:
            reply = sds.submit(
                root,
                jobs=[job.job.id for job in to_run],
                dirty=False,
                ignore_proofs=need_build_export,
                record_proofs=True,
                keep_going=False,
                assets=assets,
                queue=queue,
                priority=priority,
                attempt_id=sds.default_attempt_id() or _attempt_id(name, app),
                request_kind="app_build",
                replaceable=False,
                expand_dependencies=False,
                skip_unreadable_apps=True,
                export_paths=export_paths,
                export_dir=root if export_paths else None,
                root=root,
            )
        except sds.SchedulerError as error:
            raise BuildError(f"cannot submit jobs for {app} to SDScheduler: {error}") from None
        submitted.append((app, int(reply["id"]), to_run))

    host_unavailable = False
    announced_failed_apps: set[str] = set()
    # SDScheduler records every pass's proof; jobs it runs in its own sandboxes deposit their outputs there.
    sds_sandboxed = sds.supports_feature("proof_store_owner", root=root)
    for app, req_id, app_jobs in submitted:
        app_by_id = {job.job.id: job for job in app_jobs}

        def record_pass(job: GateJob) -> None:
            changed = _check_sources_unchanged(root, seeddesk, repository, commit, fingerprints)
            if changed is not None:
                job.state = "not-judged"
                job.message = changed
                say(f"{job.id} passed, but {changed}.")
                observe_finished(job, "host-unavailable")
                return
            job.state = "passed"
            observe_finished(job, "passed")
            if not sds_sandboxed and outputs is not None and job.key is not None and runtime_components.is_component(job.job.id):
                output_dir = job.log_path.parent if job.log_path is not None else job.output
                was_reused = runtime_components.reused(output_dir)
                try:
                    runtime_components.deposit(root, job.job.id, job.key, seeddesk, outputs, built=not was_reused)
                except (runtime_components.ComponentError, component_store.StoreError, OSError):
                    pass

        telemetry_observed: set[str] = set()

        def _emit_measured(job: GateJob, payload: Mapping[str, object] | None) -> None:
            if not payload or job.job.id in telemetry_observed:
                return
            peak = payload.get("memory_peak_bytes")
            if peak is None:
                peak = payload.get("ram_peak_bytes")
            io_doc = payload.get("io")
            restored = payload.get("restored")
            if peak is None and io_doc is None and restored is None:
                return
            telemetry_observed.add(job.job.id)
            fields: dict[str, object] = {"job": job.id, "vm_runs_dropped": 0}
            if isinstance(peak, int) and not isinstance(peak, bool) and peak > 0:
                fields["memory_peak_bytes"] = peak
            if isinstance(io_doc, dict) and io_doc:
                fields["io"] = io_doc
            if isinstance(restored, bool):
                fields["restored"] = restored
            observe("job_measured", **fields)

        def on_event(msg: dict, lookup=app_by_id, current_app=app) -> None:
            if msg.get("extra"):
                return
            kind = msg.get("event")
            job_id = str(msg.get("job") or "")
            job = lookup.get(job_id)
            if job is None:
                return
            if kind == "job_started":
                if job.state not in ("running", "passed", "failed", "host-unavailable", "not-judged"):
                    job.state = "running"
                    observe("job_started", job=job.id)
            elif kind == "job_finished":
                state_str = str(msg.get("state") or "")
                secs = msg.get("seconds")
                if isinstance(secs, (int, float)):
                    job.seconds = float(secs)
                _emit_measured(job, msg)
                if state_str == "passed" and job.state not in ("passed", "not-judged"):
                    record_pass(job)
                elif state_str == "failed" and job.state not in ("failed", "host-unavailable"):
                    raw_exit = msg.get("exit")
                    code = int(raw_exit) if isinstance(raw_exit, int) and not isinstance(raw_exit, bool) else 1
                    job.failure_status = code
                    job.message = str(msg.get("line") or f"{job.id} failed with status {code}")
                    job.state = "host-unavailable" if code == HOST_UNAVAILABLE_STATUS else "failed"
                    observe_finished(job, job.state)
                    if job.state == "failed" and current_app not in announced_failed_apps:
                        announced_failed_apps.add(current_app)
                        say(f"{current_app} is not built: no further job of it starts, and the other apps' jobs go on.")
            elif kind == "job_blocked":
                if job.state == "waiting":
                    reason = str(msg.get("reason") or "a prerequisite job failed")
                    mark_not_run(job, by="scheduler", source="blocked-dependency", reason=reason, message=reason)

        has_job_events = sds.supports_feature("job_events", root=root)

        def on_line(line: str, lookup=app_by_id, current_app=app) -> None:
            say(line)
            if has_job_events:
                return
            m_start = sds._STARTING_RE.match(line)
            if m_start:
                job = lookup.get(m_start.group(1))
                if job is not None and job.state not in ("running", "passed", "failed", "host-unavailable", "not-judged"):
                    job.state = "running"
                    observe("job_started", job=job.id)
                return
            m_fin = sds._FINISHED_RE.match(line)
            if m_fin:
                job = lookup.get(m_fin.group(1))
                if job is not None and job.state not in ("passed", "not-judged"):
                    job.seconds = float(m_fin.group(2))
                    record_pass(job)
                return
            m_fail = sds._FAILED_EXIT_RE.match(line)
            if m_fail:
                job = lookup.get(m_fail.group(1))
                if job is not None and job.state not in ("failed", "host-unavailable"):
                    code = int(m_fail.group(2))
                    job.failure_status = code
                    job.message = line
                    job.state = "host-unavailable" if code == HOST_UNAVAILABLE_STATUS else "failed"
                    observe_finished(job, job.state)
                    if job.state == "failed" and current_app not in announced_failed_apps:
                        announced_failed_apps.add(current_app)
                        say(f"{current_app} is not built: no further job of it starts, and the other apps' jobs go on.")
                return
            m_block = sds._BLOCKED_RE.match(line)
            if m_block:
                job = lookup.get(m_block.group(1))
                if job is not None and job.state == "waiting":
                    reason = m_block.group(2) or "a prerequisite job failed"
                    mark_not_run(job, by="scheduler", source="blocked-dependency", reason=reason, message=reason)

        try:
            outcome = sds.follow_wait(req_id, on_line=on_line, on_event=on_event, root=root)
        except sds.SchedulerError as error:
            raise BuildError(f"lost connection to SDScheduler while building {app}: {error}") from None

        if outcome.signal_number is not None:
            for _other_app, other_id, _other_jobs in submitted:
                if other_id != req_id:
                    try:
                        sds.cancel(other_id, root=root)
                    except sds.SchedulerError:
                        pass
            raise Stopped(128 + outcome.signal_number)

        try:
            final_status = sds.status(req_id, root=root, auto_start=False)
        except sds.SchedulerError:
            final_status = {}
        entries = {str(entry.get("id")): entry for entry in (final_status.get("jobs") or ())}
        for job in app_jobs:
            entry = entries.get(job.job.id)
            if entry is not None:
                raw_state = str(entry.get("state", ""))
                if raw_state == "failed":
                    mat_path, text = sds.read_failed_log_text(root, job.job.id, req_id=req_id, entry=entry)
                    if mat_path is not None:
                        job.log_path = mat_path
                    if text:
                        for line in text.splitlines()[-60:]:
                            say(f"    {line}")
                else:
                    log_raw = entry.get("local_log") or (
                        entry.get("log") if entry.get("runner", "local") == "local" else None)
                    if log_raw:
                        job.log_path = Path(str(log_raw))
                _emit_measured(job, entry)
                if raw_state == "passed" and job.state not in ("passed", "not-judged"):
                    record_pass(job)
                elif raw_state == "failed" and job.state not in ("failed", "host-unavailable"):
                    code = outcome.failed_exits.get(job.job.id, 1)
                    job.failure_status = code
                    job.state = "host-unavailable" if code == HOST_UNAVAILABLE_STATUS else "failed"
            elif outcome.state == "passed" and job.state == "waiting":
                job.state = "proven"
                observe_finished(job, "proven")

        if HOST_UNAVAILABLE_STATUS in outcome.failed_exits.values():
            host_unavailable = True

    if host_unavailable:
        say("The host could not run this build's jobs (exit 78).")
        return None
    return jobs


def build_result(root: Path, name: str, output: Path, *, say: Callable[[str], None],
                 host: object = None, new_commit: bool = False) -> dict | None:
    del host
    if not checkout_is_clean(root):
        raise BuildError(f"{root} has uncommitted changes, and the apps are built against a commit")
    seeddesk = head_commit(root)
    repository = named_repository(name)
    document: dict = {"schema": RESULT_SCHEMA, "repository": name, "seeddesk": seeddesk, "commit": None}
    commit = repository_head(repository.checkout)
    if commit is None:
        raise BuildError(f"the clone of {name} has no commit to build")
    document["commit"] = commit
    if not repository_is_clean(repository.checkout):
        document["failed"] = failure(
            "Its clone holds changes nobody committed, so SeedDesk cannot build it as a commit.")
        return document
    try:
        _fingerprints = {checkout: source_fingerprint(checkout) for checkout in (root, repository.checkout)}
        apps = repository_apps(repository)
        snapshot = read_snapshot(with_repositories(root, CommitTree(root, seeddesk)))
        definitions = snapshot.definitions
        by_app = {app: jobs for app, jobs in repository_jobs(definitions, name).items() if app in apps}
        apps_of = apps_of_jobs(definitions, by_app)
        discovered, package_problems = theme_assets.discover(repository.checkout)
        theme_directories = {package.id for package in discovered} | {
            directory for directory, _ in package_problems if directory not in apps}
        theme_prefixes = tuple(f"{repository.path}/{directory}/" for directory in theme_directories)
        app_problems = [problem for problem in snapshot.problems
                        if not str(getattr(problem, "path", "")).startswith(theme_prefixes)]
        unreadable, elsewhere = problems_of(app_problems, name, apps)
        for directory, problem in package_problems:
            if directory in apps:
                unreadable.setdefault(directory, []).append(problem)
        if elsewhere:
            document["failed"] = failure("SeedDesk could not read its apps and their jobs.", "\n".join(elsewhere))
            return document
        apps_of = {identifier: served - set(unreadable) for identifier, served in apps_of.items()}
        apps_of = {identifier: served for identifier, served in apps_of.items() if served}
    except (ModelError, HostInputError, GateError, OSError, ValueError) as error:
        document["failed"] = failure("SeedDesk could not read its apps and their jobs.", str(error))
        return document
    try:
        # SDScheduler keys the apps' jobs of this exact commit and its clone, leaving out an app whose jobs it
        # cannot read, which is reported unbuilt above.
        keys = named_keys(root, set(apps_of), head_tree=seeddesk, skip_unreadable_apps=True)
    except PendingError as error:
        raise BuildError(f"SDScheduler cannot key its jobs: {error}") from None
    try:
        store = proof_store_directory()
        _outputs = component_store.from_environment()
    except (PendingError, component_store.StoreError) as error:
        raise BuildError(str(error)) from None

    accepted = accepted_apps(root, seeddesk, name, commit, [app for app in apps if app not in unreadable])
    taken: set[str] = set()
    if accepted:
        say(f"A gate accepted {listing(sorted(accepted))} of {name} at {commit[:12]} with SeedDesk {seeddesk[:12]}: "
            "none of the jobs of an app it accepted runs again, and each one's payload is the one that gate built.")
        others = [app for app in apps if app not in accepted and app not in unreadable]
        if others:
            say(f"That gate did not accept {listing(others)}, whose jobs run.")
        taken = take_payloads(root, [app for app in apps if app in accepted
                                     and f"{APP_BUILD_PREFIX}{app}" in apps_of], say)
        needed = {app: [job for job in by_app.get(app, ())
                        if app not in accepted or job == f"{APP_BUILD_PREFIX}{app}"]
                  for app in apps if app not in taken and app not in unreadable}
        apps_of = apps_of_jobs(definitions, needed)

    wanted = [job for job in definitions.jobs if job.id in apps_of]
    held = proofs_held(root, [keys[job.id] for job in wanted if job.id in keys]) if store is not None else set()
    jobs: list[GateJob] = []
    for job in wanted:
        key = keys.get(job.id)
        gate_job = GateJob(job, None if store is None else key,
                           ("built for installation",),
                           documents=tuple({"kind": "installation", "subject": app}
                                           for app in sorted(apps_of[job.id])))
        if key is not None and not job.skip_hashing and key in held:
            gate_job.state = "proven"
        jobs.append(gate_job)

    ran: list[GateJob] = []
    if jobs:
        proven = sum(1 for job in jobs if job.state == "proven")
        say(f"Building {name} at {commit[:12]} against SeedDesk {seeddesk[:12]}: "
            f"{len(jobs) - proven} of {len(jobs)} jobs of {len(apps)} apps run, "
            f"{proven} {'was' if proven == 1 else 'were'} proven by earlier gates.")
        if new_commit:
            say("Its commit is new since the last installation, so its jobs run in the Merge Manager category.")
        else:
            say("Only SeedDesk moved since the last installation, so its jobs run in the app-rebuild category.")
        ran_result = run_jobs(
            root, name, seeddesk, jobs, definitions,
            apps_of=apps_of, say=say, new_commit=new_commit,
            repository=repository, commit=commit, fingerprints=_fingerprints, outputs=_outputs,
        )
        if ran_result is None:
            return None
        ran = ran_result

    target = root / "target"
    built: list[app_catalog.App] = []
    applications: dict[str, dict] = {}
    for app in apps:
        if app in unreadable:
            applications[app] = {"failed": failure("SeedDesk could not read its jobs", "\n".join(unreadable[app]))}
            continue
        if app not in taken:
            own = [job for job in ran if app in apps_of.get(job.id, frozenset())]
            failed = next((job for job in own if job.state == "failed"), None)
            if failed is not None:
                applications[app] = {"failed": job_failure(failed)}
                continue
            unjudged = next((job for job in own if job.state == "not-judged"), None)
            if unjudged is not None:
                applications[app] = {"failed": failure(f"{unjudged.id} was not judged", unjudged.message)}
                continue
            unfinished = [job.id for job in own if job.state not in ("passed", "proven")]
            if unfinished:
                applications[app] = {"failed": failure(f"{listing(unfinished)} did not run")}
                continue
            if f"{APP_BUILD_PREFIX}{app}" not in {job.id for job in own}:
                applications[app] = {"failed": failure(
                    f"It declares no {APP_BUILD_PREFIX}{app} job, so it has no payload to install")}
                continue
        try:
            loaded = app_catalog.load_changed_apps(root, {app})
            if [item.identifier for item in loaded] != [app]:
                raise app_catalog.CatalogError(f"the catalog does not describe {app}")
            app_catalog.validate_artifacts(target, loaded)
            app_catalog.validate_artifact_build_identity(root, target, loaded[0], commit)
        except app_catalog.CatalogError as error:
            applications[app] = {"failed": failure("Its payload is not one SeedDesk can install", str(error))}
            continue
        built.extend(loaded)
        applications[app] = {"executable": os.fspath(app_catalog.app_artifact(target, loaded[0])),
                             "build_inputs": keys[f"{APP_BUILD_PREFIX}{app}"]}
    catalog = None
    if built:
        catalog = output / CATALOG_NAME
        app_catalog.write_repository_catalog(catalog, tuple(built), commit, root=root)
    document["catalog"] = None if catalog is None else os.fspath(catalog)
    document["applications"] = applications
    good = sorted(app for app, outcome in applications.items() if "executable" in outcome)
    bad = sorted(app for app in applications if app not in good)
    say(f"Built {len(good)} of {len(applications)} apps of {name} at {commit[:12]}"
        + (f"; not built: {listing(bad)}." if bad else "."))
    if good and not bad:
        record_first_build(store, seeddesk, name, repository.checkout, commit, say, root=root)
    return document


def record_first_build(store: Path | None, seeddesk: str, name: str, checkout: Path, commit: str,
                       say: Callable[[str], None], *, root: Path | None = None) -> None:
    """Ask SDScheduler, through the host-only admin socket, to record the first SeedDesk commit this clone commit
    built against. Inside the builder sandbox, which has no admin socket, the host builder records it."""

    if store is None:
        return
    try:
        if repository_head(checkout) != commit or not repository_is_clean(checkout):
            return
        admin_sock = sds.existing_admin_socket(root=root)
        if admin_sock is None:
            return
        reply = sds.record_first_build(seeddesk, name, commit, root=root, admin_sock_path=admin_sock)
        if reply.get("recorded"):
            say(f"Recorded SeedDesk {seeddesk[:12]} as the first commit {name} at {commit[:12]} built against, "
                "for chats' gates to compare with their own.")
    except (ModelError, OSError, sds.SchedulerError) as error:
        say(f"That {name} at {commit[:12]} built against SeedDesk {seeddesk[:12]} could not be recorded ({error}).")


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    commands = parser.add_subparsers(dest="command", required=True)
    runner = commands.add_parser("run", help="build one repository's apps")
    runner.add_argument("--root", type=Path, required=True)
    runner.add_argument("--repository", required=True)
    runner.add_argument("--output", type=Path, required=True)
    arguments = parser.parse_args(argv)
    return build(arguments.root.resolve(), arguments.repository, arguments.output.resolve(),
                 new_commit=os.environ.get(NEW_COMMIT_ENV) == "1")


if __name__ == "__main__":
    raise SystemExit(command_main(main))
