from __future__ import annotations

from contextlib import nullcontext
from pathlib import Path
from host_pressure import dilated
from vm_transport import GuestCommandExpired, JournalFollower
import json
import math
import re
import shlex
import subprocess
from typing import TYPE_CHECKING

from .configuration import Clock, SYSTEM_CLOCK
from .core import require
from .light_observer import guest_control_span
from .margins import MarginKind, bounded_wait
from .operation import OperationExpired, bounded_seconds, operation_ended, suspend_operation
from .visual_constants import ACTION_OUTCOME_TIMEOUT, FAULT_VT_RETURN_TIMEOUT

if TYPE_CHECKING:
    from .guest import Guest

def journal_events(journal: str, event: str) -> list[dict[str, str]]:
    found = []
    event_field = re.compile(r'"event"\s*:\s*' + re.escape(json.dumps(event)))
    for line in journal.splitlines():
        if not event_field.search(line):
            continue
        start = line.find("{")
        if start >= 0:
            try:
                payload = json.loads(line[start:])
            except json.JSONDecodeError:
                pass
            else:
                if isinstance(payload, dict):
                    nested = payload.get("fields")
                    record = nested if isinstance(nested, dict) else payload
                    if record.get("event") == event:
                        found.append(
                            {
                                str(name): (
                                    value
                                    if isinstance(value, str)
                                    else json.dumps(value, separators=(",", ":"))
                                )
                                for name, value in record.items()
                            }
                        )
                        continue
        found.append(dict(re.findall(r'"([a-z_]+)":"?([^",}]+)"?', line)))
    return found


def journal_event_count(journal: str, event: str, **fields: str) -> int:
    return sum(
        all(record.get(name) == value for name, value in fields.items())
        for record in journal_events(journal, event)
    )


def journal_snapshot(
    guest: Guest, *, synchronized: bool = True,
    purpose_id: str | None = None, call_site_id: str | None = None,
) -> str:
    """Reads the local journal follower, synchronizing only for pre-action baselines so prior
    journald records cannot arrive late and look like action effects; in-flight waits are
    cursor-ordered.
    """
    follower = getattr(guest, "journal_follower", None)
    if follower is not None:
        args = getattr(guest, "args", None)
        with guest_control_span(
            getattr(args, "mode", "full"),
            "state_observation_wait",
            purpose="journal_barrier" if synchronized else "journal_snapshot",
            purpose_id=purpose_id, call_site_id=call_site_id,
        ) as observation:
            assert observation is not None
            if synchronized:
                journal = follower.synchronized_snapshot(
                    **({"timing": observation.timing} if observation.timing is not None else {})
                )
                outcome = "barrier_crossed"
            else:
                journal = follower.snapshot(
                    **({"timing": observation.timing} if observation.timing is not None else {})
                )
                outcome = "snapshot"
            observation.outcome = outcome
            return journal
    return guest.ssh("sudo journalctl -t seeddesk --no-pager -o cat").stdout


def completed_application_crash_origin(
    journal: str,
    incident: str,
    origin_names: list[str],
    *,
    chat_published: bool,
) -> str | None:
    """Returns the sole origin only after its capsule and published transcript exist: the origin
    sidecar precedes the final transcript name so a crash loses only the sidebar link, making the
    published transcript the readiness boundary.
    """
    if len(origin_names) != 1 or not chat_published:
        return None
    if (
        journal_event_count(
            journal, "application_crash_capsule_completed", incident=incident
        )
        == 0
    ):
        return None
    return origin_names[0]


def await_journal_event(
    guest: Guest, event: str, count: int, **fields: str
) -> list[dict[str, str]]:
    """Fails on deadline if fewer than `count` records arrive, since callers often synchronize on
    the wait alone without checking list length (which hid missed reloads/activations); waits
    generously because recordings close on process exit.
    """
    journal, _ = wait_for_journal(
        guest,
        "",
        lambda value: journal_event_count(value, event, **fields) >= count,
        45,
    )
    records = [
        record
        for record in journal_events(journal, event)
        if all(record.get(name) == value for name, value in fields.items())
    ]
    require(
        len(records) >= count,
        f"the journal carried {len(records)} of the {count} {event!r} record(s) "
        f"this step waits for"
        + (f", carrying {fields!r}" if fields else ""),
        "inspect the step that must emit this event, and whether a starved guest "
        "was given the time to reach it",
        "journalctl -t seeddesk -o cat",
    )
    return records


