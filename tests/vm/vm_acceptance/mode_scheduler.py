"""Bounded fork workers sharing one live, parent-owned image session."""

from __future__ import annotations

from collections.abc import Callable, Iterator
from contextlib import contextmanager
from dataclasses import dataclass
import os
from pathlib import Path
import signal
import sys
import tempfile
import time
from typing import BinaryIO

from .configuration import ARTIFACTS, CACHE
from .margins import MarginKind, bounded_wait
from .core import HostUnavailable, LayerTermination, arm_parent_death_signal, preflight

MAX_VM_WORKERS = 2
CANCEL_GRACE_SECONDS = 20.0
POLL_SECONDS = 0.05


from process_scope import (SIGNALS, CommandCancelled, cancellation_boundary, current_cancellation, process_tree_scope,
                           _children, _kill_tree, subreaper, reap_descendants, descendant_scope)
from bounded_scheduler import HOST_UNAVAILABLE_STATUS, exhausted_filesystem
import host_storage


def host_cannot_run_a_vm_layer() -> str | None:
    """Re-run preflight after a layer failure to distinguish a candidate failure from host
    unavailability (e.g. ENOSPC, which exits as an ordinary layer failure with no distinct status).
    """

    try:
        preflight()
    except HostUnavailable as unavailable:
        return str(unavailable)
    return exhausted_filesystem((ARTIFACTS.parent, CACHE, Path(tempfile.gettempdir())))


@dataclass
class ModeWorker:
    mode: str
    pid: int
    log: BinaryIO
    status: int | None = None
    cancelled: bool = False
    reported: bool = False
    # Whether this worker's exit has already been weighed against the host, so
    # one failure is asked about once however many polls observe it.
    classified: bool = False

    def poll(self) -> int | None:
        if self.status is None:
            waited, status = os.waitpid(self.pid, os.WNOHANG)
            if waited:
                code = os.waitstatus_to_exitcode(status)
                self.status = code if code >= 0 else 128 - code
        return self.status


def spawn_worker(mode: str, operation: Callable[[], int]) -> ModeWorker:
    """Return immediately; the child inherits the live session, never reopens it."""
    directory = os.environ.get("SEEDDESK_JOB_OUTPUT_DIRECTORY")
    if directory:
        try:
            log = tempfile.NamedTemporaryFile(mode="w+b", prefix="vm-worker-", suffix=".log",
                                               dir=directory, delete=False)
        except OSError:
            # A discoverable log is optional; retain the original output channel.
            log = tempfile.TemporaryFile(mode="w+b")
    else:
        log = tempfile.TemporaryFile(mode="w+b")
    sys.stdout.flush()
    sys.stderr.flush()
    owner_pid = os.getpid()
    try:
        pid = os.fork()
    except BaseException:
        log.close()
        raise
    if pid:
        worker = ModeWorker(mode, pid, log)
        if isinstance(log.name, str):
            try:
                print(f"[{mode}] live worker log: {log.name}", flush=True)
            except (OSError, ValueError, UnicodeError):
                pass
        return worker
    status = 1
    try:
        os.setsid()
        arm_parent_death_signal(owner_pid)
        os.dup2(log.fileno(), 1)
        os.dup2(log.fileno(), 2)
        # Replace redirected test streams as well as the ordinary CLI streams.
        sys.stdout = os.fdopen(1, "w", buffering=1, closefd=False)
        sys.stderr = os.fdopen(2, "w", buffering=1, closefd=False)
        with process_tree_scope():
            signal.pthread_sigmask(signal.SIG_UNBLOCK, SIGNALS)
            status = operation()
            if type(status) is not int or not 0 <= status <= 255:
                raise RuntimeError("VM worker returned an invalid exit status")
    except CommandCancelled as interruption:
        status = 128 + interruption.signal_number
    except LayerTermination as interruption:
        status = 128 + interruption.signum
    except KeyboardInterrupt:
        status = 130
    except HostUnavailable as unavailable:
        # Not a verdict about the candidate. The one status the scheduler
        # reads as "stop the whole attempt" rather than "run the rest".
        status = HOST_UNAVAILABLE_STATUS
        print(
            f"{mode} VM layer cannot run on this machine: {unavailable}",
            file=sys.stderr,
        )
    except BaseException as error:
        if host_storage.storage_error(error):
            status = host_storage.report(error)
        else:
            status = 1
            print(f"{mode} VM layer worker failed: {error}", file=sys.stderr)
    finally:
        # Even a broken log sink must never unwind into the forked copy of
        # the attempt and close/unlock its inherited image session.
        try:
            sys.stdout.flush()
            sys.stderr.flush()
        except BaseException:
            status = 1
        finally:
            os._exit(status)


def _cancel(workers: list[ModeWorker]) -> None:
    for worker in workers:
        if worker.poll() is None:
            worker.cancelled = True
            try:
                os.kill(worker.pid, signal.SIGTERM)
            except ProcessLookupError:
                pass
    with bounded_wait(MarginKind.HOST_PROCESS, CANCEL_GRACE_SECONDS) as wait:
        while any(worker.poll() is None for worker in workers):
            if wait.expired:
                break
            time.sleep(POLL_SECONDS)
        else:
            wait.matched = True
    for worker in workers:
        if worker.status is None:
            _kill_tree(worker.pid)
            worker.poll()


