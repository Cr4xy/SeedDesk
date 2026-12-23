#!/usr/bin/env python3
"""Read-only Mutator chat state from store transcripts/markers/plans/gate logs, merge-manager logs,
and Git; working vs idle is inferred from record order (a crashed turn reads as working with a stale
timestamp). Agent launches refresh the store view, prepared chats link at creation, and
tests/vm/test_chat_status.py pins wording to the Mutator's.
"""

from __future__ import annotations

from dataclasses import asdict, dataclass, field
import json
import os
from pathlib import Path
import re
import subprocess
import sys
import time
from typing import Iterable, TextIO

sys.path.insert(0, os.fspath(Path(__file__).resolve().parent))

import chat_worktrees  # noqa: E402
import chat_transcript  # noqa: E402
from chat_transcript import AGENT, FAILURE, INSTRUCTION, SYSTEM, USER, Conversation, Message  # noqa: E402

RECENT_COMMITS = 5
COMMIT_SUBJECT_CHARS = 120

IDENTITY = re.compile(r"^[0-9a-f]{32}$")
OWN_BRANCH_ENV = "SEEDDESK_MUTATOR_BRANCH"
OWN_BRANCH = re.compile(r"^mutator/([0-9a-f]{32})/")

ARCHIVED_SUFFIX = ".archived"
SPAWNED_BY_SUFFIX = ".spawned-by"
# `CHAT_PLAN_SUFFIX` and `PLAN_SCHEMA` in the Mutator's store and plan.
PLAN_SUFFIX = ".plan-v1"
PLAN_SCHEMA = 1
MAX_PLAN_BYTES = 8 * 1024 * 1024
ACTIVITY_SUFFIX = ".activity.jsonl"

# Coordinator records are not mounted in the agent sandbox. These are the
# opening and system notes the host writes, and the report it hands its parent.
COORDINATOR_OPENING = re.compile(
    r"^\[The coordinator chat ([0-9a-f]{32}) started this chat and wrote its opening; "
    r"the person did not press anything\. Gate mode: (no_gates|mandatory|child_decides)\."
)
LANDS_ITSELF = "It lands its own work on canonical instead of handing it back"
GATE_MODE_CHANGED = re.compile(
    r"^Your coordinator changed this chat's gate mode to (no_gates|mandatory|child_decides)\.", re.M
)
REPORTED_COMMIT = re.compile(
    r"^Reported commit ([0-9a-f]{10,64}) to \[the coordinator that started this chat\]"
    r"\(chat:([0-9a-f]{32})\)\.$"
)
CHILD_REPORT = re.compile(
    r"\[Child chat\]\(chat:([0-9a-f]{32})\) (?:reported its work as commit|reported SeedDesk commit) ([0-9a-f]{40,64})"
    r"(?: on its branch mutator/[0-9a-f]{32}/chat-\d+)?\."
)
REPORTED_REVIEW = re.compile(
    r"^Reported a completed review to \[the coordinator that started this chat\]"
    r"\(chat:([0-9a-f]{32})\)\. Nothing is offered for merging\.$"
)
CHILD_REVIEW = re.compile(
    r"\[Child chat\]\(chat:([0-9a-f]{32})\) completed a findings-only review\."
    r"(?:\n\nReviewed revision: ([0-9a-f]{40,64})\.)?"
)
ARCHIVE_REASONS = {
    "Archived automatically after its reported work was integrated into its coordinator's branch.": "after_integration",
    "Archived at its coordinator's request.": "coordinator_request",
    "Archived by the person.": "person",
}
COORDINATOR_STOP = "Stopped at its coordinator's request."

# What the Mutator files a park's notice and the wake that ends it under:
# `NOTICE_ITEM_PREFIX` and `RESUME_ITEM_PREFIX` in landing_wait.rs, and their
# counterparts for a gate and for a restart.
PARKS = {
    "gate-wait:": "parked_on_gate",
    "landing-wait:": "parked_until_landed",
    "restart-wait:": "parked_until_restart",
    "release-check-wait:": "parked_until_release_check",
}
# A timed park files its notice as a restart wait does, and its notice begins
# with these words: `timed_park::notice` in crates/seeddesk-mutator-backend/src/timed_park.rs.
TIMED_PARK_NOTICE = "Agent parked for "
PARKED_FOR_TIME = "parked_for_time"
USAGE_LIMIT_PREFIX = "seeddesk:usage-limit-v1:"
USAGE_LIMIT_RESOLVED_PREFIX = "seeddesk:usage-limit-resolved-v1:"
# Syncs with EMPTY_CHAT_STOPPED_MESSAGE in workspace/cleanup.rs and mixed_agent_ended_message. The
# first line is also written during archive cleanup, so it proves no particular actor.
STOPPED_BY_PERSON = (
    "You stopped this chat's agent and every process it had launched. "
    "Write to this chat to take its recorded conversation up again."
)
# How the failure line begins that a chat host writes when it could not start
# and so ended the gate or diagnostic wait its agent was parked on:
# `PARKED_WAIT_ENDED_PREFIX` in crates/seeddesk-mutator-backend/src/host/runtime/gate_wait.rs.
PARKED_WAIT_ENDED = "Parked wait ended: "
# Prefix of `TranscriptRecord::System` turn errors written by `fail_turn_recoverably` and `fail`
# in crates/seeddesk-mutator-backend/src/conversation.rs.
TURN_ERROR_PREFIX = "Error: "
STOPPED_LINE = re.compile(r" is no longer running \((.*)\)\. The conversation is unchanged")
QUESTION_PREFIX = "question-"
QUESTION_REPLY_PREFIX = "question-reply-"
# The last line of a question card that is still waiting for an answer:
# `QuestionCard::state_label` and `QuestionState::label` in questions.rs.
QUESTION_WITH_PERSON = "Choose an answer, write your own, or cancel the question."
QUESTION_WITH_CHAT = "Asked of the chat that prepared this one first. You can still answer it yourself."
QUESTION_WITH_ADDRESSED_CHAT = "Asked of the chat it was addressed to first. You can still answer it yourself."
# How the card names the linked chat an agent addressed its question to,
# `QuestionRouting::chat_label` in questions.rs. Passed on by that chat, the
# question goes to the chat that prepared the asking one, not up its own way.
QUESTION_ADDRESSED_LABEL = "the chat it was addressed to"
QUESTION_FIRST_HOLDER = re.compile(r"^Asked of \[([^\]]*)\]\(chat:([0-9a-f]{32})\) first\.$", re.M)
QUESTION_PASSED_UP = re.compile(
    r"^(?:\[[^\]]*\]\(chat:([0-9a-f]{32})\) passed it up: |Passed up for \[[^\]]*\]\(chat:([0-9a-f]{32})\): )",
    re.M,
)

GATE_LOG_HEADER = "SEEDDESK_GATE_LOG "
GATE_LOG_FOOTER = "SEEDDESK_GATE_LOG_END "
# The gate's own lines about waiting for the Test Worker Pool, `QUEUED_LINE`
# and `STARTING_LINE` in scripts/test_job_gate.py, read the way the broker's
# `gate_is_queued` reads them: the last of the two says whether it waits.
QUEUED_MARKER = "Gate queued "
STARTING_LINE = "Gate slot free; this gate is starting."
WAITING_BECAUSE = "Waiting because "
# The openings of the lines a running gate reports its progress with: every
# `status_label` in scripts/test_job_gate.py and scripts/flake_gate.py.
PROGRESS_LABELS = ("Test jobs", "Flake Gate runs", "Full Repository jobs", "VM bundle builds", "Preview builds",
                   "Pending app builds and Clippy")
