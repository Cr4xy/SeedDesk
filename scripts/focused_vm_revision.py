"""Run a revision's own focused VM harness at that exact commit.

Only the authenticated focused-VM broker's isolated worker calls ``run``.
Outside an SDScheduler job, while SDScheduler serves this repository, it asks
SDScheduler to run the revision's ``scripts/test-vm.sh`` at the commit itself:
the job's checkout is that commit of this repository, with its Git data, which
the harness reads. Inside a job, where nothing more can be placed, or with no
SDScheduler serving the repository, the harness runs here in a disposable
checkout whose private Git metadata borrows this repository's object database,
without a clone, fetch, linked worktree, or shared-ref write. The original
checkout is read only to Git. The existing broker operation owns cancellation
and provides no acceptance handoff or proof. This driver retains diagnostic
evidence only.
"""
from __future__ import annotations

import argparse
import json
import os
from pathlib import Path
import re
import shutil
import stat
import subprocess
import sys
import uuid

from process_scope import CommandCancelled, cancellation_scope, supervise
import atomic_file

STORE = Path(".artifacts/focused-vm-revisions")
GENERATED = (".artifacts", "target", "tests/vm/artifacts", "tests/vm/cache")
SELECTION = ("VM_MODE", "VM_CASE", "VM_REPEAT", "VM_REPEAT_FIRST", "VM_PROFILE", "VM_SEED", "VM_KEEP_GOING")


def git(root: Path, *arguments: str) -> str:
    environment = {key: value for key, value in os.environ.items()
                   if not key.startswith("GIT_")}
    environment.update(GIT_OPTIONAL_LOCKS="0", GIT_NO_REPLACE_OBJECTS="1",
                       GIT_TERMINAL_PROMPT="0", GIT_NO_LAZY_FETCH="1")
    result = subprocess.run(
        ["git", "-c", "core.hooksPath=/dev/null", "-c", "protocol.allow=never",
         "-C", str(root), *arguments],
        env=environment, stdin=subprocess.DEVNULL, capture_output=True, text=True,
        check=False,
    )
    if result.returncode:
        raise ValueError(result.stderr.strip() or "Git could not inspect the local revision")
    return result.stdout.strip()


def resolve(root: Path, revision: str) -> str:
    if not revision or len(revision) > 256 or any(ord(c) < 32 for c in revision):
        raise ValueError("VM_REVISION must name a commit reachable in this repository")
    try:
        commit = git(root, "rev-parse", "--verify", "--end-of-options", revision + "^{commit}")
        if not re.fullmatch(r"[0-9a-f]{40}", commit):
            raise ValueError("not an exact commit")
        # Object existence alone would admit a dangling commit. Local refs
        # (including other chats and integration) and this HEAD are the roots.
        refs = git(root, "for-each-ref", "--format=%(refname)", "--contains=" + commit)
        if not refs:
            git(root, "merge-base", "--is-ancestor", commit, "HEAD")
    except ValueError as error:
        raise ValueError(
            "VM_REVISION must name a commit reachable in this repository; "
            "external repositories and unreachable objects are not supported"
        ) from error
    return commit


def check_revision(root: Path, commit: str) -> None:
    """Refuse a revision this driver cannot run, reading it only through Git."""
    # Never populate cache/output namespaces from source, or let a gitlink or
    # symlink make the revision's checkout reach somewhere else.
    entries = git(root, "ls-tree", "-rz", "--full-tree", commit).split("\0")
    harness = False
    for entry in filter(None, entries):
        metadata, path = entry.split("\t", 1)
        if metadata.split()[0] not in ("100644", "100755") or any(
            path == prefix or path.startswith(prefix + "/") for prefix in GENERATED
        ):
            raise ValueError("The selected revision contains an unsupported source entry: " + path)
        harness = harness or path == "scripts/test-vm.sh"
    if not harness:
        raise ValueError("The selected revision has no focused VM harness (scripts/test-vm.sh)")
    frontend = git(root, "cat-file", "blob", commit + ":scripts/test-vm.sh")
    for option in SELECTION[1:]:
        if option == "VM_KEEP_GOING" and os.environ.get(option) != "1":
            continue
        if os.environ.get(option) and not re.search(r"\b" + option + r"\b", frontend):
            raise ValueError(f"The selected revision's focused VM harness does not support {option}")


def prepare(root: Path, source: Path, commit: str) -> None:
    check_revision(root, commit)
    objects = git(root, "rev-parse", "--path-format=absolute", "--git-path", "objects")
    source.mkdir()
    git(source, "init", "--quiet", "--template=", "--initial-branch=diagnostic")
    atomic_file.write_text(source / ".git/objects/info/alternates", objects + "\n")
    git(source, "checkout", "--quiet", "--detach", commit)
    (source / ".git/info").mkdir(exist_ok=True)
    atomic_file.write_text(source / ".git/info/exclude", "".join("/" + path + "\n" for path in GENERATED))
    if git(source, "rev-parse", "HEAD") != commit:
        raise ValueError("The diagnostic checkout names a different revision")


