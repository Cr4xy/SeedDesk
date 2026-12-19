"""Runner-private retained physical input: keep inert owner in cleanup set before start(), pass
scenario deadline to operations and independent retirement deadline to retire() on every exit. Never
exposed to ordinary cases.
"""
from __future__ import annotations

import copy
import json
from pathlib import Path
import shlex
import subprocess
import tempfile
import uuid

from physical_input_service import FAILURES, InputFailure, JsonPipe, SCHEMA, allocation_id, uint
from .operation import operation_scope
from .scenario_transport import check_business_input, check_transport
import atomic_file


class _Budget:
    def __init__(self, deadline):
        self.deadline = deadline

    def remaining(self):
        self.deadline.check("physical input transport")
        return self.deadline.remaining


class PhysicalInputProducer:
    """One guest helper birth and device; no reconnect or business replay."""

    def __init__(self, guest, *, kind="keyboard", allocation=None):
        if kind not in {"keyboard", "relative"}:
            raise ValueError("physical input has no qualified device kind")
        self._guest = guest
        self.allocation = allocation_id(allocation or uuid.uuid4().hex)
        self.kind = kind
        self._process = None
        self._diagnostic = None
        self._failure = None
        self._pipe = None
        self._birth = None
        self._token = None
        self._ready = None
        self._join = None
        self._witness = None
        self._started = False
        self._failed = False
        self._retired = False
        self._last_consumed = None
        self._device_removed = False

    def _check(self, deadline):
        if not self._started or self._failed or self._retired:
            raise InputFailure("order")
        deadline.check("physical input owner")
        self._token.check()
        check_transport(self._guest)

    def _poison(self, error=None):
        self._failed = True
        if self._failure is None and error is not None:
            self._failure = error
        if self._join is not None:
            self._join.retire()
        if self._process is not None and self._process.stdin is not None:
            try:
                self._process.stdin.close()
            except OSError:
                # Retain the process birth for independent pidfd retirement.
                pass

    def _exchange(self, request, deadline):
        self._check(deadline)
        self._pipe.write(request, _Budget(deadline))
        return self._pipe.read(_Budget(deadline))

    def start(self, *, deadline):
        """Publish a birth before create, then return zero-input device readiness."""
        if self._started or self._retired:
            raise InputFailure("order")
        check_transport(self._guest)
        deadline.check("starting physical input")
        self._started = True
        self._token = self._guest.observation_authority.capture()
        source = (Path(__file__).resolve().parents[1] / "physical_input_service.py").read_text()
        command = ("exec sudo -n /usr/bin/python3 -u -c " + shlex.quote(source)
                   + " " + self.allocation + " " + self.kind
                   + " " + shlex.quote(str(deadline.remaining)))
        try:
            self._diagnostic = tempfile.TemporaryFile()
            with operation_scope(deadline, guest=self._guest):
                self._process = self._guest.ssh_transport.open_channel(
                    command, stdin=subprocess.PIPE, stderr=self._diagnostic)
            self._pipe = JsonPipe(self._process.stdout.fileno(), self._process.stdin.fileno())
            starting = self._pipe.read(_Budget(deadline))
            fields = {"pid", "start_ticks", "parent_pid", "parent_start_ticks"}
            if (type(starting) is not dict
                    or set(starting) != fields | {"schema", "state", "allocation"}
                    or starting["schema"] != SCHEMA or starting["state"] != "starting"
                    or starting["allocation"] != self.allocation
                    or any(not uint(starting[field]) for field in fields)):
                raise InputFailure("identity")
            # Custody exists before the first request that can create a device.
            self._birth = {field: starting[field] for field in fields}
            ready = self._exchange({"operation": "create", "allocation": self.allocation}, deadline)
            if (type(ready) is not dict or ready.get("schema") != SCHEMA
                    or ready.get("state") != "ready" or ready.get("allocation") != self.allocation
                    or ready.get("device_kind") != self.kind or ready.get("clock") != "monotonic"
                    or ready.get("repeat") != "disabled" or type(ready.get("produced_reports")) is not int
                    or ready["produced_reports"] != 0 or not uint(ready.get("kernel_device"))
                    or not uint(ready.get("kernel_input_id"), zero=True)
                    or any(ready.get(field) != value for field, value in self._birth.items())):
                raise InputFailure("identity")
            self._ready = copy.deepcopy(ready)
            return copy.deepcopy(ready)
        except BaseException as error:
            self._poison(error)
            raise

    def bind(self, join, *, deadline):
        """Pin the actual admitted device arrival before authorizing an edge."""
        from .input_receipts import OwnedInputJoin

        try:
            self._check(deadline)
            if self._join is not None or type(join) is not OwnedInputJoin or self._ready is None:
                raise InputFailure("order")
            binding = join.binding
            if (binding.get("allocation") != self.allocation
                    or binding.get("kernel_device") != self._ready["kernel_device"]
                    or binding.get("kernel_input_id") != self._ready["kernel_input_id"]):
                raise InputFailure("identity")
            self._join = join
            answer = self._exchange({"operation": "bind", **binding}, deadline)
            if answer != {"state": "bound", **binding}:
                raise InputFailure("identity")
        except BaseException as error:
            self._poison(error)
            raise

    def emit(self, batch_id, report, *, deadline):
        """Admit exactly one key edge or pure relative report, then submit once."""
        try:
            self._check(deadline)
            check_business_input(self._guest)
            if self._join is None or self._device_removed:
                raise InputFailure("order")
            self._join.admit(batch_id, report)
            self._witness = self._exchange({"operation": "emit", "allocation": self.allocation,
                                           "batch_id": batch_id, "reports": [report]}, deadline)
            return copy.deepcopy(self._witness)
        except BaseException as error:
            self._poison(error)
            raise

    def consumed(self, observation):
        """Read broker/generation completion separately from the kernel witness."""
        try:
            if self._failed or self._retired or self._join is None or self._witness is None:
                raise InputFailure("order")
            self._token.check()
            return self._join.consumed(observation, self._witness)
        except BaseException as error:
            self._poison(error)
            raise

    def acknowledge(self, receipt, *, deadline):
        try:
            self._check(deadline)
            if self._join is None:
                raise InputFailure("order")
            acknowledgement = self._join.acknowledgement(receipt)
            answer = self._exchange({"operation": "ack", **acknowledgement}, deadline)
            expected = {"state": "acknowledged", "allocation": self.allocation,
                        **{name: acknowledgement[name] for name in ("batch_id", "serial", "device_serial")}}
            if answer != expected:
                raise InputFailure("identity")
            self._join.acknowledged(receipt)
            self._last_consumed = receipt
            self._witness = None
        except BaseException as error:
            self._poison(error)
            raise

    def remove_held(self, *, deadline):
        """Unplug this held keyboard once (reply only means device destruction); helper stays alive
        until removed() observes broker/generation removal before retiring, while EOF/failure uses
        independent retirement.
        """
        try:
            self._check(deadline)
            check_business_input(self._guest)
            if (self.kind != "keyboard" or self._device_removed or self._witness is not None
                    or self._last_consumed is None or self._join is None):
                raise InputFailure("order")
            last = self._last_consumed
            request = {**self._join.binding, "serial": last.serial,
                       "device_serial": last.device_serial}
            # Revoke business input before the sole destruction request.
            self._device_removed = True
            answer = self._exchange({"operation": "remove_held", **request}, deadline)
            expected = {"state": "device_removed", **request}
            if (type(answer) is not dict or set(answer) != set(expected)
                    or any(type(answer[key]) is not type(value) or answer[key] != value
                           for key, value in expected.items())):
                raise InputFailure("identity")
        except BaseException as error:
            self._poison(error)
            raise

    def removed(self, observation):
        """Actual same-lifetime removal, including its complete settled prefix."""
        from .input_receipts import consumed_device_removal

        try:
            if self._failed or self._retired or not self._device_removed or self._last_consumed is None:
                raise InputFailure("order")
            last = self._last_consumed
            receipt = consumed_device_removal(observation, last.device)
            if receipt is None:
                return None
            if (receipt.serial <= last.serial or receipt.device_serial is None
                    or receipt.device_serial <= last.device_serial):
                raise InputFailure("identity")
            # libinput may emit releases while removing the held device. The
            # complete prefix covers them; no guessed one-event mapping does.
            settled = observation.desktop["input"].get("settled")
            if settled is None or settled["serial"] < receipt.serial:
                return None
            return receipt
        except BaseException as error:
            self._poison(error)
            raise

    def retire(self, *, deadline):
        """Release/destroy without business ACK and reap this exact channel: after EOF, a separate
        guest command validates the retained birth via pidfd and ends it (no guessed PIDs or input
        contents; broken channel cannot mask retirement).
        """
        if self._retired:
            return
        self._poison()
        errors = []
        remote_failure = None
        process = self._process
        try:
            if self._birth is not None:
                # Reserve part of the independent cleanup deadline for local
                # SSH retirement even if the remote observation channel stalls.
                remote_deadline = deadline.cap(deadline.remaining / 2, dilate=False)
                request = {**self._birth, "seconds": remote_deadline.remaining * .9}
                remote_failure = {"phase": "transport", "failure": "unavailable", "errno": None,
                                  "exit_status": None,
                                  "pid": request["pid"], "start_ticks": request["start_ticks"]}
                with operation_scope(remote_deadline, guest=self._guest):
                    reply = self._guest.ssh("sudo -n /usr/bin/python3 -c " + shlex.quote(RETIRE)
                        + " " + shlex.quote(json.dumps(request)), check=False)
                remote_failure.update(phase="reply", failure="invalid")
                valid_status = type(reply.returncode) is int and -128 <= reply.returncode <= 255
                if valid_status:
                    remote_failure["exit_status"] = reply.returncode
                try:
                    value = json.loads(reply.stdout) if len(reply.stdout.encode()) <= 1024 else None
                except (ValueError, UnicodeError):
                    value = None
                if (not valid_status or reply.returncode != 0 or type(value) is not dict
                        or set(value) != {"retired"} or value["retired"] is not True):
                    if (type(value) is dict
                            and set(value) == {"retired", "phase", "failure", "errno", "pid", "start_ticks"}
                            and value["retired"] is False
                            and type(value["phase"]) is str
                            and value["phase"] in {"birth", "pidfd", "signal", "exit", "reap"}
                            and type(value["failure"]) is str
                            and value["failure"] in {"os_error", "proc_format", "exit_deadline", "reap_deadline", "internal"}
                            and (value["errno"] is None or type(value["errno"]) is int and 1 <= value["errno"] <= 4095)
                            and type(value["pid"]) is int and value["pid"] == request["pid"]
                            and type(value["start_ticks"]) is int and value["start_ticks"] == request["start_ticks"]):
                        remote_failure.update({key: value[key] for key in (
                            "phase", "failure", "errno", "pid", "start_ticks")})
                    raise InputFailure("cleanup")
                remote_failure = None
        except BaseException as error:
            errors.append(error)
        finally:
            if process is not None:
                for stream in (process.stdin, process.stdout, process.stderr):
                    if stream is not None:
                        try:
                            stream.close()
                        except BaseException as error:
                            errors.append(error)
                try:
                    process.wait(timeout=deadline.remaining / 2)
                except subprocess.TimeoutExpired:
                    process.terminate()
                    try:
                        process.wait(timeout=deadline.remaining / 2)
                    except subprocess.TimeoutExpired:
                        process.kill()
                        try:
                            process.wait(timeout=deadline.remaining)
                        except BaseException as error:
                            errors.append(error)
                    except BaseException as error:
                        errors.append(error)
                except BaseException as error:
                    errors.append(error)
            if self._diagnostic is not None:
                try:
                    self._diagnostic.seek(0)
                    diagnostic = self._diagnostic.read(1025)
                    if self._failure is not None and len(diagnostic) <= 1024:
                        try:
                            value = json.loads(diagnostic)
                        except (ValueError, UnicodeError):
                            value = None
                        if (type(value) is dict and set(value) == {"physical_input_failure", "cleanup_failed"}
                                and type(value["physical_input_failure"]) is str
                                and value["physical_input_failure"] in FAILURES
                                and type(value["cleanup_failed"]) is bool):
                            self._failure.add_note("guest physical input failed: " + value["physical_input_failure"])
                            if value["cleanup_failed"]:
                                self._failure.add_note("guest input release also failed")
                except OSError:
                    pass
                finally:
                    try:
                        self._diagnostic.close()
                    except OSError:
                        pass
                    self._diagnostic = None
        if errors:
            error = InputFailure("cleanup")
            for secondary in errors:
                error.add_note("retirement failure: " + type(secondary).__name__)
            if remote_failure is not None:
                detail = "guest retirement failure: " + json.dumps(remote_failure, sort_keys=True)
                error.add_note(detail)
                if self._failure is not None:
                    self._failure.add_note(detail)
            raise error
        self._retired = True


