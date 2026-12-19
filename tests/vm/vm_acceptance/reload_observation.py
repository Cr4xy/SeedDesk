"""Exact process and controller evidence for installed reload; grants no custody or input authority.
A completed command is the original shell's atomic receipt; missing or malformed bytes never count
as failure.
"""
from __future__ import annotations

from dataclasses import dataclass, replace
import re
import shlex
import uuid

from .application_operations import ProcessIdentity, new_journal_lines
from .journal import journal_event_count, journal_record, wait_for_journal


def wait_for_activation(guest, before, seconds, *, candidate, token=None,
                        repository_only=None):
    """Wait for this activation's complete evidence, ignoring delayed records
    from preceding activations and their event-only journal duplicates.
    """
    fields = {"candidate_id": candidate}
    if token is not None:
        fields["activation_token"] = token
    if repository_only is not None:
        fields["repository_only"] = "true" if repository_only else "false"
    previous = journal_event_count(before, "desktop_generation_activated", **fields)
    return wait_for_journal(
        guest, before,
        lambda after: journal_event_count(after, "desktop_generation_activated", **fields) > previous,
        seconds,
    )


def explorer_filter(instance, inventory) -> str | None:
    """Actual File Explorer callback state, deliberately no claim about paint."""
    selector = replace(instance.selector("text-field", "Filter"), control_id="browser-filter")
    providers = [source for source in inventory.get("sources", [])
                 if source.get("application_id") == instance.application
                 and source.get("window") == instance.window]
    if len(providers) != 1 or providers[0].get("status") != "complete":
        return None
    nodes = selector.matching(inventory)
    if not nodes:
        return None
    value = nodes[0].get("value")
    if (type(value) is not dict or value.get("kind") != "text"
            or value.get("complete") is not True or type(value.get("text")) is not str):
        raise ValueError("File Explorer did not publish its complete filter value")
    return value["text"]


def process_identity(guest, pid: int) -> ProcessIdentity:
    if type(pid) is not int or pid <= 0:
        raise ValueError("reload process identity requires a positive PID")
    source = ("from pathlib import Path; "
              f"v=Path('/proc/{pid}/stat').read_text().rsplit(')',1)[1].split(); "
              "assert v[0] not in ('Z','X','x'); print(v[19])")
    result = guest.ssh("python3 -c " + shlex.quote(source))
    text = result.stdout.strip()
    if not text.isascii() or not text.isdecimal():
        raise ValueError("reload process identity has no exact process birth")
    return ProcessIdentity(pid, int(text))


@dataclass(frozen=True)
class Activation:
    candidate: str
    token: str
    build: str

    @classmethod
    def parse(cls, value, candidate):
        if (type(candidate) is not str or re.fullmatch(r"[0-9a-f]{64}", candidate) is None
                or type(value) is not dict or value.get("status") != "activated"
                or value.get("candidate_id") != candidate
                or type(value.get("activation_token")) is not str
                or type(value.get("build_id")) is not str or not value["build_id"]):
            raise ValueError("the controller did not activate the exact candidate")
        token = value["activation_token"]
        if str(uuid.UUID(token)) != token:
            raise ValueError("the activation has no canonical transaction identity")
        return cls(candidate, token, value["build_id"])

    def committed(self, before: str, after: str, old: ProcessIdentity) -> int | None:
        matches = []
        for line in new_journal_lines(before, after).splitlines():
            record = journal_record(line)
            fields = record.get("fields", {}) if record is not None else {}
            if (fields.get("event") != "desktop_generation_activated"
                    or fields.get("candidate_id") != self.candidate
                    or fields.get("activation_token") != self.token):
                continue
            new_pid = fields.get("new_pid")
            if (fields.get("initial") is not False
                    or type(fields.get("old_pid")) is not int or fields["old_pid"] != old.pid
                    or type(new_pid) is not int or new_pid <= 0 or new_pid == old.pid
                    or fields.get("new_build_id") != self.build):
                raise ValueError("the exact activation recorded inconsistent worker identities")
            matches.append(new_pid)
        if len(matches) > 1:
            raise ValueError("the activation transaction committed more than once")
        return matches[0] if matches else None


class ApplicationExit:
    """The actual broker wait result of one pinned canonical launch."""

    def __init__(self, instance, before):
        if instance.process is None or type(instance.launch_serial) is not int or instance.launch_serial <= 0:
            raise ValueError("application exit requires its original launch birth")
        self.instance, self.before = instance, before
        self.failed = False
        self.completed = False

    def normal_exit(self, after):
        if self.failed:
            raise RuntimeError("the original application already failed")
        matches = []
        for line in new_journal_lines(self.before, after).splitlines():
            record = journal_record(line)
            fields = record.get("fields", {}) if record is not None else {}
            if fields.get("event") not in {"application_process_exited",
                    "application_process_failed", "application_process_wait_failed"}:
                continue
            expected = {"application_id": self.instance.application,
                        "pid": self.instance.process.pid,
                        "start_ticks": self.instance.process.start_ticks,
                        "launch_serial": self.instance.launch_serial}
            if any(type(fields.get(key)) is not type(value) or fields[key] != value
                   for key, value in expected.items()):
                continue
            matches.append(fields)
        if len(matches) > 1:
            self.failed = True
            raise RuntimeError("the original launch published multiple terminal results")
        if matches:
            value = matches[0]
            if (value["event"] != "application_process_exited"
                    or type(value.get("exit_code")) is not int or value["exit_code"] != 0):
                self.failed = True
                raise RuntimeError("the original application did not exit normally")
            self.completed = True
        return self.completed


def canonical_refused(before, after, worker: ProcessIdentity) -> bool:
    for line in new_journal_lines(before, after).splitlines():
        record = journal_record(line)
        fields = record.get("fields", {}) if record is not None else {}
        if (fields.get("event") == "desktop_reload_failed"
                and fields.get("target") == "Canonical"
                and type(fields.get("active_pid")) is int
                and fields["active_pid"] == worker.pid
                and type(fields.get("error")) is str and fields["error"]):
            return True
    return False