def child_environment(source: Path) -> dict[str, str]:
    # No attempt history, checkpoint, proof or outer make override belongs to
    # this diagnostic. Hardware/cache/pool capabilities stay broker supplied.
    environment = {
        key: value for key, value in os.environ.items()
        if not key.startswith(("GIT_", "SEEDDESK_GATE_", "SEEDDESK_BUILD_TIMING_"))
        and key not in ("MAKEFLAGS", "MFLAGS", "MAKEOVERRIDES", "VM_REVISION")
    }
    environment.update(
        SEEDDESK_PROJECT_ROOT=str(source), SEEDDESK_MUTATOR_WORKTREE=str(source),
        CARGO_TARGET_DIR=str(source / "target"), VM_REVISION="",
        GIT_NO_REPLACE_OBJECTS="1", GIT_OPTIONAL_LOCKS="0",
        PYTHONDONTWRITEBYTECODE="1",
    )
    return environment


def scheduler_serves(root: Path) -> bool:
    if os.environ.get("SEEDDESK_JOB_ID") or not (root / "scripts/sdscheduler_client.py").is_file():
        return False
    # Imported here: `app_frames.py` imports this module without needing it.
    from sdscheduler_client import socket_path
    try:
        return stat.S_ISSOCK(socket_path(root=root).stat().st_mode)
    except OSError:
        return False


def placement(root: Path, commit: str, directory: Path) -> list[str]:
    """SDScheduler run of the revision's own harness at commit, checking out that commit with its
    Git data and returning .artifacts into directory.
    """
    import focused_vm_runtime

    command = [sys.executable, "-B", str(root / "scripts/sdscheduler_client.py"), "run",
               "--root", str(root), "--commit", commit, "--kind", "vm",
               "--label", "test-vm-" + os.environ["VM_MODE"], "--print-log",
               "--export-evidence", "--export-dir", str(directory)]
    for name in SELECTION:
        command += ["--pass-env", name]
    reuse_env = focused_vm_runtime.scheduler_reuse_environment(
        root, vm_mode=os.environ["VM_MODE"], vm_case=os.environ.get("VM_CASE", ""), commit=commit,
    )
    for name, value in sorted(reuse_env.items()):
        command += ["--env", f"{name}={value}"]
    return command + ["--", "./scripts/test-vm.sh"]


def placement_environment() -> dict[str, str]:
    # The client reaches SDScheduler with this run's own environment; no Git
    # setting or outer revision selection belongs to it.
    environment = {key: value for key, value in os.environ.items()
                   if not key.startswith("GIT_") and key != "VM_REVISION"}
    environment["PYTHONDONTWRITEBYTECODE"] = "1"
    return environment


def save_result(directory: Path, record: dict) -> None:
    pending = directory / "result.pending"
    atomic_file.write_text(pending, json.dumps(record, indent=2) + "\n")
    pending.replace(directory / "result.json")


def retire_source(directory: Path, output) -> None:
    source = directory / "source"
    if not source.exists():
        return
    # The broker has either completed the child scope or destroyed its entire
    # namespace before a later diagnostic enters recovery. Use the revision's
    # ordinary lease-aware janitor before deleting its disposable checkout.
    artifacts = source / "tests/vm/artifacts"
    helper = source / "scripts/host_storage.py"
    if artifacts.exists() and helper.is_file():
        result = supervise([sys.executable, "-B", str(helper), "clean-vm"],
                           cwd=source, environment=child_environment(source),
                           output=output, merge_stderr=True)
        if result.exit_code:
            raise ValueError("Could not clean stopped VM inputs; retained " + str(source))
    if artifacts.exists():
        artifacts.rename(directory / "artifacts")
    for relative in ("vm-margins", "vm-observations", "vm-repetitions", "performance/vm", "vm-case-chains"):
        evidence = source / ".artifacts" / relative
        if evidence.exists():
            retained = directory / "measurements" / relative
            retained.parent.mkdir(parents=True, exist_ok=True)
            evidence.rename(retained)
    shutil.rmtree(source)