def screen_captures(journal: str) -> list[dict[str, str]]:
    captures = []
    for line in journal.splitlines():
        if '"event":"clipboard_capture"' not in line:
            continue
        captures.append(
            dict(
                re.findall(
                    r'"(output|held_frame|displays|width|height|bytes)":"?([^",}]+)"?',
                    line,
                )
            )
        )
    return captures


def paste_accounts(journal: str) -> list[str]:
    """Returns Mutator's paste journal lines (image, text, or abort); absence of any line
    distinguishes a lost keystroke from a failed paste.
    """
    # A journal is read with `-o cat` throughout, which is the message alone:
    # no host, no unit, and no colon before it to look for.
    return [line for line in journal.splitlines() if line.startswith("mutator_clipboard_")]


def wait_for_pasted_attachment_publication(
    guest: Guest,
    journal: str,
    identity: str,
    path: str,
    seconds: float = ACTION_OUTCOME_TIMEOUT,
) -> tuple[str, bool]:

    leaf = Path(path).name
    transaction = re.fullmatch(r"paste-\d+-([0-9a-f]{32})\.png", leaf)
    require(
        transaction is not None,
        f"the pasted attachment has no publication identity in {leaf}",
        "name a pasted picture with the transaction that stages and publishes it",
        "inspect the Mutator's staged attachment name",
    )
    assert transaction is not None
    published = (
        f"mutator_frontend_attachment_published chat={identity} "
        f"transaction={transaction.group(1)}"
    )
    return wait_for_journal(
        guest,
        journal,
        lambda log: published in log,
        seconds,
    )


def await_screen_captures(
    guest: Guest, count: int, *, since: int = 0
) -> list[dict[str, str]]:
    """Waits for `count` new screen captures after `since` and returns only the new slice, because
    the journal is read from boot across earlier test phases.
    """
    journal, _ = wait_for_journal(
        guest,
        "",
        lambda value: len(screen_captures(value)) >= since + count,
        ACTION_OUTCOME_TIMEOUT,
    )
    captures = screen_captures(journal)[since:]
    require(
        len(captures) >= count,
        f"the broker copied {len(captures)} screens into the clipboard, not {count}",
        "inspect the generation's snipping tool and the broker's capture path",
        "journalctl -t seeddesk -o cat",
    )
    return captures


def wait_for_guest_path(
    guest: Guest,
    path: str,
    *,
    present: bool,
    seconds: float,
    stop_path: str | None = None,
    interval: float = 0.25,
    branches: bool = False,
) -> bool:
    """Polls inside the guest (avoiding SSH round-trips under 4x host load; only `$(id -u)` is
    substituted) because durable files lag diagnostic journal lines. Dilates `seconds` unless
    `branches=True` and caps by the operation: capped timeouts run one final check outside the
    operation and return False, while uncapped waits raise transport expiry.
    """
    if (
        not math.isfinite(seconds)
        or not math.isfinite(interval)
        or seconds < 0
        or interval <= 0
    ):
        raise ValueError("a guest path wait needs a non-negative bounded deadline")
    budget = seconds if branches else dilated(seconds)
    seconds = bounded_seconds(budget, "guest path observation")
    capped = seconds < budget

    def shell_path(value: str) -> str:
        uid = "$(id -u)"
        if uid not in value:
            return shlex.quote(value)
        if value.count(uid) != 1:
            raise ValueError("a guest path contains repeated UID substitutions")
        before, after = value.split(uid)
        return shlex.quote(before) + '"$(id -u)"' + shlex.quote(after)

    test = "-e" if present else "! -e"
    condition = f"test {test} {shell_path(path)}"
    stop = (
        f"test -e {shell_path(stop_path)} && exit 42; "
        if stop_path is not None
        else ""
    )
    looks = int(seconds / interval)
    command = condition
    if looks:
        command = (
            f"for _ in $(seq {looks}); do {condition} && exit 0; {stop}"
            f"sleep {interval:g}; done; {condition}"
        )
    args = getattr(guest, "__dict__", {}).get("args")
    with guest_control_span(
        getattr(args, "mode", "full"),
        "state_observation_wait",
        purpose="guest_path_state",
    ) as observation, bounded_wait(MarginKind.GUEST_PATH, seconds) as margin:
        try:
            settled = guest.ssh(command, check=False)
        except (GuestCommandExpired, subprocess.TimeoutExpired, OperationExpired):
            if not operation_ended():
                raise
            settled = None
        assert observation is not None
        if settled is not None and settled.returncode == 0:
            observation.outcome = "matched"
            margin.matched = True
            return True
        if settled is not None and settled.returncode == 42:
            observation.outcome = "stopped"
            return False
        # One connection carries the whole wait, so a connection that broke in
        # the middle of it would otherwise be reported as the file never settling.
        # The answer is cheap and the last look is the one that counts.
        with suspend_operation() if settled is None or capped else nullcontext():
            matched = guest.ssh(condition, check=False).returncode == 0
        observation.outcome = "matched_after_recheck" if matched else "deadline"
        margin.matched = matched
        return matched