RETIRE = r'''
import json, os, select, signal, sys, time
request = json.loads(sys.argv[1])
deadline = time.monotonic() + request["seconds"]
phase = "birth"
class Failure(Exception):
    pass
def birth():
    try:
        with open(f"/proc/{request['pid']}/stat") as stream:
            return int(stream.read().rsplit(")", 1)[1].split()[19])
    except (FileNotFoundError, ProcessLookupError):
        # A proc inode opened before reaping can report ESRCH when read.
        return None
    except (ValueError, IndexError):
        raise Failure("proc_format") from None
try:
    if birth() == request["start_ticks"]:
        phase = "pidfd"
        try:
            descriptor = os.pidfd_open(request["pid"])
        except ProcessLookupError:
            descriptor = None
        if descriptor is not None:
            try:
                phase = "birth"
                if birth() == request["start_ticks"]:
                    poller = select.poll()
                    poller.register(descriptor, select.POLLIN)
                    for sig in (signal.SIGTERM, signal.SIGKILL):
                        phase = "signal"
                        try:
                            signal.pidfd_send_signal(descriptor, sig)
                        except ProcessLookupError:
                            break
                        phase = "exit"
                        left = max(0, deadline - time.monotonic())
                        if poller.poll(int(left * (500 if sig == signal.SIGTERM else 1000))):
                            break
                    if not poller.poll(0):
                        raise Failure("exit_deadline")
            finally:
                os.close(descriptor)
    # A ready pidfd includes a zombie. Require the retained birth to disappear,
    # proving that its actual remote parent reaped it before accepting retirement.
    phase = "reap"
    while birth() == request["start_ticks"]:
        left = deadline - time.monotonic()
        if left <= 0:
            raise Failure("reap_deadline")
        select.select([], [], [], min(.05, left))
except Exception as error:
    code = error.args[0] if isinstance(error, Failure) else "os_error" if isinstance(error, OSError) else "internal"
    print(json.dumps({"retired": False, "phase": phase, "failure": code,
                      "errno": error.errno if isinstance(error, OSError) else None,
                      "pid": request["pid"], "start_ticks": request["start_ticks"]}))
    raise SystemExit(1)
print(json.dumps({"retired": True}))
'''


