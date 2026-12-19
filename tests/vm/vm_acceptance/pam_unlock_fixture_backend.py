"""Own the installed PAM witness and restore its exact original policy (synthetic libpam matrix
belongs to the native fixture); the shared guest process owner holds the driver and descendants.
"""
from __future__ import annotations

from . import account_locations as locations

import json
from pathlib import Path
import shlex
import uuid

from .fixture_backend import GuestFixtureBackend, complete_probe_terminal, equal_json as _pam_same_json
from .operation import Deadline, operation_scope
from .pam_unlock_fixtures import INSTALLED_ATTEMPTS
import atomic_file

_FIXTURE_ROOT = Path(__file__).resolve().parents[1]


def _new_probe(*arguments, **keywords):
    # The process owner is shared with the installed device scenarios. Keep
    # its authority out of this fixture's policy and protocol implementation.
    from .guest_probe_process import GuestProbeProcess
    return GuestProbeProcess(*arguments, **keywords)


def _fingerprint(value):
    if (type(value) is not dict or set(value) != {"device", "inode", "uid", "gid", "mode", "digest"}
            or any(type(value[key]) is not int or value[key] < 0
                   for key in ("device", "inode", "uid", "gid", "mode"))
            or value["inode"] == 0 or value["mode"] > 0o7777
            or type(value["digest"]) is not str or len(value["digest"]) != 64
            or any(character not in "0123456789abcdef" for character in value["digest"])):
        raise RuntimeError("installed PAM resource identity is malformed")


def _helper_receipt(result, stage, final, status):
    if (type(result) is not dict
            or set(result) != {"pid", "start_ticks", "prompts", "final", "eof", "exit_code", "retired"}
            or type(result["pid"]) is not int or result["pid"] <= 0
            or type(result["start_ticks"]) is not int or result["start_ticks"] < 0):
        raise RuntimeError("installed PAM attempt lacks its exact helper birth")
    expected = dict(pid=result["pid"], start_ticks=result["start_ticks"],
                    prompts=[{"serial": 1, "style": "Masked"}]
                    if stage != "helper_ready" and final is not None else [],
                    final=None if stage == "helper_ready" else final,
                    eof=stage in {"waiting_exit", "retired"},
                    exit_code=status if stage == "retired" else None,
                    retired=stage == "retired")
    if not _pam_same_json(result, expected):
        raise RuntimeError("installed PAM attempt lacks its exact conversation stage")
    return result["pid"], result["start_ticks"]


def _completion(record):
    if (type(record) is not dict
            or set(record) != {"allocation", "phase", "passed", "policy_restored", "policy", "attempts", "error"}
            or record["phase"] != "complete" or record["passed"] is not True
            or record["policy_restored"] is not True or record["error"] is not None):
        raise RuntimeError("the installed PAM witness or policy restoration failed")
    _fingerprint(record["policy"])
    attempts = record["attempts"]
    if type(attempts) is not list or len(attempts) != len(INSTALLED_ATTEMPTS):
        raise RuntimeError("installed PAM completion omitted an attempt")
    births = set()
    for result, (label, final, status) in zip(attempts, INSTALLED_ATTEMPTS):
        if type(result) is not dict or result.get("label") != label:
            raise RuntimeError("installed PAM completion changed its attempt")
        birth = _helper_receipt({key: value for key, value in result.items() if key != "label"},
                                "retired", final, status)
        if birth in births:
            raise RuntimeError("installed PAM attempts reused a helper birth")
        births.add(birth)


