#!/usr/bin/env python3

from __future__ import annotations

import contextlib
import io
import json
import os
from pathlib import Path
import sys
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, os.fspath(ROOT / "scripts"))

import atomic_file  # noqa: E402
import flake_claims  # noqa: E402

MINE = "a" * 32
EARLIER = "b" * 32
ARCHIVED = "c" * 32
PROGRESS = "seeddesk:progress-v1:claude:claude-opus-5-5:msg_1#1"


def answer(item: str, at: int, *pieces: str) -> list[dict]:
    """One answer message as the Mutator records it: deltas, time on the first."""
    records = [{"kind": "delta", "item": item, "text": pieces[0], "at_unix_ms": at}]
    records += [{"kind": "delta", "item": item, "text": piece} for piece in pieces[1:]]
    return records


def progress(at: int, *snapshots: str) -> list[dict]:
    """One progress line: each notice record carries the whole text so far."""
    records = [{"kind": "notice", "item": PROGRESS, "text": snapshots[0], "at_unix_ms": at}]
    records += [{"kind": "notice", "item": PROGRESS, "text": text} for text in snapshots[1:]]
    return records


def whole(item: str, at: int, text: str) -> list[dict]:
    return [{"kind": "final", "item": item, "text": text, "at_unix_ms": at}]


def declared_on_the_tool(at: int, name: str) -> list[dict]:
    """A declaration the chat host recorded for the declare_flaky_test tool."""
    return answer(f"seeddesk-flake-claim:{'d' * 32}", at, f"I hit a flaky test: {name}")


# What Claude's reasoning summary made of a declaration the agent meant as
# answer text, in the words a chat's transcript held.
PARAPHRASE = "I hit a flaky test (vm-sshfs), and my earlier declaration about it didn't make it into the transcript."