# The line an accepted gate closes with: the gate offer in
# crates/seeddesk-mutator-backend/src/gate/offer.rs.
OFFER_LINE = "This chat now offers, for "
GATE_KINDS = {"acceptance": "authoritative gate", "flake_gate": "Flake Gate"}
GATE_LOG_TAIL_BYTES = 64 * 1024
# A gate that has written nothing for this long may have ended without a
# result, as one does when SeedDesk restarts under it; the answer says so.
SILENT_GATE_MS = 30 * 60 * 1000

PROPOSAL_STATES = {
    "awaiting_approval": "submitted to the merge manager, awaiting the person's approval",
    "queued": "approved, queued at the merge manager",
    "integrating": "approved, being merged by the merge manager",
    "conflict": "approved, but merging it conflicted and went back to the chat",
    "awaiting_conflict_repair": "approved, waiting for the merge manager's repair",
    "awaiting_repair_approval": "approved, its repair awaits the person's approval",
    "integrated": "in the merge manager's integration, not on canonical yet",
    "landed": "landed on canonical",
    "withdrawn": "withdrawn from the merge manager",
    "blocked": "blocked at the merge manager",
}


@dataclass
class Part:

    state: str
    text: str
    at_unix_ms: int | None = None


@dataclass
class ChatState:
    identity: str
    chat: int | None
    label: str
    checked_unix_ms: int
    prepared_by: str | None
    opened: Part
    agent: Part
    gate: Part
    flake_gate: Part
    work: Part
    merge: Part
    offer: Part
    questions: list[Part] = field(default_factory=list)
    coordinator: CoordinatorState | None = None
    plan: Part | None = None


@dataclass
class ChildReportState:
    commit: str | None
    reported_unix_ms: int | None
    accepted: bool | None
    integrated: bool | None
    mode: str = "implementation"
    reviewed_revision: str | None = None


@dataclass
class CoordinatorState:
    parent: str
    gate_mode: str
    gate_mode_unix_ms: int | None
    report: ChildReportState | None
    archive: Part | None = None
    branch_tip: str | None = None
    commit_count: int | None = None
    commits_scope: str = "recent_first_parent"
    commits: list[str] | None = None
    lands_itself: bool = False

    @property
    def hands_work_back(self) -> bool:
        return not self.lands_itself


def coordinator_origin(text: str) -> tuple[str, str] | None:
    match = COORDINATOR_OPENING.match(text)
    return (match.group(1), match.group(2)) if match else None


def coordinator_of(conversation: Conversation) -> CoordinatorState | None:
    first = next((message for message in conversation.messages if message.speaker == USER), None)
    origin = coordinator_origin(first.text) if first else None
    if origin is None:
        return None
    parent, mode = origin
    changed = first.at_unix_ms
    for began, message in timed(conversation.messages):
        match = GATE_MODE_CHANGED.search(message.text) if message.speaker == INSTRUCTION else None
        if match:
            mode, changed = match.group(1), began
    introduction = first.text.split("]\n\n", 1)[0]
    return CoordinatorState(parent, mode, changed, None, lands_itself=LANDS_ITSELF in introduction)


def read_parent(logs: Path, identity: str, cache: dict[str, Conversation | None]) -> Conversation | None:
    if identity not in cache:
        try:
            cache[identity] = chat_transcript.read(logs / f"{identity}.jsonl")
        except OSError:
            cache[identity] = None
    return cache[identity]


def child_report(
    conversation: Conversation, parent: Conversation | None, common: Path | None, found: list[GateLog]
) -> ChildReportState | None:
    reports = []
    for began, message in timed(conversation.messages):
        match = REPORTED_COMMIT.fullmatch(message.text) if message.speaker == SYSTEM and not message.is_notice else None
        if match:
            oid = git(common, "rev-parse", "--verify", f"{match.group(1)}^{{commit}}")
            reports.append(ChildReportState(oid.strip() if oid else match.group(1), began, None, None))
        elif message.speaker == SYSTEM and not message.is_notice and REPORTED_REVIEW.fullmatch(message.text):
            reports.append(ChildReportState(None, began, False, False, "findings_only"))
    child_notes = [(report.reported_unix_ms, report) for report in reports]
    if parent:
        for began, message in timed(parent.messages):
            if message.speaker != INSTRUCTION:
                continue
            # One wake hands over every child's ready news, so this child's
            # review may stand behind others'.
            for review in CHILD_REVIEW.finditer(message.text):
                if review.group(1) != conversation.identity:
                    continue
                item = re.fullmatch(rf"child-report:{conversation.identity}:(\d+)", message.item or "")
                note = next((report for moment, report in reversed(child_notes)
                             if report.mode == "findings_only" and (moment is None or began is None or moment <= began)), None)
                stamp = int(item.group(1)) if item else (note.reported_unix_ms if note else began)
                if note:
                    note.reported_unix_ms, note.reviewed_revision = stamp, review.group(2)
                reports.append(ChildReportState(None, stamp, False, False, "findings_only", review.group(2)))
            for match in CHILD_REPORT.finditer(message.text):
                if match.group(1) != conversation.identity:
                    continue
                accepted = re.search(r"Its own make check (accepted|has not accepted) this exact commit\.", message.text[match.end():])
                # A report handed after a restart retains its original timestamp
                # in its item, or in the matching child's own system note.
                item = re.fullmatch(rf"child-report:{conversation.identity}:(\d+)", message.item or "")
                note = next((report for moment, report in reversed(child_notes)
                             if report.commit == match.group(2) and (moment is None or began is None or moment <= began)), None)
                stamp = int(item.group(1)) if item else (note.reported_unix_ms if note else began)
                verdict = accepted.group(1) == "accepted" if accepted else None
                # The host saves the report just before it writes its note,
                # so their timestamps differ by a few milliseconds. Enrich
                # that note rather than allowing it to hide the full report.
                if note:
                    note.reported_unix_ms, note.accepted = stamp, verdict
                reports.append(ChildReportState(match.group(2), stamp, verdict, None))
    if not reports:
        return None
    report = max(enumerate(reports), key=lambda pair: (pair[1].reported_unix_ms or 0, pair[0]))[1]
    if report.mode == "findings_only":
        return report
    if report.accepted is None and any(
        log.operation == "acceptance" and log.result == "passed" and log.commit == report.commit
        and log.ended_unix_ms is not None and report.reported_unix_ms is not None
        and log.ended_unix_ms <= report.reported_unix_ms for log in found
    ):
        report.accepted = True
    branch = parent.header.get("branch") if parent else None
    if isinstance(branch, str) and branch:
        base = git(common, "merge-base", report.commit, f"refs/heads/{branch}")
        report.integrated = base.strip() == report.commit if base else None
    return report


def archive_part(conversation: Conversation, logs: Path, coordinator: CoordinatorState | None, now: int) -> Part | None:
    if not conversation.archived:
        return None
    archived_at = mtime_ms(logs / f"{conversation.identity}{ARCHIVED_SUFFIX}")
    reason = next(
        ((began, message.text) for began, message in reversed(list(timed(conversation.messages)))
         if message.speaker == SYSTEM and not message.is_notice and message.text in ARCHIVE_REASONS
         and (archived_at is None or (began is not None and began >= archived_at))),
        None,
    )
    if reason:
        return Part(ARCHIVE_REASONS[reason[1]], reason[1], reason[0])
    if coordinator and coordinator.report and coordinator.report.integrated:
        return Part("inferred_after_integration", "archived after reporting work now integrated into its coordinator's branch; automatic archive inferred, initiator not recorded", archived_at)
    return Part("unknown", "archived; who requested it was not recorded", archived_at)




