"""What a Mutator chat's range is offered, and what the standing binaries are
built from, as the Mutator itself answers both.

    range_offer.py --root ROOT offer [--format human|json] [--extend-stdin]
    range_offer.py --root ROOT closure [--revision REV] [--since REV]
                   [--below PATH]... [--root-only]

Neither rule is written here. `offer` asks the chat's own build broker,
through the trusted client the Mutator gives every chat
(`SEEDDESK_MUTATOR_BUILD_CLIENT`), which answers from the same workspace
inspection the chat window's Try and Merge controls come from: the chat-range
rule, the stable-boundary walk and the preview path rule. `closure` runs that
client's own stable-boundary walk over committed revisions of ROOT. This
script finds the client, says plainly when there is none or it is older than
these questions, and adds the offer to `make gate-info`'s JSON object as its
`offer` member (`--extend-stdin`).

Asking changes nothing: the broker builds, gates and records nothing for it,
and answers while a gate runs.
"""

from __future__ import annotations

import argparse
import json
import os
from pathlib import Path
import subprocess
import sys


CLIENT_ENVIRONMENT = "SEEDDESK_MUTATOR_BUILD_CLIENT"
OFFER_ARGUMENT = "--seeddesk-mutator-offer-client"
CLOSURE_ARGUMENT = "--seeddesk-mutator-standing-closure"
# What a Mutator from before these modes answers an argument it does not know.
UNKNOWN_ARGUMENTS = "unknown SeedDesk Mutator arguments"
# The broker inspects the worktree and, the first time for a commit pair,
# walks what the standing binaries are built from: seconds, not minutes.
ANSWER_SECONDS = 180
# The readiness object make gate-info hands on is a few kilobytes.
MAX_ASSESSMENT_BYTES = 1024 * 1024

NO_CHAT = (
    "None here: only a Mutator chat's range is offered Try this version or a merge, "
    "and this checkout is not a chat's worktree."
)
OLDER_MUTATOR = (
    "The running Mutator is older than this question, so it cannot answer it yet. "
    "It answers once SeedDesk restarts on a version that has it."
)


def trusted_client() -> str | None:
    client = os.environ.get(CLIENT_ENVIRONMENT, "")
    if not os.path.isabs(client) or not os.access(client, os.X_OK):
        return None
    return client


def ask(client: str, arguments: list[str], root: Path) -> tuple[int, str, str]:
    try:
        answered = subprocess.run(
            [client, *arguments],
            cwd=root,
            stdin=subprocess.DEVNULL,
            capture_output=True,
            text=True,
            errors="replace",
            timeout=ANSWER_SECONDS,
            check=False,
        )
    except subprocess.TimeoutExpired:
        return 1, "", f"it did not answer within {ANSWER_SECONDS} seconds"
    except OSError as error:
        return 1, "", f"it could not be started: {error}"
    return answered.returncode, answered.stdout, answered.stderr


def unanswered(status: int, stderr: str) -> str:
    if UNKNOWN_ARGUMENTS in stderr:
        return OLDER_MUTATOR
    detail = stderr.strip().splitlines()[-1] if stderr.strip() else f"exit status {status}"
    return f"This chat's Mutator could not answer: {detail}"


def offer_document(root: Path) -> dict[str, object]:
    client = trusted_client()
    if client is None:
        return {"available": False, "reason": NO_CHAT}
    status, stdout, stderr = ask(client, [OFFER_ARGUMENT, "--json"], root)
    if status == 0:
        try:
            document = json.loads(stdout)
        except ValueError:
            document = None
        if isinstance(document, dict):
            return document
        return {"available": False, "reason": "This chat's Mutator answered with something but a JSON object."}
    return {"available": False, "reason": unanswered(status, stderr)}


def offer_human(root: Path) -> int:
    client = trusted_client()
    if client is None:
        print(f"Offer\n{NO_CHAT}")
        return 0
    status, stdout, stderr = ask(client, [OFFER_ARGUMENT], root)
    if status == 0:
        sys.stdout.write(stdout)
    else:
        print(f"Offer\n{unanswered(status, stderr)}")
    return 0


def offer_json(root: Path, *, extend_stdin: bool) -> int:
    document = offer_document(root)
    if not extend_stdin:
        print(json.dumps(document, ensure_ascii=False, sort_keys=True, separators=(",", ":")))
        return 0
    # One object for make gate-info: what came before, every member
    # unchanged, with the offer as one more member. Anything else is handed
    # on untouched for the next stage to report.
    data = sys.stdin.buffer.read(MAX_ASSESSMENT_BYTES + 1)
    assessment = None
    if len(data) <= MAX_ASSESSMENT_BYTES:
        try:
            assessment = json.loads(data.decode("utf-8"))
        except (UnicodeDecodeError, ValueError):
            assessment = None
    if not isinstance(assessment, dict) or "offer" in assessment:
        sys.stdout.buffer.write(data)
        return 0
    assessment["offer"] = document
    print(json.dumps(assessment, ensure_ascii=False, sort_keys=True, separators=(",", ":")))
    return 0


def closure(root: Path, arguments: argparse.Namespace) -> int:
    client = trusted_client()
    if client is None:
        print(
            "make standing-closure runs the running Mutator's own walk through the trusted "
            "client a Mutator chat is given, and this checkout has none.",
            file=sys.stderr,
        )
        return 2
    question = [CLOSURE_ARGUMENT]
    if arguments.root_only:
        question.append("--root-only")
    if arguments.since:
        question += ["--since", arguments.since]
    for prefix in arguments.below:
        question += ["--below", prefix]
    if arguments.revision:
        question.append(arguments.revision)
    status, stdout, stderr = ask(client, question, root)
    sys.stdout.write(stdout)
    if status == 0:
        sys.stderr.write(stderr)
        return 0
    if UNKNOWN_ARGUMENTS in stderr:
        print(OLDER_MUTATOR, file=sys.stderr)
    else:
        sys.stderr.write(stderr)
    return 1


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__.split("\n\n", 1)[0])
    parser.add_argument("--root", type=Path, required=True)
    commands = parser.add_subparsers(dest="command", required=True)
    offer = commands.add_parser("offer", help="what this chat's range is offered once accepted")
    offer.add_argument("--format", choices=("human", "json"), default="human")
    offer.add_argument("--extend-stdin", action="store_true")
    standing = commands.add_parser("closure", help="what the standing binaries are built from")
    standing.add_argument("--revision")
    standing.add_argument("--since")
    standing.add_argument("--below", action="append", default=[])
    standing.add_argument("--root-only", action="store_true")
    arguments = parser.parse_args()
    root = arguments.root.resolve()
    if arguments.command == "closure":
        return closure(root, arguments)
    if arguments.extend_stdin and arguments.format != "json":
        parser.error("--extend-stdin extends a JSON object; use it with --format json")
    if arguments.format == "json":
        return offer_json(root, extend_stdin=arguments.extend_stdin)
    return offer_human(root)


if __name__ == "__main__":
    sys.exit(main())
