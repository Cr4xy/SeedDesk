#!/usr/bin/env python3
"""
Finds earliest "I hit a flaky test: <testname>" answer claim across working <identity>.jsonl logs
under SEEDDESK_MUTATOR_CHAT_LOGS (skipping .archived); Mutator chats must declare first.
Replays delta/final records via chat_transcript.py using first-record at_unix_ms; notice progress
paraphrases (e.g. pre-tool reasoning) never count and are only reported separately.
"""

from __future__ import annotations

import argparse
from dataclasses import dataclass, field
import datetime
import os
from pathlib import Path
import re
import subprocess
import sys
import time

import chat_transcript

CLAIM = re.compile(r"^I hit a flaky test: (.+)$", re.M)
IDENTITY = chat_transcript.IDENTITY
BRANCH = re.compile(r"^mutator/([0-9a-f]{32})/")
DECLARE_TOOL = "declare_flaky_test"

# The Mutator writes answer text as it streams, but a tool call can start a
# moment before the last delta reaches the durable transcript. Waiting for a
# declaration this chat just wrote is a wait the design means to be waited out.
OWN_CLAIM_DEADLINE_SECONDS = 20.0
OWN_CLAIM_POLL_SECONDS = 0.5

# A declaration refused for being absent exits with this status, apart from
# the ordinary failure of a survey that could not read its transcripts.
NOT_DECLARED = 3


@dataclass(frozen=True)
class Claim:
    at_unix_ms: int
    chat: str
    name: str


@dataclass
class Transcript:

    answers: list[tuple[int, str]] = field(default_factory=list)
    progress: list[tuple[int, str]] = field(default_factory=list)


def normalized(name: str) -> str:
    return " ".join(name.strip().strip("`*").strip().split())


def read_transcript(path: Path) -> Transcript:
    """
    Reads (at_unix_ms, text) answers and progress lines via chat_transcript.read.
    Answers append deltas or take replacing final records; progress lines take the last notice text.
    """
    messages = chat_transcript.read(path).messages
    return Transcript(
        answers=[
            (message.at_unix_ms or 0, message.text)
            for message in messages
            if message.speaker == chat_transcript.AGENT
        ],
        progress=[(message.at_unix_ms or 0, message.text) for message in messages if message.is_progress],
    )


chat_of = chat_transcript.chat_of


def claims_from(chat: str, transcript: Transcript) -> list[Claim]:
    return [
        Claim(at, chat, normalized(match.group(1)))
        for at, text in transcript.answers
        for match in CLAIM.finditer(text)
    ]


def claims_in(path: Path) -> list[Claim]:
    if not path.exists():
        return []
    return claims_from(chat_of(path), read_transcript(path))


def mentions(transcript: Transcript, name: str) -> list[int]:
    return sorted(at for at, text in transcript.progress if name in " ".join(text.split()))


def working_transcripts(logs: Path) -> list[Path]:
    return sorted(
        path
        for path in logs.glob("*.jsonl")
        if IDENTITY.match(chat_of(path))
        and not path.with_suffix(".archived").exists()
    )


def read_working(logs: Path) -> dict[str, Transcript]:
    return {chat_of(path): read_transcript(path) for path in working_transcripts(logs)}


def declarations(transcripts: dict[str, Transcript]) -> list[Claim]:
    found = [claim for chat, transcript in transcripts.items() for claim in claims_from(chat, transcript)]
    return sorted(found, key=lambda claim: (claim.at_unix_ms, claim.chat))


def survey(logs: Path) -> list[Claim]:
    return declarations(read_working(logs))


def reasoning_only(transcripts: dict[str, Transcript], name: str, declared: set[str]) -> list[Claim]:
    found = [
        Claim(times[0], chat, name)
        for chat, transcript in transcripts.items()
        if chat not in declared and (times := mentions(transcript, name))
    ]
    return sorted(found, key=lambda claim: (claim.at_unix_ms, claim.chat))


def own_identity() -> str | None:
    """This chat's identity, from its branch ``mutator/<identity>/chat-N``."""
    try:
        branch = subprocess.run(
            ["git", "rev-parse", "--abbrev-ref", "HEAD"],
            capture_output=True,
            text=True,
            check=False,
        ).stdout.strip()
    except OSError:
        return None
    match = BRANCH.match(branch)
    return match.group(1) if match else None


