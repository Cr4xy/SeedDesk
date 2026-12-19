"""Minimal inputs for the real broker/check.sh publication regression: only the scheduler client and
Flake Gate/preflight are doubles. FIFOs hold jobs and the publication boundary deterministically
until the Rust test advances or mutates source.
"""
from __future__ import annotations

import json
import os
from pathlib import Path
import select
import shutil
import signal
import subprocess
import sys
import time

#: Where the fixture keeps a copy of the SDScheduler program the checkout it comes from built
#: (`pool_host_stand_in.sdscheduler_program`), which selects, keys and records the fixture gate's jobs. It is
#: committed with the fixture: the real gate's sandbox shows the chat's worktree, never the checkout it came from.
SDSCHEDULER_COPY = "scripts/publication-fixture-sdscheduler"

#: The Markdown the fixture's chat changes. A root-level Markdown file could be compiled into a standing program, so
#: its range is documentation only where the standing programs can be read; this tree copies their declarations with
#: the gate scripts, but not their sources. Markdown below docs/ is compiled into none of them.
NOTES = Path("docs/notes.md")


def prepare(root: Path, merges: int) -> None:
    from gate_script_fixture import copy_gate_scripts
    import atomic_file
    from pool_host_stand_in import sdscheduler_program

    copy_gate_scripts(root, "check.sh", stand_ins=("test-all.sh", "flake_gate.py"))
    shutil.copyfile(__file__, root / "scripts/publication_fixture.py")
    shutil.copy2(sdscheduler_program(), root / SDSCHEDULER_COPY)
    shutil.copyfile(Path(__file__).with_name("pool_host_stand_in.py"), root / "scripts/pool_host_stand_in.py")
    atomic_file.write_text(root / "scripts/test-all.sh",
        '#!/bin/sh\nset -eu\nexec python3 -B scripts/publication_fixture.py gate\n')
    (root / "scripts/test-all.sh").chmod(0o755)
    atomic_file.write_text(root / "scripts/flake_gate.py", "raise SystemExit(0)\n")
    atomic_file.write_text(root / "Makefile", "check:\n\t@./scripts/check.sh\n")
    (root / NOTES).parent.mkdir(exist_ok=True)
    atomic_file.write_text(root / NOTES, "base notes\n")
    atomic_file.write_text((root / NOTES).with_name("tjm.json"), json.dumps({
        NOTES.name: {"jobs": ["early", "changed"]},
    }) + "\n")
    atomic_file.write_text(root / "canonical.txt", "0\n")
    atomic_file.write_text(root / "TestJobDefinitions.json", json.dumps({
        "groups": {}, "hub_files": [], "jobs": [
            {"id": "early", "kind": "format", "description": "Unchanged inputs keep their proof.",
             "command": "mkdir -p target/fixture; echo early >> target/fixture/early-runs"},  # atomic-write: exempt read after the fixture gate passes
            {"id": "changed", "kind": "check", "description": "Both sides change these inputs.",
             "depends_on": ["early"],
             "command": f"python3 -B scripts/publication_fixture.py job {merges}"},
        ],
    }) + "\n")
    atomic_file.write_text(root / "tjm.json", json.dumps({
        "canonical.txt": {"jobs": ["changed"]},
    }) + "\n")


def hold(path: Path) -> None:
    os.mkfifo(path)
    with path.open() as release:
        release.read()


def job(merges: int) -> int:
    import atomic_file

    stage = Path("canonical.txt").read_text().strip()
    atomic_file.write_text(Path(f"target/fixture/{stage}-ready"), "ready\n")
    if stage != str(merges):
        hold(Path(f"target/fixture/job-{stage}"))
        raise AssertionError("the gate must stop this job before merging its changed inputs")
    head = subprocess.check_output(["git", "rev-parse", "HEAD"], text=True).strip()
    atomic_file.write_text(Path("target/fixture/completed-job.json"), json.dumps({
        "head": head, "parent_input": stage, "chat_input": NOTES.read_text(),
    }) + "\n")
    return 0