class FlakeClaimsTest(unittest.TestCase):
    def setUp(self) -> None:
        self.directory = tempfile.TemporaryDirectory()
        self.logs = Path(self.directory.name)

    def tearDown(self) -> None:
        self.directory.cleanup()

    def write(self, chat: str, records: list[dict]) -> None:
        with atomic_file.replacing(self.logs / f"{chat}.jsonl") as transcript:
            transcript.write(json.dumps({"kind": "created", "uuid": chat}) + "\n")
            for record in records:
                transcript.write(json.dumps(record) + "\n")

    def run_survey(self, name: str, chat: str | None = MINE) -> tuple[int, str, str]:
        out, err = io.StringIO(), io.StringIO()
        argv = [name, "--logs", os.fspath(self.logs)]
        if chat is not None:
            argv += ["--chat", chat]
        with contextlib.redirect_stdout(out), contextlib.redirect_stderr(err):
            status = flake_claims.main(argv, deadline=0, identity=lambda: None)
        return status, out.getvalue(), err.getvalue()

    def test_a_claim_only_in_thinking_is_refused_and_named(self) -> None:
        # The failure this survey exists for: the chat "declared" in its
        # thinking, which reaches the transcript only as a progress line.
        for line in ("I hit a flaky test: vm-sshfs", PARAPHRASE):
            with self.subTest(line=line):
                self.write(MINE, progress(1_000, "I hit a flaky", line))
                status, out, err = self.run_survey("vm-sshfs")
                self.assertEqual(status, flake_claims.NOT_DECLARED)
                self.assertEqual(out, "", "nothing is surveyed before this chat declares")
                self.assertIn("Your reasoning names this test", err)
                self.assertIn("paraphrased progress line", err)
                self.assertIn("`declare_flaky_test` tool", err)
                self.assertIn("answer text", err)
                self.assertIn("    I hit a flaky test: vm-sshfs\n", err)

    def test_no_declaration_at_all_is_refused(self) -> None:
        self.write(MINE, answer("m1", 1_000, "Nobody has declared it, so the repair is mine."))
        status, _, err = self.run_survey("vm-sshfs")
        self.assertEqual(status, flake_claims.NOT_DECLARED)
        self.assertNotIn("Your reasoning", err)
        self.assertIn("`declare_flaky_test` tool", err)
        self.assertIn("I hit a flaky test: vm-sshfs", err)

    def test_a_declaration_recorded_by_the_tool_counts_with_its_time(self) -> None:
        # The words the agent meant went into its reasoning, and the tool
        # recorded the exact line beside them.
        self.write(MINE, progress(4_000, PARAPHRASE) + declared_on_the_tool(5_000, "vm-sshfs"))
        status, out, _ = self.run_survey("vm-sshfs")
        self.assertEqual(status, 0)
        self.assertIn(f"* {flake_claims.when(5_000)} {MINE} (this chat) vm-sshfs", out)
        self.assertIn("is this chat's: the repair is yours", out)

    def test_an_answer_that_arrived_whole_is_read_too(self) -> None:
        # A final record carries a whole answer, whether nothing streamed
        # before it or it replaced what did.
        self.write(EARLIER, whole("e1#complete1", 1_000, "Diagnosed.\n\nI hit a flaky test: vm-sshfs\n"))
        self.write(
            MINE,
            answer("m1", 5_000, "I hit a flaky test: vm-ssh")
            + [{"kind": "final", "item": "m1", "text": "I hit a flaky test: vm-sshfs\n"}],
        )
        status, out, _ = self.run_survey("vm-sshfs")
        self.assertEqual(status, 0)
        self.assertIn(f"* {flake_claims.when(5_000)} {MINE} (this chat) vm-sshfs", out)
        self.assertNotIn("vm-ssh\n", out)
        self.assertIn(f"Chat {EARLIER} declared vm-sshfs first", out)

    def test_a_missing_own_transcript_is_refused(self) -> None:
        status, _, err = self.run_survey("vm-sshfs")
        self.assertEqual(status, flake_claims.NOT_DECLARED)
        self.assertIn("has not declared", err)

    def test_the_own_declaration_makes_this_chat_the_owner(self) -> None:
        # Split across deltas the way a streamed answer is recorded.
        self.write(MINE, answer("m1", 5_000, "Diagnosed.\n\nI hit a flaky", " test: `vm-sshfs`\n\nRepairing."))
        status, out, _ = self.run_survey("vm-sshfs")
        self.assertEqual(status, 0)
        self.assertIn(f"{MINE} (this chat) vm-sshfs", out)
        self.assertIn("is this chat's: the repair is yours", out)

    def test_an_earlier_declaration_elsewhere_owns_the_repair(self) -> None:
        self.write(EARLIER, answer("e1", 1_000, "I hit a flaky test: vm-sshfs\n"))
        self.write(MINE, answer("m1", 5_000, "I hit a flaky test: vm-sshfs\n"))
        status, out, _ = self.run_survey("vm-sshfs")
        self.assertEqual(status, 0)
        self.assertIn(f"Chat {EARLIER} declared vm-sshfs first", out)
        self.assertIn(f"(chat:{EARLIER})", out)
        self.assertLess(out.index(EARLIER), out.index(f"{MINE} (this chat)"))

    def test_archived_chats_and_thinking_elsewhere_hold_no_claims(self) -> None:
        self.write(ARCHIVED, answer("x1", 100, "I hit a flaky test: vm-sshfs\n"))
        (self.logs / f"{ARCHIVED}.archived").touch()
        self.write(EARLIER, progress(200, "I hit a flaky test: vm-sshfs"))
        self.write(MINE, answer("m1", 5_000, "I hit a flaky test: vm-sshfs\n"))
        status, out, _ = self.run_survey("vm-sshfs")
        self.assertEqual(status, 0)
        self.assertNotIn(ARCHIVED, out)
        declarations = out[: out.index("A line marked *")]
        self.assertNotIn(EARLIER, declarations)
        self.assertIn("the repair is yours", out)

    def test_reasoning_elsewhere_is_listed_after_the_verdict_and_owns_nothing(self) -> None:
        # Another chat met the flake first but only its reasoning names it:
        # the survey says so, and the repair stays with the declaration.
        self.write(EARLIER, progress(200, PARAPHRASE))
        self.write(ARCHIVED, progress(100, PARAPHRASE))
        (self.logs / f"{ARCHIVED}.archived").touch()
        later = "c" * 31 + "d"
        self.write(later, declared_on_the_tool(6_000, "vm-sshfs") + progress(5_500, PARAPHRASE))
        self.write(MINE, progress(4_000, PARAPHRASE) + declared_on_the_tool(5_000, "vm-sshfs"))
        status, out, _ = self.run_survey("vm-sshfs")
        self.assertEqual(status, 0)
        verdict = out.index("the repair is yours")
        listed = out[verdict:]
        self.assertIn("only in their reasoning", listed)
        self.assertIn("changes nothing about who owns the repair", listed)
        self.assertIn(f"  {flake_claims.when(200)} {EARLIER}", listed)
        self.assertNotIn(ARCHIVED, out)
        self.assertNotIn(later, listed, "a chat that declared is not listed for its reasoning")
        self.assertNotIn(f"{flake_claims.when(4_000)} {MINE}", listed)

    def test_reasoning_that_names_another_test_is_not_listed(self) -> None:
        self.write(EARLIER, progress(200, "I hit a flaky test (vm-sshfs-large), unrelated."))
        self.write(MINE, declared_on_the_tool(5_000, "vm-sshfs-small"))
        status, out, _ = self.run_survey("vm-sshfs-small")
        self.assertEqual(status, 0)
        self.assertNotIn("only in their reasoning", out)

    def test_a_declaration_inside_a_line_is_not_a_claim(self) -> None:
        self.write(MINE, answer("m1", 5_000, "I will write I hit a flaky test: vm-sshfs soon.\n"))
        status, _, _ = self.run_survey("vm-sshfs")
        self.assertEqual(status, flake_claims.NOT_DECLARED)

    def test_other_names_are_listed_but_unmarked(self) -> None:
        self.write(EARLIER, answer("e1", 1_000, "I hit a flaky test: sshfs large copy\n"))
        self.write(MINE, answer("m1", 5_000, "I hit a flaky test: vm-sshfs\n"))
        _, out, _ = self.run_survey("vm-sshfs")
        self.assertIn(f"  {flake_claims.when(1_000)} {EARLIER} sshfs large copy", out)
        self.assertIn(f"* {flake_claims.when(5_000)} {MINE} (this chat) vm-sshfs", out)

    def test_outside_a_chat_the_survey_only_names_the_earliest(self) -> None:
        self.write(EARLIER, answer("e1", 1_000, "I hit a flaky test: vm-sshfs\n"))
        status, out, _ = self.run_survey("vm-sshfs", chat=None)
        self.assertEqual(status, 0)
        self.assertIn(f"Chat {EARLIER} declared vm-sshfs first", out)

    def test_the_own_identity_comes_from_the_branch_name(self) -> None:
        self.assertIsNotNone(flake_claims.BRANCH.match(f"mutator/{MINE}/chat-9"))
        self.assertIsNone(flake_claims.BRANCH.match("main"))
