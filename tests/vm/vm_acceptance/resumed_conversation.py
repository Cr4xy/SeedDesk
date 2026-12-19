from __future__ import annotations

import json
import re

from .application_operations import new_journal_lines


def resumed_turn_completed(original, before, after):
    header = json.loads(original.transcript.splitlines()[0])
    if (type(header) is not dict or header.get("kind") != "created"
            or header.get("uuid") != original.identity
            or type(header.get("chat")) is not int or header["chat"] <= 0):
        raise RuntimeError("the original transcript has no exact durable chat number")
    suffix = new_journal_lines(before, after)
    sessions = re.findall(
        r"^mutator_chat_resumed chat=" + re.escape(original.identity)
        + " backend=" + re.escape(original.backend) + " model=" + re.escape(original.model)
        + r" session=(\S+)", suffix, re.MULTILINE)
    if sessions and sessions != [original.provider_session_id]:
        raise RuntimeError("the new host resumed a different or repeated provider session")
    selected = " chat=" + str(header["chat"]) + " backend=" + re.escape(original.backend)
    if re.search(r"^mutator_turn_failed" + selected + r"(?: |$)", suffix, re.MULTILINE):
        raise RuntimeError("the resumed provider recorded a failed turn")
    turns = re.findall(r"^mutator_turn_completed turn=(\d+)" + selected + r"(?: |$)",
                       suffix, re.MULTILINE)
    # The newly admitted host restores the transcript, but its completed-turn
    # counter starts at zero. The one new input must finish exactly turn one.
    if turns and turns != ["1"]:
        raise RuntimeError("the resumed provider completed a different or repeated turn")
    return bool(sessions) and turns == ["1"]


def resumed_conversation_complete(original, provider, state, *, turn_completed):
    """
    Checks that the resumed durable session answered only the new prompt: missing input or partial
    append is pending, while changed session, rewritten prefix, duplicate input, or durable failure
    is a sticky refusal.
    Caller brackets this private read with the exact new guardian, host, and provider births.
    """
    session = state.get("session")
    if (type(session) is not dict or set(session) != {"schema", "backend", "id"}
            or type(session.get("schema")) is not int
            or session["schema"] != original.provider_session_schema
            or type(session.get("backend")) is not str or session["backend"] != original.backend
            or type(session.get("id")) is not str or session["id"] != original.provider_session_id
            or type(state.get("provider_birth")) is not int
            or state.get("provider_birth") != provider.start_ticks
            or provider == original.tree.provider):
        raise RuntimeError("the resumed provider differs from the retained conversation session")
    transcript = state.get("transcript")
    if not isinstance(transcript, str) or not transcript.startswith(original.transcript):
        raise RuntimeError("the resumed conversation rewrote its original transcript")
    inputs = state.get("inputs")
    if inputs not in (None, "", "Continue\n"):
        raise RuntimeError("the resumed provider received replayed or different input")
    appended = transcript[len(original.transcript):]
    if appended and not appended.endswith("\n"):
        return False
    records = [json.loads(line) for line in appended.splitlines()]
    if any(not isinstance(record, dict) for record in records):
        raise RuntimeError("the resumed conversation appended malformed transcript evidence")
    if any(record.get("kind") == "failure" for record in records):
        raise RuntimeError("the resumed conversation recorded a failed outcome")
    users = [(index, record) for index, record in enumerate(records) if record.get("kind") == "user"]
    if len(users) > 1 or users and users[0][1].get("text") != "Continue":
        raise RuntimeError("the resumed conversation recorded a duplicate or different prompt")
    if not users:
        return False
    answers = {}
    for record in records[users[0][0] + 1:]:
        kind = record.get("kind")
        if kind not in {"delta", "final"}:
            continue
        item, text = record.get("item"), record.get("text")
        if type(item) is not str or not item or type(text) is not str:
            raise RuntimeError("the resumed answer has no exact transcript item and text")
        answers[item] = answers.get(item, "") + text if kind == "delta" else text
    # The production reducer omits a Final when the deltas already contain its
    # identical text. Require the fake provider's entire answer and its real
    # turn completion, rather than either a Final record or an arbitrary chunk.
    expected = {"codex": "Hello from Codex. You sent Continue.",
                "claude": "Hello from Claude. You sent Continue."}[original.backend]
    return (turn_completed is True and inputs == "Continue\n"
            and expected in answers.values())