def _install_sdscheduler_stand_in(root: Path) -> None:
    """In-process SDScheduler double that runs submitted jobs locally in order and kills their
    process group on canonical refresh or collision. Pending jobs, keys, and recorded proofs come
    from the checkout's built SDScheduler binary.
    """
    import sdscheduler_client as sds
    from pool_host_stand_in import StandInSDScheduler

    os.environ["SEEDDESK_TEST_SDSCHEDULER"] = os.fspath((root / SDSCHEDULER_COPY).resolve())
    answers = StandInSDScheduler()
    for name in ("supports_feature", "plan", "flake_plan", "proof_status", "flake_status", "repository_acceptance",
                 "first_build"):
        setattr(sds, name, getattr(answers, name))
    sds.existing_admin_socket = lambda **_kwargs: None
    records = answers.offline()
    requests: dict[int, dict] = {}
    statuses: dict[int, dict] = {}
    next_id = [0]

    def submit(worktree: Path, *, jobs=None, base: str = "", assets=None, **_kwargs) -> dict:
        next_id[0] += 1
        req_id = next_id[0]
        # What SDScheduler would queue for these jobs: each one's key, and whether its pass records a proof.
        planned = records.run("dry-submit", document={
            "worktree": os.fspath(Path(worktree).resolve()), "base": base,
            "assets": list(assets) if assets is not None else [], "jobs": list(jobs or ())})
        requests[req_id] = {
            "worktree": Path(worktree),
            "jobs": list(jobs or ()),
            "planned": planned,
        }
        return {"id": req_id, "state": "active"}

    def record(planned: dict, job_id: str) -> None:
        item = next((entry for entry in planned["queue"] if entry["occurrence"] == job_id), None)
        case = planned["test_cases"].get(job_id) or {}
        if records.store is None or item is None or not item.get("record_proof") or case.get("environment") is None:
            return
        records.run("proofs", "record-job", document={"key": item["key"]})

    def follow_wait(req_id: int, *, on_line=None, on_poll=None, **_kwargs) -> sds.WaitOutcome:
        req = requests[req_id]
        worktree: Path = req["worktree"]
        definitions = json.loads((worktree / "TestJobDefinitions.json").read_text(encoding="utf-8"))
        commands = {entry["id"]: entry["command"] for entry in definitions["jobs"]}
        outcome = sds.WaitOutcome(request_id=req_id, state="passed", verdict={"done": True, "id": req_id, "state": "passed"})
        job_entries: list[dict] = []

        for job_id in req["jobs"]:
            command = commands[job_id]
            start_line = f"Starting {job_id} on local"
            outcome.lines.append(start_line)
            outcome.job_runners[job_id] = "local"
            if on_line is not None:
                on_line(start_line)

            began = time.monotonic()
            proc = subprocess.Popen(
                ["/bin/sh", "-c", command],
                cwd=worktree,
                stdin=subprocess.DEVNULL,
                stdout=subprocess.PIPE,
                stderr=subprocess.STDOUT,
                start_new_session=True,
            )
            cancelled = False
            try:
                assert proc.stdout is not None
                fd = proc.stdout.fileno()
                while True:
                    if on_poll is not None and on_poll():
                        cancelled = True
                        try:
                            os.killpg(proc.pid, signal.SIGKILL)
                        except ProcessLookupError:
                            pass
                        proc.wait()
                        break
                    readable, _, _ = select.select([fd], [], [], 0.05)
                    if readable:
                        chunk = os.read(fd, 4096)
                        if not chunk:
                            proc.wait()
                            break
                    elif proc.poll() is not None:
                        proc.wait()
                        break
            finally:
                if proc.stdout is not None:
                    proc.stdout.close()
                if proc.poll() is None:
                    try:
                        os.killpg(proc.pid, signal.SIGKILL)
                    except ProcessLookupError:
                        pass
                    proc.wait()

            elapsed = max(0.0, time.monotonic() - began)
            if cancelled:
                outcome.cancelled_by_poll = True
                outcome.state = "cancelled"
                outcome.verdict = {"done": True, "id": req_id, "state": "cancelled"}
                job_entries.append({"id": job_id, "state": "cancelled", "runner": "local"})
                statuses[req_id] = {"done": True, "id": req_id, "state": "cancelled", "jobs": job_entries}
                return outcome
            if proc.returncode == 0:
                finish_line = f"Finished {job_id} (exit 0, {elapsed:.2f} s)"
                outcome.lines.append(finish_line)
                outcome.job_durations[job_id] = elapsed
                if on_line is not None:
                    on_line(finish_line)
                job_entries.append({"id": job_id, "state": "passed", "runner": "local"})
                record(req["planned"], job_id)
            else:
                code = int(proc.returncode or 1)
                fail_line = f"Failed {job_id} (exit {code}, {elapsed:.2f} s)"
                outcome.lines.append(fail_line)
                outcome.failed_exits[job_id] = code
                if on_line is not None:
                    on_line(fail_line)
                outcome.state = "failed"
                outcome.verdict = {"done": True, "id": req_id, "state": "failed"}
                job_entries.append({"id": job_id, "state": "failed", "runner": "local"})
                statuses[req_id] = {"done": True, "id": req_id, "state": "failed", "jobs": job_entries}
                return outcome

        statuses[req_id] = {"done": True, "id": req_id, "state": "passed", "jobs": job_entries}
        return outcome

    def status(req_id: int | None = None, **_kwargs) -> dict:
        if req_id is not None and req_id in statuses:
            return statuses[req_id]
        return {"done": True, "jobs": [], "features": sorted(answers.features)}

    sds.submit = submit
    sds.follow_wait = follow_wait
    sds.status = status


def gate() -> int:
    import test_job_gate
    from process_scope import command_main

    Path("target/fixture").mkdir(parents=True, exist_ok=True)
    os.environ.pop("SEEDDESK_MUTATOR_WORKSPACE", None)
    # Real gate sandboxes mount the shared proof store read-only (host SDScheduler owns writes);
    # since the stand-in runs inside the sandbox, keep its proofs in a writable directory under
    # target/ that survives os.execv.
    standin_proofs = (Path.cwd() / "target/fixture/standin-proofs").resolve()
    standin_proofs.mkdir(parents=True, exist_ok=True)
    os.environ["SEEDDESK_PROOF_STORE"] = str(standin_proofs)
    _install_sdscheduler_stand_in(Path.cwd())
    status = command_main(test_job_gate.run,
        Path.cwd(), hand_over=None, full_repository=False)
    if status == test_job_gate.CANONICAL_MERGE_STATUS:
        # Like test-all.sh, keep this attempt and its proof store, but load
        # the merged gate in a fresh interpreter before planning again.
        sys.stdout.flush()
        os.execv(sys.executable, [sys.executable, "-B", __file__, "gate"])
    if status == 0:
        # Hold after all jobs passed, before check.sh's source/publication
        # check. A mutation here cannot be hidden by a later replan.
        boundary = Path("target/fixture/publication")
        os.mkfifo(boundary)
        print("publication-gate-jobs-passed", flush=True)
        with boundary.open() as release:
            release.read()
    return status


if __name__ == "__main__":
    operation = sys.argv[1]
    if operation == "prepare":
        prepare(Path(sys.argv[2]), int(sys.argv[3]))
    elif operation == "job":
        raise SystemExit(job(int(sys.argv[2])))
    elif operation == "gate":
        raise SystemExit(gate())
    else:
        raise SystemExit(f"unknown fixture operation: {operation}")