def when(at_unix_ms: int) -> str:
    if not at_unix_ms:
        return "(no time)"
    return datetime.datetime.fromtimestamp(at_unix_ms / 1000).strftime("%F %T")


def not_declared(name: str, own: Path) -> str:
    thought = own.exists() and bool(mentions(read_transcript(own), normalized(name)))
    where = (
        "Your reasoning names this test, but reasoning reaches the transcript only as a "
        "paraphrased progress line, which no survey counts: a line you meant to write as "
        "answer text right before a tool call often ends up there.\n"
        if thought
        else ""
    )
    return (
        f"This chat has not declared this flake. {where}"
        f"Declare it with your `{DECLARE_TOOL}` tool, which records the exact line in this "
        "chat's transcript as answer text, dated, and then run this survey again. Without "
        "that tool, write this line on its own in your answer text — the words the person "
        "reads, not your thinking:\n\n"
        f"    I hit a flaky test: {normalized(name)}\n"
    )


def main(
    argv: list[str] | None = None,
    *,
    deadline: float = OWN_CLAIM_DEADLINE_SECONDS,
    identity=own_identity,
) -> int:
    parser = argparse.ArgumentParser(
        description="Say who declared a flaky test first, after checking this chat declared it."
    )
    parser.add_argument("name", help="the test name exactly as this chat declared it")
    parser.add_argument(
        "--logs",
        type=Path,
        default=os.environ.get("SEEDDESK_MUTATOR_CHAT_LOGS"),
        help="the transcript directory (default: $SEEDDESK_MUTATOR_CHAT_LOGS)",
    )
    parser.add_argument(
        "--chat",
        help="this chat's 32-character identity (default: read from the branch name)",
    )
    args = parser.parse_args(argv)
    if args.logs is None or not Path(args.logs).is_dir():
        print("No transcript directory: set SEEDDESK_MUTATOR_CHAT_LOGS or pass --logs.", file=sys.stderr)
        return 1
    logs = Path(args.logs)
    name = normalized(args.name)
    if not name:
        print("Name the flaky test.", file=sys.stderr)
        return 1
    chat = args.chat or identity()
    if chat is not None and not IDENTITY.match(chat):
        print(f"Not a chat identity: {chat}", file=sys.stderr)
        return 1

    if chat is not None:
        own = logs / f"{chat}.jsonl"
        give_up = time.monotonic() + deadline
        while not any(claim.name == name for claim in claims_in(own)):
            if time.monotonic() >= give_up:
                print(not_declared(name, own), file=sys.stderr)
                return NOT_DECLARED
            # sleep: exempt the Mutator writes the transcript from outside this sandbox and announces nothing, so it is read again after a moment
            time.sleep(OWN_CLAIM_POLL_SECONDS)

    transcripts = read_working(logs)
    claims = declarations(transcripts)
    print("Every declaration in a working chat, earliest first:")
    for claim in claims:
        marker = "*" if claim.name == name else " "
        mine = " (this chat)" if claim.chat == chat else ""
        print(f"{marker} {when(claim.at_unix_ms)} {claim.chat}{mine} {claim.name}")
    print("A line marked * names this test exactly; read the others for the same failure under another name.\n")

    first = next((claim for claim in claims if claim.name == name), None)
    if first is None:
        print(f"Nobody has declared {name}. Declare it before running this survey.")
        return NOT_DECLARED
    if first.chat == chat:
        print(f"The earliest declaration of {name} is this chat's: the repair is yours.")
    else:
        print(
            f"Chat {first.chat} declared {name} first, at {when(first.at_unix_ms)}: "
            f"the repair is theirs. Link it as [label](chat:{first.chat}) and take "
            f"its fix from its branch mutator/{first.chat}/chat-N once it is committed."
        )

    declared = {claim.chat for claim in claims if claim.name == name}
    if chat is not None:
        declared.add(chat)
    unclaimed = reasoning_only(transcripts, name, declared)
    if unclaimed:
        print(
            f"\nThese chats name {name} only in their reasoning. That is no declaration and "
            "changes nothing about who owns the repair, but read their transcripts "
            "(python3 scripts/chat_transcript.py <chat> --progress) and branches before you "
            "repair it:"
        )
        for mention in unclaimed:
            print(f"  {when(mention.at_unix_ms)} {mention.chat}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