class GuestPamUnlockFixtures(GuestFixtureBackend):
    def __init__(self, guest, bridge, observations):
        self._init_backend(guest, bridge, observations)
        self._source = locations.expand((_FIXTURE_ROOT / "pam_helper_fixture.py").read_text())
        self._allocation = uuid.uuid4().hex
        self._armed = False
        self._owner = None
        self._drained = False
        self._witness_complete = False
        self._touch_started = False

    def _record(self, deadline):
        self._token.check()
        record = self._owner.read(deadline=deadline)
        if type(record) is not dict or record.get("allocation") != self._allocation:
            raise RuntimeError("PAM driver publication belongs to another allocation")
        return record

    def establish_pam_boundary(self, *, deadline):
        with operation_scope(deadline, guest=self._guest) as bound:
            self._token.check()
            if self._armed or self._drained or self._retired:
                raise RuntimeError("the installed PAM witness is never replayed")
            self._armed = True
            cleanup_seconds = Deadline.after(10).remaining
            self._owner = _new_probe(self._guest, None, self._source,
                                     ("run", self._allocation, str(bound.remaining), str(cleanup_seconds)),
                                     lifetime=bound, allocation=self._allocation)
            # Retain the inert owner before startup: a lost start or release
            # reply still leaves independent authority over that same scope.
            self._owner.start(deadline=bound)
            prepared = self._record(bound)
            if (set(prepared) != {"allocation", "phase", "helper", "policy", "uid"}
                    or prepared["phase"] != "prepared"
                    or type(prepared["uid"]) is not int or prepared["uid"] <= 0):
                raise RuntimeError("PAM driver omitted its protected installed resources")
            for resource in (prepared["helper"], prepared["policy"]):
                _fingerprint(resource)
            if (prepared["helper"]["uid"] != prepared["uid"] or prepared["helper"]["mode"] != 0o500
                    or prepared["policy"]["uid"] != 0 or prepared["policy"]["mode"] & 0o022):
                raise RuntimeError("PAM driver admitted unprotected installed resources")
            self._owner.acknowledge(deadline=bound)
            attempts, births = [], set()
            for label, final, status in INSTALLED_ATTEMPTS:
                stages = ["helper_ready", "waiting_eof", "waiting_exit", "retired"]
                if final is None:
                    stages.remove("waiting_eof")
                birth = None
                for stage in stages:
                    event = self._record(bound)
                    if (set(event) != {"allocation", "phase", "label", "stage", "helper"}
                            or event["phase"] != "attempt" or event["label"] != label or event["stage"] != stage):
                        raise RuntimeError("PAM driver skipped or replayed a conversation stage")
                    observed = _helper_receipt(event["helper"], stage, final, status)
                    if birth is None:
                        if observed in births:
                            raise RuntimeError("installed PAM attempts reused a helper birth")
                        birth = observed
                        births.add(birth)
                    elif observed != birth:
                        raise RuntimeError("PAM conversation changed its admitted helper birth")
                    self._owner.acknowledge(deadline=bound)
                attempts.append(dict(event["helper"], label=label))
            complete = self._record(bound)
            _completion(complete)
            if (not _pam_same_json(complete["attempts"], attempts)
                    or not _pam_same_json(complete["policy"], prepared["policy"])):
                raise RuntimeError("PAM completion replaced its observed attempts or original policy")
            complete_probe_terminal(
                self._owner, bound, "PAM driver published another result after completion",
            )
            # Successful protocol completion is followed by the shared owner's
            # actual service exit and cgroup drain, never a success marker alone.
            atomic_file.write_text(self._guest.work / "pam-installed-witness.json",
                json.dumps(dict(prepared=prepared, complete=complete, owner=self._owner.identity,
                                main_result=self._owner.main_result), indent=2) + "\n", encoding="utf-8")
            self._witness_complete = True

    def unlock_with_touchscreen(self, *, deadline):
        with operation_scope(deadline, guest=self._guest) as bound:
            self._token.check()
            if not self._witness_complete or self._touch_started or self._drained or self._retired:
                raise RuntimeError("touchscreen unlock requires the completed installed PAM witness")
            self._touch_started = True
            self._bridge.unlock_with_touchscreen(deadline=bound)

    def retire_dependents(self, *, deadline):
        if self._drained:
            return
        if self._owner is not None:
            self._owner.retire(deadline=deadline)
        self._drained = True

    def restore_resources(self, *, deadline):
        self._check_not_retired("the PAM-unlock fixture was already retired")
        with operation_scope(deadline, guest=self._guest):
            if self._owner is not None:
                if not self._drained:
                    raise RuntimeError("PAM policy restoration requires retired driver custody")
                # Use retained source, independent of payload success or guest
                # files. Exact original inode/bytes/owner/mode must still agree.
                result = self._guest.ssh(shlex.join(("sudo", "-n", "python3", "-c",
                                                    self._source, "restore", self._allocation)))
                receipt = json.loads(result.stdout)
                if not _pam_same_json(receipt, {"allocation": self._allocation, "restored": True}):
                    raise RuntimeError("PAM policy restoration omitted its exact receipt")
            self._retired = True