def qualify_owned_input(guest, owners, *, deadline):
    """Real-kernel witness for the LED case's experiment (retains owners, submits once, waits for
    consumed prefix, observes removal). Opposing relative reports zero the injected delta without
    claiming pixel-precise restoration across pointer acceleration; caller stops the disposable
    session.
    """
    from .causal_wait import await_condition
    from .input_receipts import OwnedInputJoin, consumed_device_removal
    from .ui_outcomes import Observation

    evidence = {"schema": 1, "stage": "incomplete", "devices": []}
    token = guest.observation_authority.capture()

    def record():
        # Fixed identities and completed stages only. Raw packet/key data stays
        # on the private witness pipe, never in ordinary retained job output.
        payload = json.dumps(evidence, sort_keys=True, separators=(",", ":"))
        if len(payload.encode("utf-8")) > 8192:
            raise InputFailure("bounds")
        pending = guest.work / "physical-input-witness.pending"
        atomic_file.write_text(pending, payload + "\n", encoding="utf-8")
        pending.replace(guest.work / "physical-input-witness.json")
        return payload

    def observe():
        token.check()
        return Observation(token, desktop=guest.observe_desktop())

    def await_value(reader, boundary):
        return await_condition(reader, lambda value: value is not None,
                               boundary=boundary, seconds=deadline.remaining)

    with operation_scope(deadline, guest=guest):
        record()
        for kind, reports in (("keyboard", ([[1, 42, 1]], [[1, 42, 0]])),
                              ("relative", ([[2, 0, 1], [2, 1, 1]],
                                            [[2, 0, -1], [2, 1, -1]]))):
            producer = PhysicalInputProducer(guest, kind=kind)
            owners.append(producer)
            ready = producer.start(deadline=deadline)
            join = await_value(lambda: OwnedInputJoin.observe(ready, observe()),
                               "owned input device arrival")
            producer.bind(join, deadline=deadline)
            # Retirement invalidates join.binding; retain its actual immutable
            # admission now, without reconstructing it from later observations.
            device = {**join.binding, "kind": kind, "reports": len(reports),
                      "stage": "bound", "consumed": []}
            evidence["devices"].append(device)
            record()
            consumed = None
            for batch, report in enumerate(reports, 1):
                producer.emit(batch, report, deadline=deadline)
                consumed = await_value(lambda: producer.consumed(observe()),
                                       "owned input report consumption")
                producer.acknowledge(consumed, deadline=deadline)
                device["consumed"].append({"batch_id": batch, "serial": consumed.serial,
                                           "device_serial": consumed.device_serial,
                                           "source_micros": consumed.source_micros,
                                           "kind": consumed.kind})
                device.update(stage="consumed", last_consumed_serial=consumed.serial,
                              last_device_serial=consumed.device_serial)
                record()
            producer.retire(deadline=deadline)
            device["stage"] = "retired"
            record()
            removal = await_value(lambda: consumed_device_removal(observe(), consumed.device),
                                  "owned input device removal")
            device.update(stage="removed", removed_serial=removal.serial,
                          removed_device_serial=removal.device_serial)
            record()
    # Records only physical qualification (the LED experiment and job still need their own
    # verdicts); runner preserves stdout even when successful guest.work is deleted.
    evidence["stage"] = "consumed_and_removed"
    print("physical_input_witness " + record(), flush=True)