def journal_record(line: str) -> dict | None:
    start = line.find('{"timestamp":')
    if start < 0:
        start = line.find('{"fields":')
    if start < 0:
        return None
    try:
        record = json.loads(line[start:])
    except (TypeError, json.JSONDecodeError):
        return None
    return record if isinstance(record, dict) else None


def wait_for_journal(
    guest: Guest,
    journal: str,
    predicate,
    seconds: float,
    *,
    clock: Clock | None = None,
    negative: bool = False,
    branches: bool = False,
) -> tuple[str, bool]:
    """Dilates `seconds` unless `negative` or `branches=True` (which keeps written length), capped
    by the operation; capped misses return (journal, False), while post-deadline matches or
    truncated negative windows raise expiry. Resolves `clock` at call time so contract tests can
    inject a simulated clock.
    """
    clock = clock or SYSTEM_CLOCK
    follower = getattr(guest, "__dict__", {}).get("journal_follower")
    event_wait = getattr(guest, "wait_for_journal", None)
    if isinstance(follower, JournalFollower) and callable(event_wait):
        # Follower holds the initial journal plus cursor-ordered updates, matching journalctl
        # semantics without spawning a process or paying a 100 ms poll interval per check.
        return event_wait(
            predicate, seconds,
            **({"negative": True} if negative else {}),
            **({"branches": True} if branches else {}),
        )
    kind = MarginKind.JOURNAL_QUIET if negative else MarginKind.JOURNAL
    seconds = bounded_seconds(
        seconds if negative or branches else dilated(seconds), "journal observation", negative=negative
    )
    with bounded_wait(kind, seconds, clock=clock.monotonic) as wait:
        while True:
            if predicate(journal):
                wait.matched = True
                return journal, True
            remaining = wait.remaining
            if remaining <= 0:
                return journal, False
            clock.sleep(min(0.1, remaining))
            try:
                journal = guest.ssh("sudo journalctl -t seeddesk --no-pager -o cat").stdout
            except (OperationExpired, GuestCommandExpired):
                # The read met the end of the operation that capped this wait
                # (its own check, or its bound, which that end caps too): the
                # wait ran out, with the last read it took in time.
                if negative or not operation_ended():
                    raise
                return journal, False


def wait_for_vt9_lifecycle(
    guest: Guest,
    journal: str,
    paused_before: int,
    activated_before: int,
    seconds: float = FAULT_VT_RETURN_TIMEOUT,
    *,
    clock: Clock = SYSTEM_CLOCK,
) -> tuple[str, bool]:
    """Waits for the pause/activation journal pair before querying `tty0/active` over SSH, because
    the SSH call can take seconds on a loaded VM and a prior journal snapshot would be stale.
    """
    journal, lifecycle_complete = wait_for_journal(
        guest,
        journal,
        lambda text: (
            text.count('"event":"session_paused"') > paused_before
            and text.count('"event":"session_activated"') > activated_before
        ),
        seconds,
        clock=clock,
    )
    if not lifecycle_complete:
        return journal, False
    active_vt = guest.ssh("cat /sys/class/tty/tty0/active").stdout.strip()
    return journal, active_vt == "tty9"