def run(root: Path, revision: str) -> int:
    if (os.environ.get("SEEDDESK_MUTATOR_BUILD_BROKER_ACTIVE") != "1"
            or os.environ.get("SEEDDESK_ISOLATED_VALIDATION") != "1"
            or any(name in os.environ for name in (
                "SEEDDESK_MUTATOR_BUILD_SOCKET", "SEEDDESK_MUTATOR_BUILD_CREDENTIAL",
                "SEEDDESK_MUTATOR_BUILD_CLIENT"))):
        raise ValueError("A revision diagnostic must run through the isolated focused VM broker")
    # Imported here: `app_frames.py` imports this module without needing it.
    from host_storage import vm_cache_directory
    commit = resolve(root, revision)
    store = root / STORE
    # Broker operations for this chat are serial. A previous interrupted
    # sandbox is gone before this one starts; recover only our derived runs.
    for previous in sorted(store.glob("[0-9a-f]" * 40 + "/run-*/result.json")):
        directory = previous.parent
        if (directory / "source").exists():
            retire_source(directory, lambda line: print(line, end="", flush=True))
        record = json.loads(previous.read_text())
        if record["status"] == "running":
            record["status"] = "interrupted"
            save_result(directory, record)
    directory = store / commit / ("run-" + uuid.uuid4().hex)
    directory.mkdir(parents=True)
    source = directory / "source"
    record = dict(schema="seeddesk-focused-vm-revision-v1", accepted=False,
                  source_commit=commit, mode=os.environ["VM_MODE"],
                  case=os.environ.get("VM_CASE", ""),
                  selection={name: os.environ.get(name, "") for name in (
                      "VM_REPEAT", "VM_REPEAT_FIRST", "VM_PROFILE", "VM_SEED")},
                  status="running", exit_code=None)
    if os.environ.get("VM_KEEP_GOING") == "1":
        record["selection"]["VM_KEEP_GOING"] = "1"
    save_result(directory, record)
    print(f"Focused VM diagnostic at {commit}. Evidence: {directory}", flush=True)
    with (directory / "output.log").open("w") as log:  # atomic-write: exempt a live log, appended to as it runs
        def output(line):
            log.write(line)
            log.flush()
            print(line, end="", flush=True)

        output(f"Diagnostic source: {commit}; {record['mode']}/{record['case'] or '(whole layer)'}; accepted false\n")
        try:
            with cancellation_scope():
                if scheduler_serves(root):
                    check_revision(root, commit)
                    result = supervise(placement(root, commit, directory), cwd=root,
                                       environment=placement_environment(), output=output,
                                       merge_stderr=True)
                    record["exit_code"] = result.exit_code
                    record["status"] = "passed" if result.exit_code == 0 else "failed"
                    return result.exit_code
                prepare(root, source, commit)
                # Repetitions may reuse this revision's compilation cache.
                # Another revision must never inherit obsolete published
                # executables from an older harness's output conventions.
                for relative, cache_name in (("target", "target"),
                                             (".artifacts/fault-target", "fault-target")):
                    cache = store / commit / "build" / cache_name
                    cache.mkdir(parents=True, exist_ok=True)
                    link = source / relative
                    link.parent.mkdir(parents=True, exist_ok=True)
                    link.symlink_to(cache, target_is_directory=True)
                # The broker shows its shared, identity-checked VM image/package
                # cache at `SEEDDESK_VALIDATION_VM_CACHE`; link the revision's
                # checkout to it.
                vm_cache = vm_cache_directory(root)
                vm_cache.mkdir(parents=True, exist_ok=True)
                vm_cache_link = source / "tests/vm/cache"
                vm_cache_link.parent.mkdir(parents=True, exist_ok=True)
                vm_cache_link.symlink_to(vm_cache, target_is_directory=True)
                result = supervise(["/bin/sh", "scripts/test-vm.sh"], cwd=source,
                                   environment=child_environment(source), output=output,
                                   merge_stderr=True)
                record["exit_code"] = result.exit_code
                record["status"] = "passed" if result.exit_code == 0 else "failed"
                return result.exit_code
        except CommandCancelled as error:
            record.update(status="cancelled", exit_code=128 + error.number)
            return 128 + error.number
        except BaseException as error:
            record.update(status="failed", error=str(error))
            raise
        finally:
            # The process owner restored signal handling and reaped its whole
            # child tree. Cleanup has an independent cancellation scope.
            try:
                retire_source(directory, output)
            except BaseException as error:
                record.update(status="cleanup-failed", cleanup_error=str(error))
                raise
            finally:
                save_result(directory, record)


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("operation", choices=("resolve", "run"))
    parser.add_argument("revision")
    args = parser.parse_args()
    root = Path(__file__).resolve().parents[1]
    try:
        if args.operation == "resolve":
            print(resolve(root, args.revision))
            return 0
        return run(root, args.revision)
    except CommandCancelled as error:
        return 128 + error.number
    except (ValueError, OSError) as error:
        print(str(error), file=sys.stderr)
        return 2


if __name__ == "__main__":
    raise SystemExit(main())
