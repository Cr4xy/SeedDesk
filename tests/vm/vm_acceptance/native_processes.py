"""Private native birth observation and batched pidfd retirement."""
from dataclasses import dataclass
import json
import shlex

from .application_operations import ProcessIdentity
from .operation import operation_scope


@dataclass(frozen=True)
class NativeProcessStatus:
    process: ProcessIdentity
    state: str
    reason: str = ""


def native_process_status(guest, processes, *, deadline, terminate=False, require_reaped=False):
    """Signal every verified birth before waiting for any one to terminate."""
    if type(terminate) is not bool:
        raise TypeError("native termination must be an explicit boolean")
    if type(require_reaped) is not bool or require_reaped and terminate:
        raise TypeError("native birth disappearance is an explicit read-only observation")
    processes = tuple(dict.fromkeys(processes))
    if any(type(process) is not ProcessIdentity for process in processes):
        raise TypeError("native retirement requires exact retained process births")
    if not processes:
        return ()
    with operation_scope(deadline, guest=guest):
        deadline.check("observing retained native processes")
        request = {"processes": [[p.pid, p.start_ticks] for p in processes],
                   "terminate": terminate, "seconds": deadline.remaining}
        if require_reaped:
            request["require_reaped"] = True
        # The retained native launch includes its privileged runuser parent.
        # Only retirement needs privilege; ordinary exit observations do not.
        program = "sudo -n python3" if terminate else "python3"
        result = guest.ssh(program + " -c " + shlex.quote(NATIVE_PROCESS_BATCH) + " "
                           + shlex.quote(json.dumps(request, separators=(",", ":"))))
        if result.returncode != 0:
            raise RuntimeError("native process observation exited unsuccessfully")
        rows = json.loads(result.stdout)
        if type(rows) is not list or len(rows) != len(processes):
            raise RuntimeError("native retirement omitted a requested process result")
        answer = []
        for process, row in zip(processes, rows):
            if (type(row) is not dict or type(row.get("pid")) is not int
                    or type(row.get("start_ticks")) is not int or row.get("pid") != process.pid
                    or row.get("start_ticks") != process.start_ticks
                    or row.get("state") not in {"live", "gone", "replaced", "error", "timed_out"}
                    or type(row.get("reason", "")) is not str
                    or len(row.get("reason", "")) > 256):
                raise RuntimeError("native retirement returned another process or invalid result")
            answer.append(NativeProcessStatus(process, row["state"], row.get("reason", "")))
        return tuple(answer)


NATIVE_PROCESS_BATCH = r'''
import errno, json, os, select, signal, sys, time
from pathlib import Path

def pin_process(pid):
    # Match scripts/process_scope.py::pin_process: on kernels before 6.16
    # (including guest 6.8), pidfd_open answers EINVAL when a reaped process-
    # group or session leader still has live members holding its number (or for
    # a non-leader thread TID), and ENOENT for a thread from 6.16. For pid > 0
    # each means no process has that number to pin; EINVAL for pid <= 0 stays
    # an error.
    try:
        return os.pidfd_open(pid)
    except OSError as error:
        if error.errno in (errno.EINVAL, errno.ENOENT) and pid > 0:
            raise ProcessLookupError(
                errno.ESRCH,
                f"no process {pid} to pin (the kernel answered {errno.errorcode[error.errno]})",
            ) from error
        raise

request = json.loads(sys.argv[1])
rows = []
leases = {}
poll = select.poll()
end = time.monotonic() + request["seconds"]
try:
    # Opening and validating all descriptors precedes signalling. A replacement
    # PID never inherits the retained birth's authority.
    for pid, birth in request["processes"]:
        row = {"pid": pid, "start_ticks": birth, "state": "error"}
        rows.append(row)
        descriptor = None
        registered = False
        try:
            if request.get("require_reaped", False):
                # pidfd readiness and a zombie state prove exit, not parent
                # reaping. Read the retained birth independently of any
                # desktop provider, and accept only its actual disappearance.
                fields = Path(f"/proc/{pid}/stat").read_text().rsplit(")", 1)[1].split()
                row["state"] = "live" if int(fields[19]) == birth else "replaced"
                continue
            descriptor = pin_process(pid)
            poll.register(descriptor, select.POLLIN)
            registered = True
            fields = Path(f"/proc/{pid}/stat").read_text().rsplit(")", 1)[1].split()
            if fields[0] in {"Z", "X", "x"}:
                row["state"] = "gone"
            elif int(fields[19]) != birth:
                row["state"] = "replaced"
            else:
                row["state"] = "live"
                leases[descriptor] = row
                descriptor = None
        except (FileNotFoundError, ProcessLookupError):
            row["state"] = "gone"
        except Exception as error:
            row["reason"] = str(error)[:256]
        finally:
            if descriptor is not None:
                if registered:
                    poll.unregister(descriptor)
                os.close(descriptor)
    if request["terminate"]:
        # No per-process wait here: one stubborn root cannot prevent another
        # owned root or peer from receiving its independent signal.
        for descriptor, row in list(leases.items()):
            try:
                signal.pidfd_send_signal(descriptor, signal.SIGTERM)
            except ProcessLookupError:
                row["state"] = "gone"
            except Exception as error:
                row["state"] = "error"
                row["reason"] = str(error)[:256]
            if row["state"] != "live":
                poll.unregister(descriptor)
        pending = {fd for fd, row in leases.items() if row["state"] == "live"}
        while pending:
            remaining = end - time.monotonic()
            for descriptor, _ in poll.poll(max(0, int(remaining * 1000))):
                if descriptor in pending:
                    leases[descriptor]["state"] = "gone"
                    pending.remove(descriptor)
                    poll.unregister(descriptor)
            if remaining <= 0 or time.monotonic() >= end:
                for descriptor in pending:
                    leases[descriptor]["state"] = "timed_out"
                break
    else:
        for descriptor, _ in poll.poll(0):
            if descriptor in leases:
                leases[descriptor]["state"] = "gone"
    print(json.dumps(rows))
finally:
    for descriptor in leases:
        os.close(descriptor)
'''
