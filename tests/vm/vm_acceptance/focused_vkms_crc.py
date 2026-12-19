"""Retained CRC transport owned by the VKMS fixture, never a case body; receipts prove reader order
and checksum change only. A fence does not flush the KMS/CRC pipeline or attribute a checksum to a
physical input.
"""
from __future__ import annotations

from dataclasses import dataclass
import json
from pathlib import Path
import shlex
import subprocess
import tempfile
import uuid

from focused_vkms_crc_service import CrcFailure, FAILURES, OPEN_STAGES, PHASES
from physical_input_service import InputFailure, JsonPipe, uint
from .operation import operation_scope
from .physical_input import RETIRE
from .scenario_transport import check_transport


class _Budget:
    def __init__(self, deadline):
        self.deadline = deadline

    def remaining(self):
        self.deadline.check("reading VKMS CRC evidence")
        return self.deadline.remaining


@dataclass(frozen=True)
class CrcReceipt:
    reader: object
    allocation: str
    ordinal: int
    frame: int
    checksums: tuple[int, ...]


class OwnedCrcReader:
    """One helper birth, one CRC descriptor and one baseline/result exchange."""

    def __init__(self, guest, binding):
        self.guest = guest
        self.binding = dict(binding)
        self.allocation = uuid.uuid4().hex
        self.token = guest.observation_authority.capture()
        self._process = None
        self._pipe = None
        self._diagnostic = None
        self._birth = None
        self._started = False
        self._failed = False
        self._failure = None
        self._retired = False
        self._baseline = None
        self._result_requested = False

    def _check(self, deadline):
        deadline.check("using the owned VKMS CRC reader")
        self.token.check()
        check_transport(self.guest)
        if self._failed or self._retired or not self._started:
            raise CrcFailure("CRC reader is not a live allocation")

    def _poison(self, error=None):
        self._failed = True
        if self._failure is None and error is not None:
            self._failure = error
        if self._process is not None and self._process.stdin is not None:
            try:
                self._process.stdin.close()
            except OSError:
                pass

    def _exchange(self, operation, deadline, **fields):
        try:
            self._check(deadline)
            self._pipe.write({"operation": operation, "allocation": self.allocation, **fields},
                             _Budget(deadline))
            result = self._pipe.read(_Budget(deadline))
            self._check(deadline)
            return result
        except InputFailure as error:
            failure = CrcFailure("VKMS CRC reader transport failed: " + error.code)
            self._poison(failure)
            raise failure from error
        except BaseException as error:
            self._poison(error)
            raise

    def start(self, deadline):
        if self._started or self._retired:
            raise CrcFailure("CRC reader was already started or retired")
        self._started = True
        self._check(deadline)
        root = Path(__file__).resolve().parents[1]
        # Reuse the import-safe bounded pipe/budget primitives; no input device
        # is created or input-service main invoked by this module installation.
        dependency = (root / "physical_input_service.py").read_text()
        service = (root / "focused_vkms_crc_service.py").read_text()
        source = ("import sys, types\n"
                  "m = types.ModuleType('physical_input_service')\n"
                  "sys.modules[m.__name__] = m\n"
                  "exec(" + repr(dependency) + ", m.__dict__)\n"
                  "exec(" + repr(service) + ", globals())\n")
        command = ("exec sudo -n /usr/bin/python3 -u -c " + shlex.quote(source)
                   + " " + self.allocation + " " + shlex.quote(str(deadline.remaining)))
        try:
            self._diagnostic = tempfile.TemporaryFile()
            with operation_scope(deadline, guest=self.guest):
                self._process = self.guest.ssh_transport.open_channel(
                    command, stdin=subprocess.PIPE, stderr=self._diagnostic)
            self._pipe = JsonPipe(self._process.stdout.fileno(), self._process.stdin.fileno())
            starting = self._pipe.read(_Budget(deadline))
            fields = {"pid", "start_ticks", "parent_pid", "parent_start_ticks"}
            if (type(starting) is not dict
                    or set(starting) != fields | {"schema", "state", "allocation"}
                    or type(starting["schema"]) is not int or starting["schema"] != 1
                    or starting["state"] != "starting" or starting["allocation"] != self.allocation
                    or any(not uint(starting[field]) for field in fields)):
                raise CrcFailure("CRC reader omitted its exact process birth")
            # The open request is permitted only after retaining this birth.
            self._birth = {field: starting[field] for field in fields}
            ready = self._exchange("start", deadline, binding=self.binding)
            if (type(ready) is not dict
                    or set(ready) != set(starting) | {"binding"}
                    or type(ready["schema"]) is not int
                    or any(not uint(ready[field]) for field in fields)
                    or any(ready[field] != value for field, value in starting.items() if field != "state")
                    or ready["state"] != "ready"
                    or type(ready["binding"]) is not dict
                    or set(ready["binding"]) != set(self.binding) | {"crtc_index"}
                    or any(not uint(ready["binding"][key]) for key in self.binding)
                    or any(ready["binding"].get(key) != value for key, value in self.binding.items())
                    or type(ready["binding"]["crtc_index"]) is not int
                    or not 0 <= ready["binding"]["crtc_index"] < 64):
                raise CrcFailure("CRC reader readiness changed its device or process identity")
            self.binding = dict(ready["binding"])
        except InputFailure as error:
            failure = CrcFailure("VKMS CRC reader transport failed: " + error.code)
            self._poison(failure)
            raise failure from error
        except BaseException as error:
            self._poison(error)
            raise

    def _receipt(self, value, state):
        if (type(value) is not dict
                or set(value) != {"state", "allocation", "ordinal", "frame", "checksums"}
                or value["state"] != state or value["allocation"] != self.allocation
                or not uint(value["ordinal"])
                or type(value["frame"]) is not int or not 0 <= value["frame"] < 2**32
                or type(value["checksums"]) is not list or len(value["checksums"]) != 1
                or any(type(part) is not int or not 0 <= part < 2**32 for part in value["checksums"])):
            raise CrcFailure("CRC result is malformed or belongs to another reader")
        return CrcReceipt(self, self.allocation, value["ordinal"], value["frame"],
                          tuple(value["checksums"]))

    def baseline(self, deadline):
        try:
            if self._baseline is not None:
                raise CrcFailure("CRC reader already issued its baseline")
            self._baseline = self._receipt(self._exchange("baseline", deadline), "baseline")
            return self._baseline
        except BaseException as error:
            self._poison(error)
            raise

    def changed(self, baseline, deadline):
        try:
            if (baseline is not self._baseline or type(baseline) is not CrcReceipt
                    or self._result_requested):
                raise CrcFailure("CRC baseline belongs to another reader or fence")
            self._result_requested = True
            result = self._receipt(self._exchange("changed", deadline), "changed")
            if (result.ordinal <= baseline.ordinal
                    or not 0 < ((result.frame - baseline.frame) & 0xffffffff) < 0x80000000
                    or result.checksums == baseline.checksums):
                raise CrcFailure("CRC result has no later distinct checksum payload")
            return result
        except BaseException as error:
            self._poison(error)
            raise

    def close(self, deadline):
        try:
            reply = self._exchange("close", deadline)
            if reply != {"state": "closed", "allocation": self.allocation}:
                raise CrcFailure("CRC reader did not close its retained descriptor")
        except BaseException as error:
            self._poison(error)
            raise

    def _read_failure_detail(self):
        """Attach only the allocated helper's bounded typed failure envelope."""
        if self._failure is None or self._diagnostic is None:
            return
        try:
            self._diagnostic.seek(0)
            raw = self._diagnostic.read(1025)
            value = json.loads(raw) if len(raw) <= 1024 else None
        except (ValueError, UnicodeError, OSError):
            return
        fields = {"schema", "allocation", "phase", "open_stage", "failure", "errno", "pid", "start_ticks", "cleanup_failed"}
        if (type(value) is not dict or set(value) != fields
                or type(value["schema"]) is not int or value["schema"] != 1
                or value["allocation"] != self.allocation
                or type(value["phase"]) is not str or value["phase"] not in PHASES
                or (value["open_stage"] is not None and (type(value["open_stage"]) is not str
                    or value["open_stage"] not in OPEN_STAGES or value["phase"] != "open"))
                or type(value["failure"]) is not str or value["failure"] not in FAILURES
                or (value["errno"] is not None
                    and (type(value["errno"]) is not int or not 1 <= value["errno"] <= 4095))
                or type(value["cleanup_failed"]) is not bool
                or any(value[key] is not None and not uint(value[key]) for key in ("pid", "start_ticks"))
                or self._birth is not None and any(value[key] != self._birth[key]
                                                   for key in ("pid", "start_ticks"))):
            return
        self._failure.add_note("guest CRC reader failed: " + json.dumps(value, sort_keys=True))

    def retire(self, deadline):
        """Retire a known helper birth; reaping SSH (even on exit 0) proves only local channel
        cleanup. After a lost first receipt, keep this owner and fail cleanup so outer Guest handles
        final VM teardown.
        """
        if self._retired:
            return
        self._poison()
        errors = []
        remote_failure = None
        try:
            if self._birth is not None:
                remote = deadline.cap(deadline.remaining / 2, dilate=False)
                request = {**self._birth, "seconds": remote.remaining * .9}
                remote_failure = {"phase": "transport", "failure": "unavailable", "errno": None,
                                  "exit_status": None,
                                  "pid": request["pid"], "start_ticks": request["start_ticks"]}
                with operation_scope(remote, guest=self.guest):
                    reply = self.guest.ssh("sudo -n /usr/bin/python3 -c " + shlex.quote(RETIRE)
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
                    raise CrcFailure("CRC reader birth did not retire and disappear")
                remote_failure = None
            elif self._process is not None:
                remote_failure = {"phase": "birth", "failure": "unavailable", "errno": None,
                                  "exit_status": None, "allocation": self.allocation,
                                  "pid": None, "start_ticks": None}
                raise CrcFailure("CRC reader has no validated birth; remote retirement is unproved")
        except BaseException as error:
            errors.append(error)
        finally:
            process = self._process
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
                self._read_failure_detail()
                try:
                    self._diagnostic.close()
                except BaseException as error:
                    errors.append(error)
                else:
                    self._diagnostic = None
        if errors:
            failure = CrcFailure("CRC reader cleanup failed")
            for error in errors:
                failure.add_note(type(error).__name__ + ": " + str(error))
            if remote_failure is not None:
                failure.add_note("guest retirement failure: " + json.dumps(remote_failure, sort_keys=True))
                if self._failure is not None:
                    self._failure.add_note("guest CRC retirement failure: " + json.dumps(remote_failure, sort_keys=True))
            raise failure
        self._retired = True