def when(at_unix_ms: int | None) -> str:
    return chat_transcript.when(at_unix_ms) if at_unix_ms is not None else "an unrecorded time"


def ago(at_unix_ms: int | None, now: int) -> str:
    if at_unix_ms is None:
        return ""
    seconds = max(0, (now - at_unix_ms) // 1000)
    if seconds < 60:
        span = f"{seconds} s"
    elif seconds < 3600:
        span = f"{seconds // 60} min"
    elif seconds < 86400:
        span = f"{seconds // 3600} h {seconds % 3600 // 60} min"
    else:
        span = f"{seconds // 86400} d {seconds % 86400 // 3600} h"
    return f" ({span} ago)"


def at(at_unix_ms: int | None, now: int) -> str:
    return when(at_unix_ms) + ago(at_unix_ms, now)


def short(oid: str | None) -> str:
    return (oid or "")[:10]




def mtime_ms(path: Path) -> int | None:
    try:
        return int(path.stat().st_mtime * 1000)
    except OSError:
        return None


def marker(path: Path) -> str | None:
    try:
        if not path.is_file() or path.is_symlink():
            return None
        text = path.read_bytes()[:256].decode(errors="replace").strip()
    except OSError:
        return None
    return text if IDENTITY.match(text) else None


def common_directory(logs: Path) -> Path | None:
    """The common Git directory: the one the chat store lives in, as
    ``<common>/seeddesk/mutator-chats``, else the current checkout's."""
    if logs.name == "mutator-chats" and logs.parent.name == "seeddesk":
        return logs.parent.parent
    try:
        found = subprocess.run(
            ["git", "rev-parse", "--path-format=absolute", "--git-common-dir"],
            capture_output=True,
            text=True,
            check=False,
            timeout=60,
        ).stdout.strip()
    except (OSError, subprocess.TimeoutExpired):
        return None
    return Path(found) if found else None


def git(common: Path | None, *arguments: str) -> str | None:
    """Git's output in `common`, or None when it failed. Never takes an optional lock."""
    if common is None:
        return None
    command = ["git", f"--git-dir={os.fspath(common)}", *arguments]
    environment = dict(os.environ, GIT_OPTIONAL_LOCKS="0", LC_ALL="C")
    environment.pop("GIT_DIR", None)
    environment.pop("GIT_WORK_TREE", None)
    try:
        completed = subprocess.run(command, capture_output=True, env=environment, check=False, timeout=60)
    except (OSError, subprocess.TimeoutExpired):
        return None
    if completed.returncode != 0:
        return None
    return completed.stdout.decode(errors="replace")




def handed(message: Message) -> bool:
    return message.speaker in (USER, INSTRUCTION)


def timed(messages: list[Message]) -> Iterable[tuple[int | None, Message]]:
    """Every message with the time it began; an untimed one began with the timed one before it."""
    began = None
    for message in messages:
        if message.at_unix_ms is not None:
            began = message.at_unix_ms
        yield began, message


def opened_part(conversation: Conversation, logs: Path, prepared_by: str | None, now: int, *, coordinator: bool = False) -> Part:
    created = chat_transcript._integer(conversation.header.get("created_unix_ms"))
    origin = (f"created {when(created)} by coordinator {prepared_by}" if coordinator else
              f"prepared {when(created)} by chat {prepared_by}" if prepared_by else f"created {when(created)}")
    archived = logs / f"{conversation.identity}{ARCHIVED_SUFFIX}"
    first = next((began for began, message in timed(conversation.messages) if handed(message)), None)
    started = any(handed(message) for message in conversation.messages)
    if conversation.archived:
        archived_at = mtime_ms(archived)
        opened = f"opened {when(first)}, " if started else "never opened, "
        return Part("archived", f"archived {at(archived_at, now)}; {opened}{origin}", archived_at)
    if not started:
        return Part(
            "not_opened",
            f"not yet: nothing has gone to its agent since it was {origin}{ago(created, now)}",
            created,
        )
    return Part("opened", f"yes, {at(first, now)}: its opening went to its agent then; {origin}", first)




@dataclass
class Activity:
    # Calls started and not yet ended: call -> (started, what it does).
    open_calls: dict[str, tuple[int, str]] = field(default_factory=dict)
    events: list[tuple[int, str]] = field(default_factory=list)


def read_activity(path: Path) -> Activity:
    activity = Activity()
    try:
        lines = path.open(errors="replace")
    except OSError:
        return activity
    with lines:
        for record in chat_transcript.records_of(lines):
            if record.get("kind") != "event":
                continue
            moment = chat_transcript._integer(record.get("at_unix_ms"))
            call = record.get("call")
            status = record.get("status")
            if moment is None or not isinstance(call, str):
                continue
            activity.events.append((moment, str(status)))
            if status == "started":
                started, what = activity.open_calls.get(call, (moment, "a tool call"))
                command = record.get("command")
                summary = record.get("summary")
                if isinstance(command, str) and command.strip():
                    what = f"`{command.strip().splitlines()[0][:160]}`"
                elif isinstance(summary, str) and summary.strip() and not what.startswith("`"):
                    what = summary.strip()[:1].lower() + summary.strip()[1:160]
                activity.open_calls[call] = (started, what)
            else:
                activity.open_calls.pop(call, None)
    return activity


def agent_part(conversation: Conversation, activity: Activity, now: int) -> Part:
    """Infers agent state from event order: handed messages start/continue work, bare answers leave
    it idle, and later tool/progress events resume working. Parks, usage limits, and stops hold
    until the next handed message, ignoring trailing output in that turn.
    """
    events: list[tuple[int, int, Message | None]] = [
        (began, order, message)
        for order, (began, message) in enumerate(timed(conversation.messages))
        if began is not None
    ]
    events += [(moment, len(events) + order, None) for order, (moment, _) in enumerate(activity.events)]
    events.sort(key=lambda event: (event[0], event[1]))

    state = "not_started"
    since: int | None = None  # when the state began
    turn: int | None = None  # when the turn it is working in began
    last: int | None = None  # the last thing it recorded in that turn
    detail = ""
    for moment, _order, message in events:
        if message is None or message.is_progress:
            # A tool call or a progress line: it goes on working, and a park,
            # a limit or a stop it made in the same turn stands.
            if state in ("working", "idle"):
                state, last = "working", moment
            continue
        item = message.item or ""
        park = next((word for prefix, word in PARKS.items() if item.startswith(prefix)), None)
        if handed(message):
            state, since, turn, last, detail = "working", moment, moment, moment, ""
        elif message.speaker == AGENT:
            if state == "working":
                state, since = "idle", moment
        elif message.is_notice and park is not None:
            if park == PARKS["restart-wait:"] and message.text.startswith(TIMED_PARK_NOTICE):
                park = PARKED_FOR_TIME
            state, since, detail = park, moment, message.text.strip().splitlines()[0]
        elif message.speaker == FAILURE and message.text.startswith(PARKED_WAIT_ENDED):
            state, since, detail = "wait_ended", moment, message.text[len(PARKED_WAIT_ENDED):].strip()
        elif message.is_notice and item.startswith(USAGE_LIMIT_PREFIX):
            state, since, detail = "usage_limited", moment, message.text.strip()
        elif message.is_notice and item.startswith(USAGE_LIMIT_RESOLVED_PREFIX):
            state, since, turn, last, detail = "working", moment, moment, moment, ""
        elif message.speaker == SYSTEM and not message.is_notice:
            ended = STOPPED_LINE.search(message.text)
            if message.text.strip() == STOPPED_BY_PERSON:
                state, since, detail = "stopped", moment, "who requested the stop was not recorded"
            elif message.text.strip() == COORDINATOR_STOP:
                state, since, detail = "stopped", moment, "its coordinator requested it"
            elif ended is not None:
                state, since, detail = "stopped", moment, ended.group(1)
            elif message.text.startswith(TURN_ERROR_PREFIX):
                summary = " ".join(message.text[len(TURN_ERROR_PREFIX) :].split())
                if len(summary) > 200:
                    summary = summary[:197] + "…"
                state, since, detail = "error", moment, summary or "provider turn error"

    if state == "not_started":
        return Part("not_started", "not started: nobody has opened this chat yet", None)
    if state in PARKS.values() or state == PARKED_FOR_TIME:
        return Part(state, f"parked since {at(since, now)}: {detail}", since)
    if state == "wait_ended":
        return Part(state, f"not parked any more since {at(since, now)}: its wait ended because {detail}", since)
    if state == "usage_limited":
        return Part(state, f"stopped by a provider usage limit since {at(since, now)}: {detail}", since)
    if state == "error":
        return Part(state, f"stopped by a turn error {at(since, now)}: {detail}", since)
    if state == "stopped":
        return Part(state, f"stopped {at(since, now)} ({detail}); writing to it takes it up again", since)
    if state == "idle":
        return Part(
            "idle",
            f"idle since {at(since, now)}: its last answer began then, and nothing is recorded after it",
            since,
        )
    running = ""
    current = [(started, what) for started, what in activity.open_calls.values() if turn is None or started >= turn]
    if current:
        started, what = max(current)
        running = f", {what if not what.startswith('`') else 'running ' + what} since {when(started)}"
    return Part(
        "working",
        f"working since {when(turn)}{running}; the last thing it recorded was at {at(last, now)}",
        last,
    )




@dataclass
class GateLog:
    attempt: str
    commit: str
    operation: str
    preview: object
    started_unix_ms: int | None
    written_unix_ms: int | None
    result: str | None = None
    elapsed_ms: int | None = None
    ended_by: str | None = None
    progress: str | None = None
    waiting: str | None = None
    offer: str | None = None
    expected_repositories: list[list[str]] | None = None

    @property
    def ended_unix_ms(self) -> int | None:
        if self.started_unix_ms is None or self.elapsed_ms is None:
            return self.written_unix_ms
        return self.started_unix_ms + self.elapsed_ms


def read_gate_log(path: Path) -> GateLog | None:
    try:
        with path.open("rb") as handle:
            first = handle.readline().decode(errors="replace")
            handle.seek(0, os.SEEK_END)
            size = handle.tell()
            handle.seek(max(0, size - GATE_LOG_TAIL_BYTES))
            tail = handle.read().decode(errors="replace").splitlines()
    except OSError:
        return None
    if not first.startswith(GATE_LOG_HEADER):
        return None
    try:
        header = json.loads(first[len(GATE_LOG_HEADER) :])
    except json.JSONDecodeError:
        return None
    if not isinstance(header, dict) or not isinstance(header.get("commit"), str):
        return None
    log = GateLog(
        attempt=str(header.get("attempt") or ""),
        commit=header["commit"],
        operation=str(header.get("operation") or ""),
        preview=header.get("preview"),
        started_unix_ms=chat_transcript._integer(header.get("started_unix_ms")),
        written_unix_ms=mtime_ms(path),
        expected_repositories=header.get("expected_repositories"),
    )
    waiting: str | None = None
    for line in tail:
        line = line.strip()
        if any(line.startswith(f"{label}: ") for label in PROGRESS_LABELS):
            # A progress line says how far it got and what the next job
            # waits behind, so it supersedes an earlier wait.
            log.progress, waiting = line, None
            continue
        if line.startswith(GATE_LOG_FOOTER):
            try:
                footer = json.loads(line[len(GATE_LOG_FOOTER) :])
            except json.JSONDecodeError:
                continue
            if isinstance(footer, dict):
                log.result = str(footer.get("result") or "ended")
                log.elapsed_ms = chat_transcript._integer(footer.get("elapsed_ms"))
                ended_by = footer.get("ended_by")
                log.ended_by = ended_by if isinstance(ended_by, str) else None
        elif line.startswith(QUEUED_MARKER):
            reason = line.split(WAITING_BECAUSE, 1)
            waiting = reason[1].rstrip(".") if len(reason) == 2 else "the gates ahead of it start first"
        elif line == STARTING_LINE:
            waiting = None
        elif line.startswith(OFFER_LINE):
            # "<commit>: <offer>"; the commit is the one the gate gated.
            log.offer = re.sub(r"^[0-9a-f]+: ", "", line[len(OFFER_LINE) :])
    log.waiting = waiting
    return log


def gate_logs(logs: Path, identity: str) -> list[GateLog]:
    paths: dict[str, Path] = {}
    for directory in (logs, logs.parent / "mutator-gate-logs"):
        if not directory.is_dir():
            continue
        for path in directory.glob(f"{identity}.gate-*.log"):
            paths.setdefault(path.name, path)
    found = [read_gate_log(path) for path in paths.values()]
    return sorted((log for log in found if log is not None), key=lambda log: log.started_unix_ms or 0)


def gate_part(found: list[GateLog], operation: str, now: int) -> Part:
    name = GATE_KINDS[operation]
    of_kind = [log for log in found if log.operation == operation]
    if not of_kind:
        return Part("none", f"no {name} has run for this chat", None)
    log = of_kind[-1]
    commit = short(log.commit)
    if log.result is None:
        started = f"started {when(log.started_unix_ms)} for {commit}"
        written = f"its log was last written {at(log.written_unix_ms, now)}"
        silent = ""
        if log.written_unix_ms is not None and now - log.written_unix_ms > SILENT_GATE_MS:
            silent = (
                "; nothing has been written for that long, so it may have ended without a result, "
                "as a gate does when SeedDesk restarts under it"
            )
        if log.waiting is not None:
            return Part(
                "waiting",
                f"waiting in the Test Worker Pool ({started}): {log.waiting}; {written}{silent}",
                log.written_unix_ms,
            )
        if log.progress is not None:
            return Part("running", f"running ({started}): {log.progress}; {written}{silent}", log.written_unix_ms)
        return Part("preparing", f"preparing ({started}); {written}{silent}", log.written_unix_ms)
    ended = at(log.ended_unix_ms, now)
    if log.result == "passed":
        return Part("passed", f"passed for {commit} {ended}", log.ended_unix_ms)
    if log.result == "failed":
        return Part("failed", f"failed for {commit} {ended}", log.ended_unix_ms)
    if log.result == "cancelled":
        return Part("cancelled", f"cancelled for {commit} {ended}", log.ended_unix_ms)
    if log.result == "interrupted":
        why = f" ({log.ended_by})" if log.ended_by else ""
        return Part("interrupted", f"interrupted for {commit} {ended}{why}", log.ended_unix_ms)
    if log.result == "host_unusable":
        return Part("host_unusable", f"ended for {commit} {ended}: the host could not run it", log.ended_unix_ms)
    return Part(log.result, f"ended ({log.result}) for {commit} {ended}", log.ended_unix_ms)




@dataclass
class Proposal:
    proposal_id: str
    commit: str
    status: str
    detail: str
    submitted_unix_ms: int | None
    changed_unix_ms: int | None


def proposal_of(record: dict) -> Proposal | None:
    status = record.get("status")
    name = status.get("status") if isinstance(status, dict) else None
    if not isinstance(record.get("proposal_id"), str) or not isinstance(name, str):
        return None
    detail = ""
    if name == "landed":
        detail = str(status.get("canonical_oid") or "")
    elif name == "blocked":
        detail = str(status.get("reason") or "")
    elif name == "conflict":
        detail = str(status.get("notice") or "")
    submitted = chat_transcript._integer(record.get("submitted_unix_ms"))
    return Proposal(
        proposal_id=record["proposal_id"],
        commit=str(record.get("commit_oid") or ""),
        status=name,
        detail=detail,
        submitted_unix_ms=submitted,
        changed_unix_ms=chat_transcript._integer(record.get("approved_unix_ms")) or submitted,
    )


def proposals_for(common: Path | None, branch: str) -> list[Proposal]:
    """Every proposal of the chat's branch the merge manager holds or retired, oldest first."""
    if common is None or not branch:
        return []
    manager = common / "seeddesk" / "merge-manager"
    records: dict[str, Proposal] = {}
    try:
        with (manager / "record-archive.jsonl").open(errors="replace") as lines:
            for line in lines:
                if branch not in line:
                    continue
                for record in chat_transcript.records_of([line]):
                    proposal = record.get("proposal")
                    if isinstance(proposal, dict) and proposal.get("chat_id") == branch:
                        found = proposal_of(proposal)
                        if found is not None:
                            records[found.proposal_id] = found
    except OSError:
        pass
    try:
        state = json.loads((manager / "state.json").read_text())
    except (OSError, json.JSONDecodeError):
        state = {}
    for record in (state.get("proposals") or []) if isinstance(state, dict) else []:
        if isinstance(record, dict) and record.get("chat_id") == branch:
            found = proposal_of(record)
            if found is not None:
                records[found.proposal_id] = found
    changes = status_changes(manager / "events.jsonl")
    for proposal in records.values():
        proposal.changed_unix_ms = changes.get(proposal.proposal_id, proposal.changed_unix_ms)
    return sorted(records.values(), key=lambda proposal: proposal.submitted_unix_ms or 0)


_STATUS_CHANGES: dict[tuple[str, int, int], dict[str, int]] = {}


def status_changes(path: Path) -> dict[str, int]:
    """When each proposal's status last changed, from the merge manager's
    event log, read once however many chats one report covers."""
    try:
        stat = path.stat()
    except OSError:
        return {}
    key = (os.fspath(path), stat.st_mtime_ns, stat.st_size)
    if key not in _STATUS_CHANGES:
        changes: dict[str, int] = {}
        try:
            with path.open(errors="replace") as lines:
                for line in lines:
                    if "proposal_status_changed" not in line:
                        continue
                    for event in chat_transcript.records_of([line]):
                        kind = event.get("kind")
                        moment = chat_transcript._integer(event.get("timestamp_unix_ms"))
                        if isinstance(kind, dict) and isinstance(kind.get("proposal_id"), str) and moment is not None:
                            changes[kind["proposal_id"]] = moment
        except OSError:
            pass
        _STATUS_CHANGES.clear()
        _STATUS_CHANGES[key] = changes
    return _STATUS_CHANGES[key]


def merge_part(proposals: list[Proposal], now: int) -> Part:
    if not proposals:
        return Part("none", "nothing of this chat's has been submitted to the merge manager", None)
    proposal = proposals[-1]
    words = PROPOSAL_STATES.get(proposal.status, f"at the merge manager ({proposal.status})")
    detail = ""
    if proposal.status == "landed" and proposal.detail:
        detail = f" in canonical commit {short(proposal.detail)}"
    elif proposal.detail:
        detail = f": {proposal.detail}"
    return Part(
        proposal.status,
        f"{short(proposal.commit)} {words}{detail}, since {at(proposal.changed_unix_ms, now)}",
        proposal.changed_unix_ms,
    )




@dataclass
class Work:
    checkout: Path | None
    head: str | None
    head_unix_ms: int | None
    ahead: int | None
    uncommitted: int
    uncommitted_unix_ms: int | None
    repositories: list[tuple[str, str | None, int | None]] = field(default_factory=list)
    uncertainty: str = ""
    record_identity: tuple | None = None


def checkout_of(header: dict) -> Path | None:
    directory = header.get("worktree")
    if not isinstance(directory, str) or not directory:
        return None
    candidate = Path(directory) / "SeedDesk" if header.get("worktrees_on_demand") else Path(directory)
    return candidate if (candidate / ".git").exists() else None


def read_work(common: Path | None, header: dict, *, recorded_base: bool = False,
              logs: Path | None = None, identity: str | None = None) -> Work:
    if logs is not None and header.get("worktrees_on_demand"):
        return read_repository_work(common, header, logs, identity or str(header.get("uuid", "")),
                                    recorded_base=recorded_base)
    branch = header.get("branch") if isinstance(header.get("branch"), str) else ""
    checkout = checkout_of(header)
    head = None
    if branch:
        output = git(common, "rev-parse", "--verify", "--quiet", f"refs/heads/{branch}^{{commit}}")
        head = output.strip() if output else None
    head_unix_ms = ahead = None
    if head:
        stamp = git(common, "log", "-1", "--format=%ct", head)
        head_unix_ms = int(stamp.strip()) * 1000 if stamp and stamp.strip().isdigit() else None
        base_branch = header.get("base_branch")
        base = None
        if not recorded_base and isinstance(base_branch, str) and base_branch:
            output = git(common, "merge-base", head, f"refs/heads/{base_branch}")
            base = output.strip() if output else None
        if base is None and isinstance(header.get("base_oid"), str):
            base = header["base_oid"]
        if base:
            count = git(common, "rev-list", "--count", f"{base}..{head}")
            ahead = int(count.strip()) if count and count.strip().isdigit() else None
    uncommitted = 0
    newest = None
    if checkout is not None:
        if common is None:
            return Work(checkout, head, head_unix_ms, ahead, 0, None,
                        uncertainty="its worktree could not be read")
        try:
            changes = chat_worktrees.open_checkout(common, checkout, timeout=60).uncommitted("normal")
        except (OSError, ValueError):
            return Work(checkout, head, head_unix_ms, ahead, 0, None,
                        uncertainty="its worktree could not be read")
        for _state, path in changes:
            uncommitted += 1
            changed = mtime_ms(checkout / path)
            if changed is not None:
                newest = max(newest or 0, changed)
    return Work(checkout, head, head_unix_ms, ahead, uncommitted, newest)


def read_repository_work(common: Path | None, header: dict, logs: Path, identity: str,
                         *, recorded_base: bool) -> Work:
    work = Work(None, None, None, None, 0, None)
    sidecar = logs / f"{identity}.worktrees"
    try:
        entries, work.record_identity = chat_worktrees.read(sidecar)
        opened = [entry for entry in entries if entry['opened']]
    except FileNotFoundError:
        # Older hosts do not project sidecars. Retain their SeedDesk-only
        # reading, but it cannot match a log that names asset repositories.
        return read_work(common, header, recorded_base=recorded_base)
    except (OSError, ValueError, UnicodeDecodeError) as error:
        work.uncertainty = f'its repository work is unknown: {error}'
        return work
    directory = header.get('worktree')
    if not isinstance(directory, str) or not directory:
        work.uncertainty = 'its workspace location is unknown'
        return work
    workspace = Path(directory)
    for entry in sorted(opened, key=lambda entry: entry['repository']):
        name = entry['repository']
        checkout = workspace / name
        head = None
        changes = None
        repo_common = None
        try:
            repo_common = chat_worktrees.repository_common(common, name)
            if repo_common is not None:
                # Read the actual checkout, never a stale branch with a missing tree.
                reader = chat_worktrees.open_checkout(repo_common, checkout, timeout=60)
                head = reader.head()
                changes = reader.uncommitted('normal')
        except (OSError, ValueError):
            head = None
            changes = None
        base = entry['base_oid']
        if head and not recorded_base:
            merged = git(repo_common, 'merge-base', head, f"refs/heads/{entry['base_branch']}")
            if merged:
                base = merged.strip()
        count = git(repo_common, 'rev-list', '--count', f'{base}..{head}') if head else None
        ahead = int(count.strip()) if count and count.strip().isdigit() else None
        if head is None or changes is None or ahead is None:
            work.uncertainty = f'{name}: its checkout, committed head or base-relative work could not be read'
        work.repositories.append((name, head, ahead))
        if changes is not None:
            for _state, changed_path in changes:
                work.uncommitted += 1
                stamp = mtime_ms(checkout / changed_path)
                work.uncommitted_unix_ms = max(work.uncommitted_unix_ms or 0, stamp or 0) or None
        if name == 'SeedDesk':
            work.checkout, work.head, work.ahead = checkout, head, ahead
    if opened and work.head is None and not any(entry['repository'] == 'SeedDesk' for entry in opened):
        baseline = workspace.with_name(workspace.name + '.gate')
        if common is not None:
            try:
                work.head = chat_worktrees.open_checkout(common, baseline, timeout=60).head()
            except (OSError, ValueError):
                work.head = None
        if work.head is None:
            work.uncertainty = 'the broker\'s SeedDesk baseline could not be read'
    if work.head:
        stamp = git(common, 'log', '-1', '--format=%ct', work.head)
        work.head_unix_ms = int(stamp.strip()) * 1000 if stamp and stamp.strip().isdigit() else None
    return work


def acceptance_matches(work: Work, log: GateLog) -> bool:
    if work.uncertainty or work.uncommitted or not work.head or log.commit != work.head or log.result != 'passed':
        return False
    repositories = [[name, head] for name, head, _ahead in work.repositories if name != 'SeedDesk']
    if log.expected_repositories is None:
        return not repositories
    return log.expected_repositories == sorted(repositories)


def work_part(work: Work, accepted: GateLog | None, now: int, *, child: bool = False) -> Part:
    if work.uncertainty:
        return Part('unknown', work.uncertainty)
    apps = [(name, head, ahead) for name, head, ahead in work.repositories if name != 'SeedDesk']
    if apps:
        text = '; '.join(f'{name}: {short(head or "")} ({ahead} commits since its base)' for name, head, ahead in apps)
        text += f'; SeedDesk baseline {short(work.head or "")}'
        if work.uncommitted:
            return Part('uncommitted', text + f'; {work.uncommitted} uncommitted changes', work.uncommitted_unix_ms)
        if accepted:
            return Part('accepted', text + f'; passed its gate {at(accepted.ended_unix_ms, now)}', accepted.ended_unix_ms)
        return Part('committed', text + '; this repository snapshot has no current acceptance', work.head_unix_ms)
    if work.checkout is None and work.head is None:
        return Part("no_worktree", "no worktree opened yet, so nothing committed", None)
    held = ""
    if work.uncommitted:
        held = (
            f"; its worktree holds {work.uncommitted} uncommitted "
            f"{'change' if work.uncommitted == 1 else 'changes'}, the newest written {at(work.uncommitted_unix_ms, now)}"
        )
    if work.head is None:
        return Part("uncommitted" if work.uncommitted else "no_commits", f"nothing committed{held}", work.uncommitted_unix_ms)
    commits = "" if work.ahead is None else f" ({work.ahead} {'commit' if work.ahead == 1 else 'commits'} since its base)"
    if accepted is not None:
        return Part(
            "accepted" if not work.uncommitted else "uncommitted",
            f"its last commit {short(work.head)}{commits} passed its gate {at(accepted.ended_unix_ms, now)}{held}",
            work.uncommitted_unix_ms if work.uncommitted else accepted.ended_unix_ms,
        )
    if work.ahead == 0 and not child:
        return Part(
            "uncommitted" if work.uncommitted else "no_commits",
            f"nothing committed since its base{held}",
            work.uncommitted_unix_ms,
        )
    return Part(
        "uncommitted" if work.uncommitted else "committed",
        f"its branch tip {work.head}{commits}, made {at(work.head_unix_ms, now)}, has no recorded acceptance{held}"
        if child else f"its last commit {short(work.head)}{commits}, made {at(work.head_unix_ms, now)}, has not passed a gate{held}",
        work.uncommitted_unix_ms if work.uncommitted else work.head_unix_ms,
    )


def offer_words(log: GateLog) -> str:
    if log.offer:
        return log.offer
    preview = log.preview if isinstance(log.preview, dict) else {}
    if preview.get("preview") == "documentation":
        return "Merge documentation"
    return "Try this version, or a merge without a preview when the change reaches what keeps running (this gate's log does not say which)"


def offer_part(work: Work, accepted: GateLog | None, proposals: list[Proposal], agent: Part, now: int) -> Part:
    if work.uncertainty:
        return Part('unknown', f'offer unknown: {work.uncertainty}')
    if accepted is None:
        return Part("none", "nothing: no commit of this chat's has passed its gate as it stands", None)
    submitted = [proposal for proposal in proposals if proposal.commit == work.head and proposal.status != "withdrawn"]
    if submitted:
        return Part("none", f"nothing: {short(work.head)} is already at the merge manager", submitted[-1].changed_unix_ms)
    if work.uncommitted:
        return Part("none", "nothing until its uncommitted changes are committed and gated", work.uncommitted_unix_ms)
    words = offer_words(accepted)
    if agent.state in ("idle", "stopped", "wait_ended", "error"):
        since = max(moment for moment in (agent.at_unix_ms, accepted.ended_unix_ms, 0) if moment is not None)
        return Part("showing", f"{words} — showing since {at(since or None, now)}", since or None)
    hidden = "its agent is parked" if agent.state.startswith("parked") else "its agent is working"
    return Part("hidden", f"{words} — hidden while {hidden}; it shows once the agent is idle", accepted.ended_unix_ms)




def question_parts(conversation: Conversation, logs: Path, prepared_by: str | None, now: int) -> list[Part]:
    replied = {
        message.item[len(QUESTION_REPLY_PREFIX) :]
        for message in conversation.messages
        if message.is_notice and (message.item or "").startswith(QUESTION_REPLY_PREFIX)
    }
    parts = []
    for began, message in timed(conversation.messages):
        item = message.item or ""
        if not message.is_notice or not item.startswith(QUESTION_PREFIX) or item.startswith(QUESTION_REPLY_PREFIX):
            continue
        if item[len(QUESTION_PREFIX) :] in replied:
            continue
        lines = [line for line in message.text.strip().splitlines() if line.strip()]
        if not lines or lines[-1].strip() not in (
            QUESTION_WITH_PERSON,
            QUESTION_WITH_CHAT,
            QUESTION_WITH_ADDRESSED_CHAT,
        ):
            continue
        asked = next((line.strip() for line in lines[1:] if not line.startswith("- ")), lines[0])
        if lines[-1].strip() == QUESTION_WITH_PERSON:
            holder = "the person holds it"
        else:
            passed = [first or second for first, second in QUESTION_PASSED_UP.findall(message.text)]
            first = QUESTION_FIRST_HOLDER.search(message.text)
            addressed = first is not None and first.group(1) == QUESTION_ADDRESSED_LABEL
            if passed:
                # The chat it was addressed to hands it to the asking chat's
                # own parent; every other chat to the chat that prepared it.
                if addressed and passed == [first.group(2)]:
                    above = prepared_by
                else:
                    above = marker(logs / f"{passed[-1]}{SPAWNED_BY_SUFFIX}")
                holder = (
                    f"chat {above} holds it, after chat {passed[-1]} passed it up"
                    if above
                    else f"a chat further up holds it, after chat {passed[-1]} passed it up"
                )
            elif first is not None and addressed:
                holder = f"chat {first.group(2)}, the chat it was addressed to, holds it"
            elif first is not None:
                holder = f"chat {first.group(2)}, the chat that prepared this one, holds it"
            elif prepared_by:
                holder = f"chat {prepared_by}, the chat that prepared this one, holds it"
            else:
                holder = "the chat that prepared this one holds it"
        if len(asked) > 160:
            asked = asked[:157] + "…"
        parts.append(Part("open", f"asked {at(began, now)}, {holder}: {asked}", began))
    return parts






def plan_part(logs: Path, identity: str, now: int) -> Part | None:
    """How far the plan a chat keeps has got and what it is on, read as the
    window's row reads it, or None for a chat that keeps no plan."""
    path = logs / f"{identity}{PLAN_SUFFIX}"
    try:
        if path.stat().st_size > MAX_PLAN_BYTES:
            return Part("unreadable", "its plan record exceeds its bound")
        plan = json.loads(path.read_text(encoding="utf-8"))
    except FileNotFoundError:
        return None
    except (OSError, ValueError):
        return Part("unreadable", "its plan record cannot be read")
    if not isinstance(plan, dict) or plan.get("schema") != PLAN_SCHEMA:
        return Part("unreadable", "its plan record is in another format")
    done = total = blocked = bound = 0
    doing: tuple[str, str] | None = None
    following: tuple[str, str] | None = None
    for section in plan.get("sections") or []:
        for item in (section.get("items") or []) if isinstance(section, dict) else []:
            if not isinstance(item, dict):
                continue
            status = item.get("status", "todo")
            if item.get("child"):
                bound += 1
            if status == "dropped":
                continue
            total += 1
            name = (str(item.get("id", "")), str(item.get("title", "")))
            if status == "done":
                done += 1
            elif status == "blocked":
                blocked += 1
            elif status == "doing" and doing is None:
                doing = name
            elif status == "todo" and following is None:
                following = name
    if total == 0:
        words = "no items yet"
    else:
        words = f"{done}/{total} done"
        if doing:
            words += f" · now {doing[0]} {doing[1]}"
        elif following:
            words += f" · next {following[0]} {following[1]}"
        elif done == total:
            words += " · all done"
        if blocked:
            words += f" · {blocked} blocked"
    updated = plan.get("updated_unix_ms") if isinstance(plan.get("updated_unix_ms"), int) else None
    words += f"; changed {at(updated, now)}"
    if bound:
        items = "1 item follows a child chat" if bound == 1 else f"{bound} items follow child chats"
        words += f"; {items}, counted as the plan records them: each child's own status says where it stands"
    return Part("plan", words, updated)


def label_of(conversation: Conversation) -> str:
    opening = next((message.text for message in conversation.messages if message.speaker == USER), "")
    line = next((line.strip().lstrip("#").strip() for line in opening.splitlines() if line.strip()), "")
    return (line[:77] + "…") if len(line) > 80 else (line or "no opening yet")


def chat_state(logs: Path, transcript: Path, now: int | None = None, *, cache: dict[str, Conversation | None] | None = None,
               all_commits: bool = False) -> ChatState:
    now = now if now is not None else int(time.time() * 1000)
    conversation = chat_transcript.read(transcript)
    identity = conversation.identity
    header = conversation.header
    common = common_directory(logs)
    prepared_by = marker(logs / f"{identity}{SPAWNED_BY_SUFFIX}")
    coordinator = coordinator_of(conversation)
    parent_identity = coordinator.parent if coordinator else prepared_by
    activity = read_activity(logs / f"{identity}{ACTIVITY_SUFFIX}")
    agent = agent_part(conversation, activity, now)
    found = gate_logs(logs, identity)
    hands_back = coordinator is not None and coordinator.hands_work_back
    work = read_work(common, header, recorded_base=hands_back, logs=logs, identity=conversation.identity)
    if coordinator:
        parent = read_parent(logs, coordinator.parent, cache if cache is not None else {})
        coordinator.report = child_report(conversation, parent, common, found)
        coordinator.branch_tip = work.head
        coordinator.commits_scope = "all" if all_commits else "recent_first_parent"
        if work.head and isinstance(header.get("base_oid"), str):
            revision_range = f"{header['base_oid']}..{work.head}"
            count = git(common, "rev-list", "--count", revision_range)
            coordinator.commit_count = int(count.strip()) if count and count.strip().isdigit() else None
            selection = ["--reverse"] if all_commits else ["--first-parent", f"--max-count={RECENT_COMMITS}"]
            history = git(common, "log", *selection, "--format=%H %s", revision_range)
            coordinator.commits = history.splitlines() if history is not None else None
            if coordinator.commits is not None and not all_commits:
                # Keep even an unusually long subject from flooding status or JSON.
                limit = 41 + COMMIT_SUBJECT_CHARS  # Full oid, space, subject.
                coordinator.commits = [line if len(line) <= limit else line[:limit] + "…"
                                       for line in coordinator.commits]
    archive = archive_part(conversation, logs, coordinator, now)
    if coordinator:
        coordinator.archive = archive
    if archive:
        agent = Part("archived", f"archived {at(archive.at_unix_ms, now)}: {archive.text}", archive.at_unix_ms)
    latest_acceptance = next((log for log in reversed(found) if log.operation == 'acceptance'), None)
    accepted = latest_acceptance if latest_acceptance and acceptance_matches(work, latest_acceptance) else None
    if accepted is not None:
        reread = read_work(common, header, recorded_base=hands_back, logs=logs, identity=conversation.identity)
        if reread != work:
            work = reread
            work.uncertainty = 'its repository snapshot changed while status was read'
            accepted = None
    proposals = proposals_for(common, header.get("branch") if isinstance(header.get("branch"), str) else "")
    working = work_part(work, accepted, now, child=coordinator is not None)
    if coordinator and coordinator.report and coordinator.report.mode == "findings_only" and work.head is None and not work.uncommitted:
        working = Part("review_completed", "completed read-only review; nothing is offered for merging", coordinator.report.reported_unix_ms)
    elif coordinator and coordinator.report and work.head is None and not work.uncommitted:
        working = Part("branch_unavailable", "reported work exists; its branch tip is unavailable, even if its worktree was reaped", coordinator.report.reported_unix_ms)
    if coordinator and coordinator.report and coordinator.report.commit == work.head and coordinator.report.accepted and accepted is None and not work.uncommitted:
        working = Part("accepted", f"branch tip {work.head}; its report records acceptance by its own make check {at(coordinator.report.reported_unix_ms, now)}", coordinator.report.reported_unix_ms)
    if coordinator and coordinator.report and coordinator.report.mode == "findings_only":
        offer = Part("none", "completed review: nothing is offered for merging")
    elif hands_back:
        offer = Part("none", "child chat: its coordinator merges its reported commit; no Try or Merge control")
    else:
        offer = offer_part(work, accepted, proposals, agent, now)
    number = header.get("chat")
    return ChatState(
        identity=identity,
        chat=number if isinstance(number, int) and not isinstance(number, bool) else None,
        label=label_of(conversation),
        checked_unix_ms=now,
        prepared_by=prepared_by,
        opened=opened_part(conversation, logs, parent_identity, now, coordinator=coordinator is not None),
        agent=agent,
        gate=gate_part(found, "acceptance", now),
        flake_gate=gate_part(found, "flake_gate", now),
        work=working,
        merge=Part("coordinator", f"this child's work goes to coordinator {coordinator.parent}") if hands_back else merge_part(proposals, now),
        offer=offer,
        questions=question_parts(conversation, logs, parent_identity, now),
        coordinator=coordinator,
        plan=plan_part(logs, identity, now),
    )


def missing_chat(logs: Path, identity: str) -> str:
    remains = []
    if any(logs.glob(f"{identity}.gate-*.log")):
        remains.append("gate logs")
    common = common_directory(logs)
    refs = git(common, "for-each-ref", "--count=1", "--format=%(refname)", f"refs/heads/mutator/{identity}/")
    if refs and refs.strip():
        remains.append("a branch")
    if remains:
        return f"Chat {identity} was deleted: its conversation is gone, while its {' and '.join(remains)} remain."
    return (
        f"No chat {identity} is visible here. A chat prepared moments ago appears as soon as it is created; "
        "otherwise the identity is wrong, or the chat was deleted."
    )


def prepared_by(logs: Path, parent: str) -> list[Path]:
    found = set()
    for path in logs.glob(f"*{SPAWNED_BY_SUFFIX}"):
        identity = path.name[: -len(SPAWNED_BY_SUFFIX)]
        if IDENTITY.match(identity) and marker(path) == parent:
            transcript = logs / f"{identity}.jsonl"
            if transcript.is_file():
                found.add(transcript)

    # Coordinator children have no Prepare-chat descent marker. Only the
    # first user message can be their host-generated opening: do not mistake
    # a later quotation or an agent answer for a creation record.
    for transcript in logs.glob("*.jsonl"):
        if not IDENTITY.fullmatch(chat_transcript.chat_of(transcript)) or transcript in found:
            continue
        try:
            with transcript.open(errors="replace") as lines:
                first = next((record for record in chat_transcript.records_of(lines) if record.get("kind") == USER), {})
            origin = coordinator_origin(chat_transcript._string(first, "text") or "")
            if origin and origin[0] == parent:
                found.add(transcript)
        except OSError:
            continue

    def created(transcript: Path) -> int:
        try:
            with transcript.open(errors="replace") as lines:
                header = next(chat_transcript.records_of(lines), {})
        except OSError:
            return 0
        return chat_transcript._integer(header.get("created_unix_ms")) or 0

    return sorted(found, key=lambda transcript: (created(transcript), transcript.name))


def own_identity() -> str | None:
    match = OWN_BRANCH.match(os.environ.get(OWN_BRANCH_ENV, ""))
    return match.group(1) if match else None


def write_text(state: ChatState, out: TextIO) -> None:
    number = f"Chat {state.chat} " if state.chat is not None else "Chat "
    out.write(f"{number}{state.identity} · {state.label} · checked {when(state.checked_unix_ms)}\n")
    rows = [
        ("Opened", state.opened.text),
        ("Agent", state.agent.text),
        ("Gate", state.gate.text),
        ("Flake Gate", state.flake_gate.text),
        ("Work", state.work.text),
        ("Merge", state.merge.text),
        ("Offer", state.offer.text),
    ]
    if state.plan:
        rows.insert(rows.index(("Work", state.work.text)), ("Plan", state.plan.text))
    if state.coordinator:
        coordinator = state.coordinator
        lands = "; lands its own work on canonical" if coordinator.lands_itself else ""
        rows.insert(1, ("Coordinator", f"{coordinator.parent}; gate mode {coordinator.gate_mode}, recorded {when(coordinator.gate_mode_unix_ms)}{lands}"))
        commits = "; ".join(coordinator.commits) or "none" if coordinator.commits is not None else "unavailable"
        count = coordinator.commit_count if coordinator.commit_count is not None else "unavailable"
        selection = ("all commits (oldest first)" if coordinator.commits_scope == "all" else
                     f"last {RECENT_COMMITS} first-parent commits (newest first; full history: --commits)")
        rows.append(("Branch", f"tip {coordinator.branch_tip or 'unavailable'}; commits since recorded starting commit: {count}; {selection}: {commits}"))
        if coordinator.report:
            report = coordinator.report
            acceptance = {True: "accepted by its own make check", False: "not accepted by its own make check", None: "acceptance not recorded"}[report.accepted]
            integration = {True: "integrated into its coordinator's branch", False: "not integrated into its coordinator's branch", None: "integration unknown: coordinator branch or commit unavailable"}[report.integrated]
            if report.mode == "findings_only":
                revision = f"; reviewed revision {report.reviewed_revision}" if report.reviewed_revision else ""
                rows.insert(2, ("Report", f"review completed {at(report.reported_unix_ms, state.checked_unix_ms)}{revision}; nothing is offered for merging"))
            else:
                rows.insert(2, ("Report", f"{report.commit}, reported {at(report.reported_unix_ms, state.checked_unix_ms)}; {acceptance}; {integration}"))
        else:
            rows.insert(2, ("Report", "no report recorded"))
    if state.questions:
        rows += [("Question", question.text) for question in state.questions]
    else:
        rows.append(("Questions", "none open"))
    for name, text in rows:
        separator = " " if len(name) + 1 >= 12 else ""
        out.write(f"  {name + ':':<12}{separator}{text}\n")


def report(logs: Path, wanted: list[str], parent: str | None, as_json: bool, out: TextIO, err: TextIO,
           *, all_commits: bool = False) -> int:
    now = int(time.time() * 1000)
    transcripts: list[Path] = []
    status = 0
    for name in wanted:
        try:
            transcripts.append(chat_transcript.resolve(logs, name))
        except LookupError as error:
            identity = name.strip().removeprefix("chat:").lower()
            print(missing_chat(logs, identity) if IDENTITY.match(identity) else error, file=err)
            status = 1
    if parent is not None:
        children = prepared_by(logs, parent)
        if not children and not any(logs.glob(f"*{SPAWNED_BY_SUFFIX}")):
            print(
                "This Mutator does not yet show chats which chat prepared which: no chat's marker is "
                "visible here. Name the chats instead, with the identities your Prepare-chat outcomes gave.",
                file=err,
            )
            status = status or 1
        elif not children:
            print(
                f"No chat visible here was prepared by chat {parent}. A chat appears here as soon as it is "
                "prepared, so it has prepared none that still exists.",
                file=err,
            )
            status = status or 1
        transcripts += [child for child in children if child not in transcripts]
    cache: dict[str, Conversation | None] = {}
    states = [chat_state(logs, transcript, now, cache=cache, all_commits=all_commits) for transcript in transcripts]
    if as_json:
        json.dump([asdict(state) for state in states], out, indent=2)
        out.write("\n")
    else:
        for index, state in enumerate(states):
            if index:
                out.write("\n")
            write_text(state, out)
    return status