def _report(workers: list[ModeWorker]) -> None:
    # Replay whole logs in launch order; concurrent guest output never mixes
    # sentences, transport JSON, failure paths, or mode standing.
    for worker in workers:
        if worker.reported:
            continue
        if worker.status is None:
            break
        worker.reported = True
        outcome = "cancelled" if worker.cancelled else f"exit {worker.status}"
        print(f"[{worker.mode}] worker {outcome}", flush=True)
        worker.log.seek(0)
        for line in worker.log:
            print(f"[{worker.mode}] {line.decode('utf-8', errors='replace').rstrip()}", flush=True)


def _first_failure_status(records: list[ModeWorker], modes: tuple[str, ...]) -> int:
    """Report all failed workers in declared order, excluding cancelled workers from the return
    status so their abandonment signal never masks the failure that triggered cancellation.
    """

    failed = [
        worker
        for worker in sorted(records, key=lambda worker: modes.index(worker.mode))
        if worker.status not in (None, 0)
    ]
    if not failed:
        return 0
    subject = "layer" if len(failed) == 1 else "layers"
    print(
        f"{len(failed)} VM {subject} failed: "
        + ", ".join(
            f"{worker.mode} "
            + ("cancelled" if worker.cancelled else f"exit {worker.status}")
            for worker in failed
        )
        + ". Each kept its own retained artifacts, named above.",
        file=sys.stderr,
        flush=True,
    )
    concluded = [worker for worker in failed if not worker.cancelled]
    if any(worker.status == HOST_UNAVAILABLE_STATUS for worker in concluded):
        return HOST_UNAVAILABLE_STATUS
    return (concluded or failed)[0].status


@cancellation_boundary
def run_modes(
    modes: tuple[str, ...],
    spawn: Callable[[str], ModeWorker],
    *,
    workers: int,
    host_unavailable: Callable[[], str | None] = host_cannot_run_a_vm_layer,
) -> int:
    """Run all declared modes to completion (keeping each layer's artifacts) and return the first
    failure in declared order so multiple independent faults surface in one attempt; only
    HOST_UNAVAILABLE_STATUS or host_unavailable cancels siblings immediately.
    """

    if type(workers) is not int or not 1 <= workers <= MAX_VM_WORKERS:
        raise ValueError("a VM schedule requires one or two workers")
    if not modes or len(set(modes)) != len(modes):
        raise ValueError("a VM schedule requires distinct modes")
    records: list[ModeWorker] = []
    abandoned: str | None = None
    host_failed = False
    cancellation = current_cancellation()
    try:
        with process_tree_scope():
            try:
                next_mode = 0
                while next_mode < len(modes) or any(w.status is None for w in records):
                    cancellation.checkpoint()
                    # Observe every ready failure before filling even one slot.
                    for worker in records:
                        worker.poll()
                    _report(records)
                    for worker in records:
                        if worker.status in (None, 0) or worker.classified:
                            continue
                        worker.classified = True
                        if abandoned is not None:
                            continue
                        if worker.status == HOST_UNAVAILABLE_STATUS:
                            host_failed = True
                            abandoned = (
                                f"the {worker.mode} layer established that this "
                                "machine cannot run a VM layer at all"
                            )
                        else:
                            abandoned = host_unavailable()
                            host_failed = abandoned is not None
                    if abandoned is not None:
                        print(
                            "Not running the rest of this VM attempt: "
                            f"{abandoned}",
                            file=sys.stderr,
                            flush=True,
                        )
                        break
                    active = sum(w.status is None for w in records)
                    # VKMS remains a barrier so the cheapest layer is still the
                    # first one reported, but a VKMS failure no longer withholds
                    # the layers behind it.
                    barrier = any(w.mode == "vkms" and w.status is None for w in records)
                    if next_mode < len(modes) and active < workers and not barrier:
                        mode = modes[next_mode]
                        print(f"[{mode}] starting VM worker (limit {workers})", flush=True)
                        # No signal can land between fork and ownership registration.
                        mask = signal.pthread_sigmask(signal.SIG_BLOCK, SIGNALS)
                        try:
                            records.append(spawn(mode))
                        finally:
                            signal.pthread_sigmask(signal.SIG_SETMASK, mask)
                        next_mode += 1
                        continue
                    if active:
                        time.sleep(POLL_SECONDS)
            finally:
                with cancellation.defer():
                    _cancel(records)
    finally:
        with cancellation.defer():
            try:
                _report(records)
            finally:
                for worker in records:
                    worker.log.close()
                from .failure_artifacts import run_vm_artifact_janitor
                run_vm_artifact_janitor()

    status = _first_failure_status(records, modes)
    return HOST_UNAVAILABLE_STATUS if host_failed else status
