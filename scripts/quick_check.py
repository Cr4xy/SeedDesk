#!/usr/bin/env python3
"""Check the Rust packages affected by this range, including dirty edits.

Runs the existing pending all-target Clippy and production check jobs, under
their exact feature and manifest selections, through SDScheduler. Uses the
ordinary mappings and declared comparison base, including configured asset
repositories. No test, runtime build, proof publication or acceptance.
"""

from __future__ import annotations

import argparse
import os
from pathlib import Path
import sys

SCRIPTS = Path(__file__).resolve().parent
if os.fspath(SCRIPTS) not in sys.path:
    sys.path.insert(0, os.fspath(SCRIPTS))

import sdscheduler_client as sds
import test_job_gate as gate
from process_scope import command_main
from test_job_runner import RunnerError


def is_compile_check_job(job_id: str, kind: str) -> bool:
    return kind == "check" and job_id.startswith(("clippy-", "check-production-"))


def run(root: Path, *, list_only: bool = False, say=print, host=None) -> int:
    del host
    if sds.inside_scheduler_job():
        raise gate.GateError("make quick-check plans through SDScheduler, which a scheduled job cannot reach; "
                             "run make quick-check itself rather than inside make focused or another job")
    # SDScheduler compares the working tree, edits included, with the base and reads no proof.
    plan = gate.plan_app_builds(root, None, (), compile_checks=True)
    if not list_only and plan.jobs:
        from app_location import HOST_REPOSITORIES_ENVIRONMENT
        original_inputs = os.environ.get(HOST_REPOSITORIES_ENVIRONMENT)
        gate.pin_asset_repository_clones(root, say)
        if original_inputs != os.environ.get(HOST_REPOSITORIES_ENVIRONMENT):
            plan = gate.plan_app_builds(root, None, (), compile_checks=True)
    if any(not is_compile_check_job(item.job.id, item.job.kind) for item in plan.jobs):
        raise gate.GateError("A compile check depends on a build or another kind of job; "
                             "use make check for that prerequisite.")
    job_pairs = [(item.id, item.job.command) for item in plan.jobs]
    say("Rust compile feedback: pending Clippy and production checks, including uncommitted edits. "
        "No tests or builds run, no proofs are written, and nothing is accepted.")
    for jid, command in job_pairs:
        say(f"  {jid}: {command}")
    if list_only or not job_pairs:
        return 0
    # Compile feedback keeps the caller's standing (class, chat-list row, queue) as
    # sds.submit resolves it; it never promotes the chat ahead of another one.
    reply = sds.submit(
        root,
        jobs=[jid for jid, _cmd in job_pairs],
        dirty=True,
        ignore_proofs=True,
        record_proofs=False,
        keep_going=False,
        assets=sds.asset_entries(root, include_base=False),
        replaceable=False,
        root=root,
    )
    req_id = int(reply["id"])
    outcome = sds.follow_wait(req_id, on_line=say, root=root)
    if outcome.signal_number is not None:
        status = 128 + outcome.signal_number
    elif outcome.state == "passed":
        status = 0
    elif outcome.state == "cancelled":
        status = 130
    else:
        from test_failure_diagnostics import FailureLog
        try:
            req_status = sds.status(req_id, root=root, auto_start=False)
            for entry in req_status.get("jobs", ()):
                if entry.get("state") == "failed":
                    jid = str(entry.get("id") or "job")
                    result = sds.read_failed_log_text(root, jid, req_id=req_id, entry=entry)
                    log_path, text = result
                    kept = getattr(result, "kept", None)
                    if log_path is not None:
                        say(sds.format_kept_log_line(jid, log_path, kept))
                    if text:
                        for line in text.splitlines()[-80:]:
                            say(f"    {line}")
                        diag = (
                            FailureLog(log_path)
                            if (log_path is not None and log_path.is_file())
                            else FailureLog.from_text(text, log_path or Path(f"{jid}.log"))
                        )
                        if log_path is not None and log_path.is_file():
                            diag.read(final=True)
                        for block in diag.blocks(jid):
                            say(block)
        except sds.SchedulerError:
            pass
        status = 1
    say(f"Rust compile feedback {'passed' if status == 0 else 'failed'}. "
        "This diagnostic accepts nothing; finish with the required Flake Gate and make check.")
    return status


def main(argv=None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--root", type=Path, default=SCRIPTS.parent)
    parser.add_argument("--list", action="store_true", help="show affected compile jobs without running them")
    arguments = parser.parse_args(argv)
    try:
        return run(arguments.root.resolve(), list_only=arguments.list,
                   say=lambda text: print(text, flush=True))
    except (gate.GateError, gate.ModelError, gate.PendingError, sds.SchedulerError, RunnerError, OSError) as error:
        print(f"Rust compile feedback could not run: {error}", file=sys.stderr)
        return gate.ERROR_STATUS


if __name__ == "__main__":
    raise SystemExit(command_main(main))
