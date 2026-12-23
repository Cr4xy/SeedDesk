#!/usr/bin/env python3

from __future__ import annotations

import contextlib
import io
import json
import os
from pathlib import Path
import re
import subprocess
import sys
import unittest
from unittest.mock import patch

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, os.fspath(ROOT / "scripts"))

import atomic_file  # noqa: E402
import chat_status  # noqa: E402
import chat_transcript  # noqa: E402
import chat_worktrees  # noqa: E402
import repo_test_support as support  # noqa: E402

CHAT = "0c" * 16
PARENT = "9a" * 16
GRANDPARENT = "7b" * 16
LINKED = "5d" * 16
TOP = "3e" * 16
SIBLING = "0c0c0c0c" + "d" * 24
BASE = 1_791_000_000_000
PROGRESS = "seeddesk:progress-v1:claude:claude-opus-5-5:thinking_1"


def at(second: int) -> int:
    return BASE + second * 1_000


def when(second: int) -> str:
    return chat_status.when(at(second))


def rust(path: str) -> str:
    return (ROOT / path).read_text(encoding="utf-8")


def rust_string(source: str, name: str) -> str:
    match = re.search(rf"const {name}: &str =\s*((?:\"(?:[^\"\\]|\\.)*\"\s*)+);", source, re.S)
    assert match is not None, name
    text = "".join(re.findall(r"\"((?:[^\"\\]|\\.)*)\"", match.group(1), re.S))
    return re.sub(r"\\\n\s*", "", text).replace('\\"', '"')


class Store:
    """A repository whose common Git directory holds a chat store, a merge
    manager and the gate logs beside it, as a chat's sandbox shows them."""

    def __init__(self, root: Path) -> None:
        self.root = root
        self.repository = root / "SeedDesk"
        self.repository.mkdir()
        self.git("init", "-q", "-b", "canonical")
        atomic_file.write_text(self.repository / "README.md", "canonical\n")
        self.commit(self.repository, "canonical", 100)
        self.common = self.repository / ".git"
        self.logs = self.common / "seeddesk" / "mutator-chats"
        self.logs.mkdir(parents=True)
        self.manager = self.common / "seeddesk" / "merge-manager"
        self.manager.mkdir()

    def git(self, *arguments: str, where: Path | None = None, second: int = 100) -> str:
        stamp = f"@{at(second) // 1000} +0000"
        environment = dict(os.environ, GIT_AUTHOR_DATE=stamp, GIT_COMMITTER_DATE=stamp)
        command = [
            "git",
            "-C",
            os.fspath(where or self.repository),
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=fixture@example.invalid",
            "-c",
            "commit.gpgsign=false",
            *arguments,
        ]
        return subprocess.run(command, check=True, capture_output=True, text=True, env=environment).stdout

    def commit(self, checkout: Path, message: str, second: int) -> str:
        self.git("add", "-A", where=checkout, second=second)
        self.git("commit", "-q", "-m", message, where=checkout, second=second)
        return self.git("rev-parse", "HEAD", where=checkout).strip()

    def header(self, identity: str, number: int = 7, opened_worktree: bool = False) -> dict:
        directory = self.root / f"chat-{number}-{identity}"
        branch = f"mutator/{identity}/chat-{number}"
        if opened_worktree:
            self.git("worktree", "add", "-q", "-b", branch, os.fspath(directory / "SeedDesk"), "canonical")
        else:
            directory.mkdir(exist_ok=True)
        return {
            "kind": "created",
            "schema": 2,
            "uuid": identity,
            "chat": number,
            "agent": {"kind": "single", "model": "claude-opus55"},
            "branch": branch,
            "worktree": os.fspath(directory),
            "base_branch": "canonical",
            "base_oid": self.git("rev-parse", "canonical").strip(),
            "workspace_deferred": True,
            "worktrees_on_demand": True,
            "created_unix_ms": at(0),
        }

    def transcript(self, identity: str, records: list[dict]) -> Path:
        return support.write_jsonl(self.logs / f"{identity}.jsonl", records)

    def append(self, identity: str, *records: dict) -> None:
        with (self.logs / f"{identity}.jsonl").open("a") as transcript:
            for record in records:
                transcript.write(json.dumps(record) + "\n")

    def marker(self, identity: str, suffix: str, text: str = "") -> None:
        atomic_file.write_text(self.logs / f"{identity}{suffix}", text)

    def activity(self, identity: str, events: list[tuple[int, str, str, str | None]]) -> None:
        records = [{"kind": "created", "schema": 1, "uuid": identity, "created_unix_ms": at(0)}]
        for second, call, status, command in events:
            record = {
                "kind": "event",
                "model": "claude-opus55",
                "backend": "claude",
                "turn": 1,
                "call": call,
                "status": status,
                "summary": "Running a shell command",
                "at_unix_ms": at(second),
            }
            if command is not None:
                record["command"] = command
            records.append(record)
        support.write_jsonl(self.logs / f"{identity}.activity.jsonl", records)

    def gate(
        self,
        identity: str,
        attempt: str,
        commit: str,
        started: int,
        lines: list[str],
        written: int,
        result: str | None = None,
        operation: str = "acceptance",
        elapsed: int = 0,
        ended_by: str | None = None,
        preview: object = None,
        expected_repositories: list | None = None,
    ) -> None:
        header = {
            "attempt": attempt,
            "chat": identity,
            "commit": commit,
            "gate": "Authoritative gate" if operation == "acceptance" else "Flake Gate",
            "operation": operation,
            "preview": preview,
            "schema": 1,
            "started_unix_ms": at(started),
        }
        if expected_repositories is not None:
            header['expected_repositories'] = expected_repositories
        text = [f"SEEDDESK_GATE_LOG {json.dumps(header)}", *lines]
        if result is not None:
            footer = {"elapsed_ms": elapsed * 1000, "ended_by": ended_by, "result": result, "schema": 1}
            text.append(f"SEEDDESK_GATE_LOG_END {json.dumps(footer)}")
        path = self.logs / f"{identity}.gate-{attempt}.log"
        atomic_file.write_text(path, "\n".join(text) + "\n")
        os.utime(path, (at(written) / 1000, at(written) / 1000))

    def proposals(self, records: list[dict], archived: list[dict] = (), events: list[tuple[int, str, str]] = ()) -> None:
        support.write_json(self.manager / "state.json", {"canonical": {"branch": "canonical"}, "proposals": records}, indent=None)
        support.write_jsonl(
            self.manager / "record-archive.jsonl",
            [{"record": "proposal", "archived_unix_ms": at(1), "proposal": record} for record in archived],
        )
        support.write_jsonl(
            self.manager / "events.jsonl",
            [
                {
                    "event_id": index,
                    "timestamp_unix_ms": at(second),
                    "kind": {"event": "proposal_status_changed", "proposal_id": proposal, "status": {"status": status}},
                }
                for index, (second, proposal, status) in enumerate(events)
            ],
        )

    def state(self, identity: str, now: int) -> chat_status.ChatState:
        return chat_status.chat_state(self.logs, self.logs / f"{identity}.jsonl", now=at(now))


def user(second: int, text: str = "Do the work.", item: str | None = None) -> dict:
    return {"kind": "user", "item": item or f"host-command:{second}", "text": text, "at_unix_ms": at(second)}


def answer(second: int, text: str = "Done.") -> dict:
    return {"kind": "delta", "item": f"claude:{second}#1", "text": text, "at_unix_ms": at(second)}


def notice(second: int, item: str, text: str) -> dict:
    return {"kind": "notice", "item": item, "text": text, "at_unix_ms": at(second)}


def instruction(second: int, item: str, text: str = "Mutator resumed this conversation.") -> dict:
    return {"kind": "instruction", "item": item, "text": text, "at_unix_ms": at(second)}


def system(second: int, text: str) -> dict:
    return {"kind": "system", "text": text, "at_unix_ms": at(second)}


class StatusTest(unittest.TestCase):
    def setUp(self) -> None:
        self.store = Store(support.temp_dir(self))

    def render_text(self, state: chat_status.ChatState) -> str:
        out = io.StringIO()
        chat_status.write_text(state, out)  # atomic-write: exempt renders into an in-memory StringIO, not a file
        return out.getvalue()

    def write_worktrees(self, entries: list[dict]) -> None:
        support.write_json(self.store.logs / f"{CHAT}.worktrees", {"schema": 1, "worktrees": entries}, indent=None)

    def assert_reader_ok(self, *argv: str, branch: str | None = None) -> str:
        status, out, err = self.run_reader(*argv, branch=branch)
        self.assertEqual((status, err), (0, ""))
        return out

    def assert_reader_json(self, *argv: str, branch: str | None = None):
        return json.loads(self.assert_reader_ok(*argv, "--json", branch=branch))

    def assert_reader_error(self, *argv: str, expected: str, branch: str | None = None) -> None:
        status, _, err = self.run_reader(*argv, branch=branch)
        self.assertEqual(status, 1)
        self.assertIn(expected, err)


    def test_a_prepared_chat_reads_as_unopened_until_its_opening_goes_to_its_agent(self) -> None:
        store = self.store
        store.transcript(CHAT, [store.header(CHAT)])
        store.marker(CHAT, ".spawned-by", PARENT)

        prepared = store.state(CHAT, 60)
        self.assertEqual(prepared.prepared_by, PARENT)
        self.assertEqual((prepared.opened.state, prepared.opened.at_unix_ms), ("not_opened", at(0)))
        self.assertIn(f"prepared {when(0)} by chat {PARENT}", prepared.opened.text)
        self.assertEqual(prepared.agent.state, "not_started")
        self.assertEqual(prepared.label, "no opening yet")

        store.append(CHAT, user(3600, "# Rename the control\n\nRename it."))
        opened = store.state(CHAT, 3700)
        self.assertEqual((opened.opened.state, opened.opened.at_unix_ms), ("opened", at(3600)))
        self.assertIn(f"yes, {when(3600)}", opened.opened.text)
        self.assertEqual((opened.agent.state, opened.agent.at_unix_ms), ("working", at(3600)))
        self.assertEqual(opened.label, "Rename the control")

    def test_an_archived_chat_says_when_it_was_archived(self) -> None:
        store = self.store
        store.transcript(CHAT, [store.header(CHAT), user(10), answer(20)])
        store.marker(CHAT, ".archived")
        marker = store.logs / f"{CHAT}.archived"
        os.utime(marker, (at(500) / 1000, at(500) / 1000))
        archived = store.state(CHAT, 600)
        self.assertEqual((archived.opened.state, archived.opened.at_unix_ms), ("archived", at(500)))
        self.assertIn(f"archived {when(500)}", archived.opened.text)
        self.assertIn(f"opened {when(10)}", archived.opened.text)

    def test_a_deleted_chat_is_told_apart_from_an_unknown_identity(self) -> None:
        store = self.store
        status, out, err = self.run_reader("--status", CHAT)
        self.assertEqual((status, out), (1, ""))
        self.assertIn(f"No chat {CHAT} is visible here", err)
        store.gate(CHAT, "a1", "f" * 40, 10, [], 20, result="passed")
        self.assert_reader_error(
            "--status", CHAT, expected=f"Chat {CHAT} was deleted: its conversation is gone, while its gate logs remain."
        )


    def test_working_and_idle_follow_the_order_of_what_the_chat_recorded(self) -> None:
        store = self.store
        store.transcript(CHAT, [store.header(CHAT), user(10), answer(20, "Reading the code first.")])
        store.activity(CHAT, [])
        self.assertEqual(store.state(CHAT, 25).agent.state, "idle")

        store.activity(CHAT, [(30, "c1", "started", None), (31, "c1", "started", "make check")])
        working = store.state(CHAT, 40).agent
        self.assertEqual((working.state, working.at_unix_ms), ("working", at(31)))
        self.assertIn(f"working since {when(10)}, running `make check` since {when(30)}", working.text)

        store.activity(CHAT, [(30, "c1", "started", None), (31, "c1", "started", "make check"), (50, "c1", "completed", None)])
        store.append(CHAT, answer(60, "The gate passed."))
        idle = store.state(CHAT, 120).agent
        self.assertEqual((idle.state, idle.at_unix_ms), ("idle", at(60)))
        self.assertIn(f"idle since {when(60)}", idle.text)

        store.append(CHAT, notice(130, PROGRESS, "Thinking"))
        self.assertEqual(store.state(CHAT, 131).agent.state, "working")

    def test_a_turn_a_crash_cut_short_reads_as_working_with_the_time_of_its_last_record(self) -> None:
        store = self.store
        store.transcript(CHAT, [store.header(CHAT), user(10)])
        store.activity(CHAT, [(20, "c1", "started", "make vm-build")])
        agent = store.state(CHAT, 20 + 3 * 3600).agent
        self.assertEqual((agent.state, agent.at_unix_ms), ("working", at(20)))
        self.assertIn(f"the last thing it recorded was at {when(20)} (3 h 0 min ago)", agent.text)

    def test_a_park_lasts_until_a_wake_or_a_message_ends_it(self) -> None:
        store = self.store
        parked = "Agent parked while the gate runs. Mutator is watching its progress.\n\n**Gate:** Authoritative gate"
        store.transcript(
            CHAT,
            [
                store.header(CHAT),
                user(10),
                notice(20, "gate-wait:1", parked),
                # The agent writes its answer after the park, and the call
                # that parked it ends after the notice: neither ends the park.
                answer(21, "Parked on the gate."),
            ],
        )
        store.activity(CHAT, [(19, "p", "started", None), (22, "p", "completed", None)])
        agent = store.state(CHAT, 100).agent
        self.assertEqual((agent.state, agent.at_unix_ms), ("parked_on_gate", at(20)))
        self.assertIn(
            f"parked since {when(20)} (1 min ago): Agent parked while the gate runs. Mutator is watching its progress.",
            agent.text,
        )

        store.append(CHAT, instruction(200, "gate-wait-resume:1"))
        self.assertEqual(store.state(CHAT, 201).agent.state, "working")

        store.append(
            CHAT,
            notice(300, "landing-wait:2", "Agent parked until another chat's work has landed: 0 of 1 so far."),
            answer(301),
        )
        self.assertEqual(store.state(CHAT, 400).agent.state, "parked_until_landed")
        store.append(CHAT, user(500, "Stop waiting."))
        self.assertEqual(store.state(CHAT, 501).agent.state, "working")

        store.append(CHAT, notice(600, "restart-wait:3", "Agent parked: waiting for the next SeedDesk session."), answer(601))
        restart = store.state(CHAT, 700).agent
        self.assertEqual((restart.state, restart.at_unix_ms), ("parked_until_restart", at(600)))

        store.append(CHAT, user(800, "Go on."))
        timed = "Agent parked for 3 hours until 2026-10-31 05:00:00 +01:00: Measure the gates. It resumes on its own then."
        store.append(CHAT, notice(900, "restart-wait:4", timed), answer(901))
        parked = store.state(CHAT, 1000).agent
        self.assertEqual((parked.state, parked.at_unix_ms), ("parked_for_time", at(900)))
        self.assertIn(timed, parked.text)

        store.append(CHAT, user(1050, "Wait for Release Gate."))
        release_notice = "Agent parked until Release Gate check All tests (20261216T210000Z-all-tests-a1b2c3) finishes. Mutator is watching its progress."
        store.append(CHAT, notice(1100, "release-check-wait:5", release_notice), answer(1101))
        release_parked = store.state(CHAT, 1200).agent
        self.assertEqual((release_parked.state, release_parked.at_unix_ms), ("parked_until_release_check", at(1100)))
        self.assertIn(release_notice, release_parked.text)
        store.append(CHAT, instruction(1250, "release-check-wait-resume:5"))
        self.assertEqual(store.state(CHAT, 1251).agent.state, "working")

    def test_a_wait_a_refused_start_ended_no_longer_reads_as_parked(self) -> None:
        store = self.store
        parked = "Agent parked while its focused command runs. Mutator is watching its progress."
        ended = (
            "Parked wait ended: the focused command this agent was parked on stopped when SeedDesk restarted, "
            "and this chat could not start again because the chat's checkout moved. Nothing will run it again "
            "on its own; the agent is told once the chat starts."
        )
        store.transcript(
            CHAT,
            [
                store.header(CHAT),
                user(10),
                notice(20, "gate-wait:1", parked),
                {"kind": "notice_update", "item": "gate-wait:1", "text": "The focused command ended."},
                {"kind": "failure", "text": ended, "at_unix_ms": at(30)},
            ],
        )
        agent = store.state(CHAT, 100).agent
        self.assertEqual((agent.state, agent.at_unix_ms), ("wait_ended", at(30)))
        self.assertIn("its wait ended because the focused command this agent was parked on stopped", agent.text)
        self.assertNotIn("parked since", agent.text)
        store.append(CHAT, user(200, "Go on."))
        self.assertEqual(store.state(CHAT, 201).agent.state, "working")

    def test_a_usage_limit_holds_until_the_provider_is_tried_again(self) -> None:
        store = self.store
        store.transcript(
            CHAT,
            [
                store.header(CHAT),
                user(10),
                notice(20, f"{chat_status.USAGE_LIMIT_PREFIX}{at(20)}:1", "Error: You've hit your session limit · resets 8:10pm"),
            ],
        )
        limited = store.state(CHAT, 30).agent
        self.assertEqual((limited.state, limited.at_unix_ms), ("usage_limited", at(20)))
        self.assertIn("You've hit your session limit · resets 8:10pm", limited.text)
        store.append(CHAT, notice(40, f"{chat_status.USAGE_LIMIT_RESOLVED_PREFIX}{at(40)}:1", "This chat is trying the provider again."))
        self.assertEqual(store.state(CHAT, 41).agent.state, "working")

    def test_a_stopped_agent_reads_as_stopped_until_someone_writes_to_it(self) -> None:
        store = self.store
        store.transcript(CHAT, [store.header(CHAT), user(10), system(20, chat_status.STOPPED_BY_PERSON)])
        stopped = store.state(CHAT, 30).agent
        self.assertEqual((stopped.state, stopped.at_unix_ms), ("stopped", at(20)))
        self.assertIn("who requested the stop was not recorded", stopped.text)
        store.append(CHAT, user(40, "Go on."))
        self.assertEqual(store.state(CHAT, 41).agent.state, "working")
        store.append(
            CHAT,
            system(
                50,
                "Claude Opus 5.5 is no longer running (its process ended). The conversation is unchanged — hand a model the turn to go on.",
            ),
        )
        mixed = store.state(CHAT, 51).agent
        self.assertEqual(mixed.state, "stopped")
        self.assertIn("(its process ended)", mixed.text)

    def test_a_turn_error_reads_as_error_with_timestamp_and_clears_on_next_input(self) -> None:
        store = self.store
        header = store.header(CHAT, opened_worktree=True)
        checkout = Path(header["worktree"]) / "SeedDesk"
        atomic_file.write_text(checkout / "work.txt", "ready\n")
        head = store.commit(checkout, "Work", 5)
        store.gate(CHAT, "g1", head, 6, [], 8, result="passed", elapsed=2)
        store.transcript(
            CHAT,
            [
                header,
                user(10, "Continue."),
                answer(20, "Working on the next step."),
                system(30, "Error: INVALID_ARGUMENT (code 400)"),
            ],
        )
        errored = store.state(CHAT, 90)
        self.assertEqual((errored.agent.state, errored.agent.at_unix_ms), ("error", at(30)))
        self.assertIn("INVALID_ARGUMENT (code 400)", errored.agent.text)
        self.assertIn(when(30), errored.agent.text)
        self.assertNotIn("idle since", errored.agent.text)
        self.assertEqual(errored.offer.state, "showing")

        store.append(CHAT, instruction(100, "followup", "Try again."))
        self.assertEqual(store.state(CHAT, 105).agent.state, "working")
        store.append(CHAT, answer(110, "Recovered."))
        self.assertEqual(store.state(CHAT, 120).agent.state, "idle")


    def child_opening(self, second: int = 10, mode: str = "mandatory") -> dict:
        return user(second, f"[The coordinator chat {PARENT} started this chat and wrote its opening; "
                    f"the person did not press anything. Gate mode: {mode}. Report the finished work with report_to_coordinator.]\n\nDo the work.")

    def reported_child(self, *, accepted: bool = True) -> tuple[dict, dict, str]:
        store = self.store
        parent = store.header(PARENT, 3, opened_worktree=True)
        store.transcript(PARENT, [parent, user(10, "Coordinate.")])
        child = store.header(CHAT, opened_worktree=True)
        child["base_branch"] = parent["branch"]
        store.transcript(CHAT, [child, self.child_opening()])
        checkout = Path(child["worktree"]) / "SeedDesk"
        atomic_file.write_text(checkout / "child.txt", "child work\n")
        commit = store.commit(checkout, "Child change", 30)
        store.append(CHAT, system(40, f"Reported commit {commit[:10]} to [the coordinator that started this chat](chat:{PARENT})."))
        store.append(PARENT, instruction(50, f"child-report:{CHAT}:{at(40) - 5}",
            f"[Child chat](chat:{CHAT}) reported its work as commit {commit} on its branch {child['branch']}.\n\nSummary.\n\nVerified: tests.\n\nLeft open: nothing.\n\n"
            f"Its own make check {'accepted' if accepted else 'has not accepted'} this exact commit. Merge it with `git merge {commit}` in this chat's SeedDesk worktree."))
        return parent, child, commit

    def archive_marker(self, second: int) -> None:
        self.store.marker(CHAT, ".archived")
        os.utime(self.store.logs / f"{CHAT}.archived", (at(second) / 1000, at(second) / 1000))

    def test_read_only_child_review_is_complete_without_a_worktree_branch_or_merge(self) -> None:
        store = self.store
        parent = store.header(PARENT, 3, opened_worktree=True)
        store.transcript(PARENT, [parent, user(10, "Coordinate.")])
        child = store.header(CHAT)
        child["base_branch"] = parent["branch"]
        store.transcript(CHAT, [child, self.child_opening(), system(40,
            f"Reported a completed review to [the coordinator that started this chat](chat:{PARENT}). Nothing is offered for merging.")])
        state = store.state(CHAT, 45)
        self.assertEqual(state.work.state, "review_completed")
        self.assertEqual(state.coordinator.report.mode, "findings_only")
        revision = parent["base_oid"]
        store.append(PARENT, instruction(50, f"child-report:{CHAT}:{at(40) - 5}",
            f"[Child chat](chat:{CHAT}) completed a findings-only review.\n\nReviewed revision: {revision}.\n\nBounded source findings.\n\nVerified: static review.\n\nLeft open: runtime untested.\n\nNothing is offered for merging; this report carries no gate acceptance."))
        state = store.state(CHAT, 60)
        report = state.coordinator.report
        self.assertEqual((report.commit, report.accepted, report.integrated), (None, False, False))
        self.assertEqual(report.reviewed_revision, revision)
        self.assertEqual(report.reported_unix_ms, at(40) - 5)
        rendered = self.render_text(state)
        self.assertIn("review completed", rendered)
        self.assertIn("nothing is offered for merging", rendered)
        self.assertNotIn("reported work exists", rendered)

    def test_one_wake_with_several_reviews_completes_every_child_it_names(self) -> None:
        store = self.store
        parent = store.header(PARENT, 3, opened_worktree=True)
        store.transcript(PARENT, [parent, user(10, "Coordinate.")])
        children = {CHAT: parent["base_oid"], "c" * 32: None, "d" * 32: "e" * 40}
        reviews = []
        for number, (identity, revision) in enumerate(children.items(), 4):
            child = store.header(identity, number)
            child["base_branch"] = parent["branch"]
            store.transcript(identity, [child, self.child_opening()])
            named = f"\n\nReviewed revision: {revision}." if revision else ""
            reviews.append(f"[Child chat](chat:{identity}) completed a findings-only review.{named}"
                           "\n\nFindings.\n\nVerified: static review.\n\nLeft open: nothing.\n\n"
                           "Nothing is offered for merging; this report carries no gate acceptance.")
        store.append(PARENT, instruction(50, "children-wake", "\n\n".join(reviews)))
        for identity, revision in children.items():
            with self.subTest(child=identity):
                state = store.state(identity, 60)
                report = state.coordinator.report
                self.assertEqual((report.mode, report.reported_unix_ms), ("findings_only", at(50)))
                # A review without a revision never takes the next one's.
                self.assertEqual(report.reviewed_revision, revision)
                self.assertEqual(state.work.state, "review_completed")
                self.assertIn("nothing is offered for merging", self.render_text(state))

    def test_child_that_lands_itself_keeps_an_ordinary_merge_route(self) -> None:
        store = self.store
        parent = store.header(PARENT, 3, opened_worktree=True)
        store.transcript(PARENT, [parent, user(10, "Coordinate.")])
        # Its base is canonical's, as an ordinary chat's is.
        child = store.header(CHAT, opened_worktree=True)
        store.transcript(CHAT, [child, user(10,
            f"[The coordinator chat {PARENT} started this chat and wrote its opening; "
            "the person did not press anything. Gate mode: mandatory. Its parent chose mandatory gates. "
            f"{chat_status.LANDS_ITSELF}: it started on canonical's newest commit. "
            "Report the finished work with report_to_coordinator.]\n\nDo the work.")])
        checkout = Path(child["worktree"]) / "SeedDesk"
        atomic_file.write_text(checkout / "child.txt", "child work\n")
        store.commit(checkout, "Child change", 30)
        state = store.state(CHAT, 45)
        self.assertTrue(state.coordinator.lands_itself)
        self.assertEqual(state.coordinator.parent, PARENT)
        self.assertNotEqual(state.merge.state, "coordinator")
        self.assertNotIn("its coordinator merges", state.offer.text)
        self.assertIn("1 commit since its base", state.work.text)
        self.assertIn("lands its own work on canonical", self.render_text(state))

        store.transcript(CHAT, [child, self.child_opening()])
        state = store.state(CHAT, 50)
        self.assertFalse(state.coordinator.lands_itself)
        self.assertEqual(state.merge.state, "coordinator")

    def test_integrated_child_keeps_its_report_and_commits_after_worktree_cleanup(self) -> None:
        store = self.store
        parent, child, commit = self.reported_child()
        store.git("merge", "--no-edit", commit, where=Path(parent["worktree"]) / "SeedDesk")
        store.git("worktree", "remove", child["worktree"] + "/SeedDesk")
        self.archive_marker(60)
        store.append(CHAT, system(60, chat_status.STOPPED_BY_PERSON))
        state = store.state(CHAT, 70)
        self.assertEqual((state.coordinator.parent, state.coordinator.gate_mode), (PARENT, "mandatory"))
        self.assertEqual(state.coordinator.branch_tip, commit)
        self.assertEqual(state.coordinator.commits, [f"{commit} Child change"])
        report = state.coordinator.report
        self.assertEqual((report.commit, report.reported_unix_ms, report.accepted, report.integrated), (commit, at(40) - 5, True, True))
        self.assertNotIn("no worktree opened yet", state.work.text)
        self.assertEqual(state.agent.state, "archived")
        self.assertIn("automatic archive inferred, initiator not recorded", state.agent.text)
        self.assertNotIn("person stopped", state.agent.text)
        self.assertEqual((state.merge.state, state.offer.state), ("coordinator", "none"))
        out = self.assert_reader_ok("--status", CHAT)
        self.assertIn(f"Coordinator: {PARENT}; gate mode mandatory", out)
        self.assertIn(f"{commit}, reported", out)
        self.assertIn("integrated into its coordinator's branch", out)
        self.assertIn(f"{commit} Child change", out)

    def test_status_bounds_merged_history_and_commits_restores_the_full_list(self) -> None:
        store = self.store
        child = store.header(CHAT, opened_worktree=True)
        store.transcript(CHAT, [child, self.child_opening()])
        tree = store.git("rev-parse", f"{child['base_oid']}^{{tree}}").strip()
        head = upstream = child["base_oid"]
        first_parent = []
        every_commit = {}

        def commit(subject: str, *parents: str) -> str:
            arguments = ["commit-tree", tree, "-m", subject]
            for parent in parents:
                arguments += ["-p", parent]
            oid = store.git(*arguments).strip()
            every_commit[oid] = f"{oid} {subject}"
            return oid

        for index in range(8):
            subject = f"Child change {index}" + (" x" * 5000 if index == 7 else "")
            head = commit(subject, head)
            first_parent.append(head)
            if index in (3, 7):
                for imported in range(150):
                    upstream = commit(f"Canonical {index}/{imported}", upstream)
                head = commit(f"Merge canonical {index}", head, upstream)
                first_parent.append(head)
        store.git("update-ref", "refs/heads/canonical", upstream)
        store.git("update-ref", f"refs/heads/{child['branch']}", head)

        # Removing the checkout preserves the branch evidence the original
        # coordinator/fixture investigations needed after child cleanup.
        store.git("worktree", "remove", child["worktree"] + "/SeedDesk")
        text = self.assert_reader_ok("--status", CHAT)
        self.assertLess(len(text.encode()), 4096)
        self.assertIn(f"tip {head}; commits since recorded starting commit: 310;", text)
        self.assertIn("full history: --commits", text)
        self.assertNotIn("Canonical ", text)
        self.assertIn("Questions:  none open", text)

        for selector in ([CHAT], ["--prepared-by", PARENT]):
            with self.subTest(selector=selector):
                coordinator = self.assert_reader_json("--status", *selector)[0]["coordinator"]
                self.assertEqual(coordinator["commit_count"], 310)
                self.assertEqual(coordinator["commits_scope"], "recent_first_parent")
                self.assertEqual([line.split()[0] for line in coordinator["commits"]], first_parent[-5:][::-1])
                self.assertTrue(all(len(line) <= 162 for line in coordinator["commits"]))
                self.assertTrue(any(line.endswith("…") for line in coordinator["commits"]))

                coordinator = self.assert_reader_json("--status", *selector, "--commits")[0]["coordinator"]
                self.assertEqual(coordinator["commit_count"], 310)
                self.assertEqual(coordinator["commits_scope"], "all")
                self.assertEqual(len(coordinator["commits"]), 310)
                self.assertEqual(set(coordinator["commits"]), set(every_commit.values()))
                self.assertEqual(coordinator["commits"][-1], every_commit[head])

        full = self.assert_reader_ok("--status", CHAT, "--commits")
        self.assertIn("all commits (oldest first)", full)
        for entry in every_commit.values():
            self.assertIn(entry, full)

    def test_branch_history_distinguishes_empty_and_unavailable(self) -> None:
        store = self.store
        child = store.header(CHAT, opened_worktree=True)
        store.transcript(CHAT, [child, self.child_opening()])
        state = store.state(CHAT, 20)
        self.assertEqual((state.coordinator.commit_count, state.coordinator.commits), (0, []))

        original = chat_status.git
        def without_history(common, *arguments, **kwargs):
            if arguments[0] == "log" and "--format=%H %s" in arguments:
                return None
            return original(common, *arguments, **kwargs)

        with patch.object(chat_status, "git", side_effect=without_history):
            state = store.state(CHAT, 20)
            self.assertEqual(state.coordinator.commit_count, 0)
            self.assertIsNone(state.coordinator.commits)

        child["base_oid"] = "0" * 40
        store.transcript(CHAT, [child, self.child_opening()])
        state = store.state(CHAT, 20)
        self.assertIsNone(state.coordinator.commit_count)
        self.assertIsNone(state.coordinator.commits)
        store.git("worktree", "remove", child["worktree"] + "/SeedDesk")
        store.git("branch", "-D", child["branch"])
        text = self.assert_reader_ok("--status", CHAT, "--commits")
        self.assertIn("tip unavailable; commits since recorded starting commit: unavailable;", text)

    def test_latest_report_does_not_inherit_an_earlier_reports_acceptance_or_integration(self) -> None:
        store = self.store
        parent, child, old = self.reported_child()
        store.git("merge", "--no-edit", old, where=Path(parent["worktree"]) / "SeedDesk")
        checkout = Path(child["worktree"]) / "SeedDesk"
        atomic_file.write_text(checkout / "child.txt", "new report\n")
        new = store.commit(checkout, "Later work", 60)
        store.append(CHAT, system(70, f"Reported commit {new[:10]} to [the coordinator that started this chat](chat:{PARENT})."))
        report = store.state(CHAT, 80).coordinator.report
        self.assertEqual((report.commit, report.reported_unix_ms, report.accepted, report.integrated), (new, at(70), None, False))
        store.append(PARENT, instruction(90, f"child-report:{CHAT}:{at(70)}",
            f"[Child chat](chat:{CHAT}) reported its work as commit {new}.\nIts own make check has not accepted this exact commit."))
        self.assertIs(store.state(CHAT, 100).coordinator.report.accepted, False)
        store.gate(CHAT, "later", new, 100, [], 110, result="passed")
        self.assertIs(store.state(CHAT, 120).coordinator.report.accepted, False,
                      "a later gate does not rewrite the report's historical acceptance")

    def test_report_can_be_read_from_coordinator_when_child_note_or_branch_is_unavailable(self) -> None:
        store = self.store
        parent, child, commit = self.reported_child(accepted=False)
        store.transcript(CHAT, [child, self.child_opening(mode="no_gates")])
        store.git("worktree", "remove", child["worktree"] + "/SeedDesk")
        store.git("branch", "-D", child["branch"])
        report = store.state(CHAT, 70).coordinator.report
        self.assertEqual((report.commit, report.reported_unix_ms, report.accepted, report.integrated), (commit, at(40) - 5, False, False))
        store.git("worktree", "remove", parent["worktree"] + "/SeedDesk")
        store.git("branch", "-D", parent["branch"])
        self.assertIsNone(store.state(CHAT, 80).coordinator.report.integrated)

    def test_archive_and_stop_notes_identify_the_actual_actor(self) -> None:
        store = self.store
        store.transcript(CHAT, [store.header(CHAT), self.child_opening(), system(20, chat_status.STOPPED_BY_PERSON)])
        self.assertNotIn("person stopped", store.state(CHAT, 21).agent.text)
        store.append(CHAT, system(22, chat_status.COORDINATOR_STOP))
        self.assertIn("its coordinator requested it", store.state(CHAT, 23).agent.text)
        self.archive_marker(30)
        for text, reason in chat_status.ARCHIVE_REASONS.items():
            with self.subTest(reason=reason):
                store.append(CHAT, system(31, text))
                state = store.state(CHAT, 40)
                self.assertEqual(state.coordinator.archive.state, reason)
                self.assertIn(text, state.agent.text)
        # An old archive reason does not describe a later archive for which
        # no provenance was recorded.
        self.archive_marker(50)
        self.assertEqual(store.state(CHAT, 60).coordinator.archive.state, "unknown")

    def test_children_of_lists_coordinator_children_without_prepare_markers(self) -> None:
        store = self.store
        store.transcript(PARENT, [store.header(PARENT, 3)])
        store.transcript(CHAT, [store.header(CHAT), self.child_opening(mode="child_decides")])
        store.transcript(SIBLING, [{**store.header(SIBLING, 9), "created_unix_ms": at(5)}, user(20)])
        store.marker(SIBLING, ".spawned-by", PARENT)
        # A marker as well as an opening does not list the same child twice.
        store.marker(CHAT, ".spawned-by", PARENT)
        for option in ("--prepared-by", "--children-of"):
            states = self.assert_reader_json("--status", option, PARENT)
            self.assertEqual([state["identity"] for state in states], [CHAT, SIBLING])
            self.assertEqual(states[0]["coordinator"]["gate_mode"], "child_decides")
        (store.logs / f"{CHAT}.spawned-by").unlink()
        self.assertIn(store.logs / f"{CHAT}.jsonl", chat_status.prepared_by(store.logs, PARENT))
        store.append(CHAT, instruction(30, "mode", "Message from parent.\n\nYour coordinator changed this chat's gate mode to mandatory. It requires acceptance."))
        self.assertEqual(store.state(CHAT, 40).coordinator.gate_mode, "mandatory")
        # A quoted opening in an answer or a later user message is not origin.
        store.append(SIBLING, answer(40, self.child_opening()["text"]), self.child_opening(50))
        self.assertIsNone(store.state(SIBLING, 60).coordinator)

    def test_each_gate_reads_as_none_preparing_waiting_running_or_its_verdict(self) -> None:
        store = self.store
        store.transcript(CHAT, [store.header(CHAT), user(10)])
        commit = "a" * 40
        self.assertEqual(store.state(CHAT, 20).gate.state, "none")
        self.assertEqual(store.state(CHAT, 20).flake_gate.text, "no Flake Gate has run for this chat")

        store.gate(CHAT, "g1", commit, 100, ["Validating every tjm.json"], 105)
        preparing = store.state(CHAT, 106).gate
        self.assertEqual((preparing.state, preparing.at_unix_ms), ("preparing", at(105)))
        self.assertIn(f"started {when(100)} for aaaaaaaaaa", preparing.text)

        queued = (
            "Gate queued for the Test Worker Pool; it starts automatically. Waiting because jobs of "
            "1 Merge Manager gate and 23 other gates and builds start first."
        )
        store.gate(CHAT, "g1", commit, 100, [queued], 160)
        waiting = store.state(CHAT, 161).gate
        self.assertEqual((waiting.state, waiting.at_unix_ms), ("waiting", at(160)))
        self.assertIn(
            "waiting in the Test Worker Pool (started "
            f"{when(100)} for aaaaaaaaaa): jobs of 1 Merge Manager gate and 23 other gates and builds start first",
            waiting.text,
        )

        progress = "Test jobs: 55 of 105 done, 1 running (vm-desktop-sshfs), 49 waiting."
        store.gate(CHAT, "g1", commit, 100, [queued, "Gate slot free; this gate is starting.", progress], 300)
        running = store.state(CHAT, 301).gate
        self.assertEqual(running.state, "running")
        self.assertIn(progress, running.text)
        self.assertNotIn("may have ended", running.text)
        # The Flake Gate repeats its queue line between runs: the newer of a
        # wait and a progress line says what it is doing.
        store.gate(CHAT, "f0", commit, 40, [progress, queued], 310, operation="flake_gate")
        self.assertEqual(store.state(CHAT, 311).flake_gate.state, "waiting")
        store.gate(CHAT, "f0", commit, 40, [queued, progress], 310, operation="flake_gate")
        self.assertEqual(store.state(CHAT, 311).flake_gate.state, "running")
        # A gate that has said nothing for half an hour is called out.
        self.assertIn("may have ended without a result", store.state(CHAT, 300 + 31 * 60).gate.text)

        store.gate(CHAT, "g2", commit, 400, [progress], 500, result="failed", elapsed=90)
        failed = store.state(CHAT, 600).gate
        self.assertEqual((failed.state, failed.at_unix_ms), ("failed", at(490)))
        store.gate(CHAT, "f1", commit, 50, ["Flake Gate runs: 5 of 5 done."], 80, result="passed", operation="flake_gate", elapsed=30)
        flake = store.state(CHAT, 600).flake_gate
        self.assertEqual((flake.state, flake.at_unix_ms), ("passed", at(80)))
        self.assertIn(f"passed for aaaaaaaaaa {when(80)}", flake.text)
        store.gate(CHAT, "g3", commit, 700, [], 710, result="cancelled", elapsed=10, ended_by="cancellation of this attempt")
        self.assertEqual(store.state(CHAT, 800).gate.state, "cancelled")
        store.gate(
            CHAT, "g4", commit, 900, [], 910, result="interrupted", elapsed=10, ended_by="its make check client leaving without parking"
        )
        interrupted = store.state(CHAT, 1000).gate
        self.assertEqual(interrupted.state, "interrupted")
        self.assertIn("(its make check client leaving without parking)", interrupted.text)

    def test_gate_logs_reads_sibling_mutator_gate_logs_directory(self) -> None:
        store = self.store
        store.transcript(CHAT, [store.header(CHAT), user(10)])
        commit = "b" * 40
        store.gate(CHAT, "host1", commit, 100, ["Flake Gate runs: 5 of 5 done."], 140,
                   result="passed", operation="flake_gate", elapsed=40)
        original = store.logs / f"{CHAT}.gate-host1.log"
        sibling_dir = store.logs.parent / "mutator-gate-logs"
        sibling_dir.mkdir(parents=True, exist_ok=True)
        moved = sibling_dir / original.name
        original.rename(moved)
        self.assertFalse(original.exists())
        flake = store.state(CHAT, 200).flake_gate
        self.assertEqual(flake.state, "passed")
        self.assertIn("bbbbbbbbbb", flake.text)


    def test_work_moves_from_no_worktree_through_its_gate_to_the_merge_manager(self) -> None:
        store = self.store
        header = store.header(CHAT)
        store.transcript(CHAT, [header, user(10), answer(20)])
        nothing = store.state(CHAT, 30)
        self.assertEqual(nothing.work.state, "no_worktree")
        self.assertEqual(nothing.offer.state, "none")

        store.git("worktree", "add", "-q", "-b", header["branch"], header["worktree"] + "/SeedDesk", "canonical")
        checkout = Path(header["worktree"]) / "SeedDesk"
        atomic_file.write_text(checkout / "change.txt", "draft\n")
        os.utime(checkout / "change.txt", (at(40) / 1000, at(40) / 1000))
        drafted = store.state(CHAT, 50).work
        self.assertEqual((drafted.state, drafted.at_unix_ms), ("uncommitted", at(40)))
        self.assertIn(f"1 uncommitted change, the newest written {when(40)}", drafted.text)

        head = store.commit(checkout, "Change", 60)
        committed = store.state(CHAT, 70).work
        self.assertEqual((committed.state, committed.at_unix_ms), ("committed", at(60)))
        self.assertIn(f"its last commit {head[:10]} (1 commit since its base), made {when(60)}", committed.text)

        offer = "a0b1c2d3e4f5: Try this version, previewing one complete desktop generation."
        store.gate(CHAT, "g1", head, 80, [f"This chat now offers, for {offer}"], 90, result="passed", elapsed=10)
        accepted = store.state(CHAT, 100)
        self.assertEqual((accepted.work.state, accepted.work.at_unix_ms), ("accepted", at(90)))
        # Its agent's last answer came before the gate: idle, so it shows.
        self.assertEqual((accepted.offer.state, accepted.offer.at_unix_ms), ("showing", at(90)))
        self.assertIn("Try this version, previewing one complete desktop generation. — showing since", accepted.offer.text)

        store.append(CHAT, user(110, "One more thing."))
        hidden = store.state(CHAT, 120).offer
        self.assertEqual(hidden.state, "hidden")
        self.assertIn("hidden while its agent is working", hidden.text)

        proposal = {
            "proposal_id": "p1",
            "chat_id": header["branch"],
            "commit_oid": head,
            "submitted_unix_ms": at(130),
            "approved_unix_ms": at(131),
            "status": {"status": "queued"},
        }
        store.proposals([proposal], events=[(132, "p1", "queued")])
        queued = store.state(CHAT, 140)
        self.assertEqual((queued.merge.state, queued.merge.at_unix_ms), ("queued", at(132)))
        self.assertIn(f"{head[:10]} approved, queued at the merge manager, since {when(132)}", queued.merge.text)
        self.assertEqual(queued.offer.state, "none")
        self.assertIn("already at the merge manager", queued.offer.text)

        landed = {**proposal, "status": {"status": "landed", "canonical_oid": "c" * 40}}
        store.proposals([], archived=[landed], events=[(132, "p1", "queued"), (150, "p1", "landed")])
        done = store.state(CHAT, 160).merge
        self.assertEqual((done.state, done.at_unix_ms), ("landed", at(150)))
        self.assertIn("landed on canonical in canonical commit cccccccccc", done.text)

    def app_only(self):
        store = self.store
        header = store.header(CHAT)
        workspace = Path(header['worktree'])
        baseline = workspace.with_name(workspace.name + '.gate')
        store.git('worktree', 'add', '--detach', os.fspath(baseline), 'canonical')
        home = store.root / 'home'
        clone = home / chat_worktrees.CLONES_DIRECTORY / 'tools'
        clone.mkdir(parents=True)
        home_patch = patch.dict(os.environ, {'HOME': os.fspath(home)})
        home_patch.start()
        self.addCleanup(home_patch.stop)
        store.git('init', '-q', '-b', 'main', where=clone)
        atomic_file.write_text(clone / 'source.txt', 'base')
        base = store.commit(clone, 'base', 20)
        # Keep the recorded base separate from its now-advanced branch.
        store.git('branch', 'base', base, where=clone)
        app = workspace / 'tools'
        store.git('worktree', 'add', '-q', '-b', header['branch'], os.fspath(app), base, where=clone)
        atomic_file.write_text(app / 'source.txt', 'change')
        head = store.commit(app, 'change', 30)
        entries = [{'repository': 'tools', 'start_oid': base, 'base_oid': base,
                    'base_branch': 'base', 'opened': True}]
        self.write_worktrees(entries)
        store.transcript(CHAT, [header, user(10), answer(35)])
        store.gate(CHAT, 'g1', header['base_oid'], 40, [], 50, result='passed',
                   expected_repositories=[['tools', head]])
        return header, baseline, app, entries

    def test_committed_gated_app_only_work_is_accepted(self):
        header, _baseline, app, _entries = self.app_only()
        state = self.store.state(CHAT, 60)
        self.assertEqual(state.work.state, 'accepted')
        self.assertEqual(state.offer.state, 'showing')
        self.assertIn('tools:', state.work.text)
        self.assertIn('SeedDesk baseline', state.work.text)
        self.assertIsNone(chat_status.read_work(self.store.common, header, logs=self.store.logs).checkout)

    def test_app_drafts_commits_membership_and_baseline_moves_drop_the_offer(self):
        header, baseline, app, entries = self.app_only()
        atomic_file.write_text(app / 'source.txt', 'draft')
        self.assertEqual(self.store.state(CHAT, 60).offer.state, 'none')
        self.store.commit(app, 'next', 60)
        self.assertEqual(self.store.state(CHAT, 70).offer.state, 'none')
        current = self.store.git('rev-parse', 'HEAD', where=app).strip()
        self.store.gate(CHAT, 'g2', header['base_oid'], 70, [], 80, result='passed',
                        expected_repositories=[['tools', current]])
        self.assertEqual(self.store.state(CHAT, 90).offer.state, 'showing')
        entries.append({**entries[0], 'repository': 'extra'})
        self.write_worktrees(entries)
        self.assertEqual(self.store.state(CHAT, 90).offer.state, 'unknown')
        entries.pop()
        self.write_worktrees(entries)
        atomic_file.write_text(baseline / 'README.md', 'next baseline')
        self.store.commit(baseline, 'baseline moved', 90)
        self.assertEqual(self.store.state(CHAT, 100).offer.state, 'none')

    def test_missing_unborn_unreadable_or_invalid_repository_state_is_unknown(self):
        _header, _baseline, app, entries = self.app_only()
        original = chat_worktrees.open_checkout
        def fail_app(common, checkout, timeout=None):
            if Path(checkout) == app:
                raise OSError('unreadable fixture checkout')
            return original(common, checkout, timeout=timeout)
        with patch.object(chat_worktrees, 'open_checkout', side_effect=fail_app):
            self.assertEqual(self.store.state(CHAT, 60).work.state, 'unknown')
        app.rename(app.with_name('absent'))
        self.assertEqual(self.store.state(CHAT, 60).offer.state, 'unknown')
        app.mkdir()
        self.store.git('init', '-q', where=app)
        self.assertEqual(self.store.state(CHAT, 60).offer.state, 'unknown')
        atomic_file.write_text(self.store.logs / f'{CHAT}.worktrees', '{broken')
        self.assertEqual(self.store.state(CHAT, 60).work.state, 'unknown')

    def test_nested_repository_with_fsmonitor_in_chat_worktree_starts_no_marker(self):
        store = self.store
        header = store.header(CHAT, opened_worktree=True)
        worktree = Path(header['worktree']) / 'SeedDesk'
        marker = store.root / 'fsmonitor.ran'
        hook = store.root / 'fsmonitor.sh'
        support.write_script(hook, f'#!/bin/sh\necho ran > "{marker}.new" && mv -- "{marker}.new" "{marker}"\nexit 0\n')
        nested = worktree / 'nested'
        nested.mkdir()
        store.git('init', '-q', '-b', 'main', where=nested)
        atomic_file.write_text(nested / 'file.txt', 'inside\n')
        store.commit(nested, 'nested commit', 15)
        store.git('config', 'core.fsmonitor', os.fspath(hook), where=nested)
        store.git('add', 'nested', where=worktree)
        store.transcript(CHAT, [header, user(10), answer(25)])
        state = store.state(CHAT, 40)
        self.assertEqual(state.work.state, 'uncommitted')
        self.assertFalse(marker.exists(), 'status check must not start nested fsmonitor')

    def test_a_new_acceptance_never_falls_back_to_an_older_pass(self):
        header, _baseline, _app, _entries = self.app_only()
        self.store.gate(CHAT, 'g2', header['base_oid'], 60, [], 60)
        self.assertEqual(self.store.state(CHAT, 70).offer.state, 'none')

    def test_heads_are_checked_again_before_claiming_acceptance(self):
        self.app_only()
        original = chat_status.read_work
        calls = 0
        def moving(*args, **kwargs):
            nonlocal calls
            result = original(*args, **kwargs)
            calls += 1
            if calls == 2:
                result.repositories[0] = ('tools', 'a' * 40, 2)
            return result
        with patch.object(chat_status, 'read_work', side_effect=moving):
            self.assertEqual(self.store.state(CHAT, 60).offer.state, 'unknown')

    def test_an_older_gate_log_names_its_offer_from_its_preview(self) -> None:
        store = self.store
        header = store.header(CHAT, opened_worktree=True)
        store.transcript(CHAT, [header, user(10), answer(20)])
        checkout = Path(header["worktree"]) / "SeedDesk"
        atomic_file.write_text(checkout / "NOTES.md", "notes\n")
        head = store.commit(checkout, "Notes", 30)
        store.gate(CHAT, "g1", head, 40, [], 50, result="passed", preview={"preview": "documentation"})
        self.assertIn("Merge documentation — showing since", store.state(CHAT, 60).offer.text)


    def test_open_questions_say_who_holds_them(self) -> None:
        store = self.store
        card = "Agent questions\n\nAdd the fixtures now?\n- Leave them: recommended\n\n"
        with_parent = card + f"Asked of [the chat that prepared this one](chat:{PARENT}) first.\n" + chat_status.QUESTION_WITH_CHAT
        store.transcript(CHAT, [store.header(CHAT), user(10), notice(20, "question-q1", with_parent)])
        store.marker(CHAT, ".spawned-by", PARENT)
        (question,) = store.state(CHAT, 30).questions
        self.assertEqual((question.state, question.at_unix_ms), ("open", at(20)))
        self.assertIn(f"chat {PARENT}, the chat that prepared this one, holds it: Add the fixtures now?", question.text)

        store.marker(PARENT, ".spawned-by", GRANDPARENT)
        passed = with_parent.replace(
            chat_status.QUESTION_WITH_CHAT,
            f"[The chat that prepared this one](chat:{PARENT}) passed it up: only the person decides\n"
            + chat_status.QUESTION_WITH_CHAT,
        )
        store.append(CHAT, {"kind": "notice", "item": "question-q1", "text": passed})
        (question,) = store.state(CHAT, 30).questions
        self.assertIn(f"chat {GRANDPARENT} holds it, after chat {PARENT} passed it up", question.text)

        store.append(CHAT, {"kind": "notice", "item": "question-q1", "text": card + chat_status.QUESTION_WITH_PERSON})
        (question,) = store.state(CHAT, 30).questions
        self.assertIn("the person holds it", question.text)
        store.append(CHAT, notice(40, "question-reply-q1", "The person answered."))
        self.assertEqual(store.state(CHAT, 50).questions, [])

    def test_a_question_addressed_to_a_linked_chat_says_it_holds_it_then_the_askers_parent(self) -> None:
        store = self.store
        card = "Agent questions\n\nWho decides the scope?\n\n"
        addressed = (
            card
            + f"Asked of [{chat_status.QUESTION_ADDRESSED_LABEL}](chat:{LINKED}) first.\n"
            + chat_status.QUESTION_WITH_ADDRESSED_CHAT
        )
        store.transcript(CHAT, [store.header(CHAT), user(10), notice(20, "question-q2", addressed)])
        store.marker(CHAT, ".spawned-by", PARENT)
        store.marker(LINKED, ".spawned-by", GRANDPARENT)
        (question,) = store.state(CHAT, 30).questions
        self.assertIn(f"chat {LINKED}, the chat it was addressed to, holds it: Who decides the scope?", question.text)

        # Passed on by the chat it was addressed to, it is held by the asking
        # chat's own parent, never by the parent of the chat that passed it on.
        passed = addressed.replace(
            chat_status.QUESTION_WITH_ADDRESSED_CHAT,
            f"[The chat it was addressed to](chat:{LINKED}) passed it up: not mine to decide\n"
            + chat_status.QUESTION_WITH_ADDRESSED_CHAT,
        )
        store.append(CHAT, {"kind": "notice", "item": "question-q2", "text": passed})
        (question,) = store.state(CHAT, 30).questions
        self.assertIn(f"chat {PARENT} holds it, after chat {LINKED} passed it up", question.text)

        store.marker(PARENT, ".spawned-by", TOP)
        again = passed.replace(
            chat_status.QUESTION_WITH_ADDRESSED_CHAT,
            f"[The chat that prepared this one](chat:{PARENT}) passed it up: the person decides\n"
            + chat_status.QUESTION_WITH_ADDRESSED_CHAT,
        )
        store.append(CHAT, {"kind": "notice", "item": "question-q2", "text": again})
        (question,) = store.state(CHAT, 30).questions
        self.assertIn(f"chat {TOP} holds it, after chat {PARENT} passed it up", question.text)


    def run_reader(self, *argv: str, branch: str | None = None) -> tuple[int, str, str]:
        out, err = io.StringIO(), io.StringIO()
        previous = os.environ.pop(chat_status.OWN_BRANCH_ENV, None)
        if branch is not None:
            os.environ[chat_status.OWN_BRANCH_ENV] = branch
        try:
            with contextlib.redirect_stderr(err):
                status = chat_transcript.main([*argv, "--logs", os.fspath(self.store.logs)], out=out)
        finally:
            os.environ.pop(chat_status.OWN_BRANCH_ENV, None)
            if previous is not None:
                os.environ[chat_status.OWN_BRANCH_ENV] = previous
        return status, out.getvalue(), err.getvalue()

    def test_prepared_by_lists_every_chat_the_chat_prepared_in_creation_order(self) -> None:
        store = self.store
        # A Mutator that shows chats no marker says so rather than "none".
        store.transcript(PARENT, [store.header(PARENT, 3)])
        self.assert_reader_error(
            "--status", "--prepared-by", PARENT,
            expected="This Mutator does not yet show chats which chat prepared which",
        )

        later = {**store.header(SIBLING, 9), "created_unix_ms": at(5)}
        store.transcript(SIBLING, [later])
        store.transcript(CHAT, [store.header(CHAT), user(10, "# First task")])
        for child in (CHAT, SIBLING):
            store.marker(child, ".spawned-by", PARENT)
        # A foreign marker names nothing.
        os.symlink("/dev/null", store.logs / f"{GRANDPARENT}.spawned-by")

        out = self.assert_reader_ok("--status", "--prepared-by", branch=f"mutator/{PARENT}/chat-3")
        self.assertEqual(re.findall(r"^Chat \d+ ([0-9a-f]{32}) ", out, re.M), [CHAT, SIBLING])
        self.assertIn("  Opened:     yes,", out)
        self.assertIn("  Opened:     not yet: nothing has gone to its agent", out)

        status, out, _ = self.run_reader("--status", "--prepared-by", PARENT[:10], "--json")
        self.assertEqual(status, 0)
        states = json.loads(out)
        self.assertEqual([state["identity"] for state in states], [CHAT, SIBLING])
        self.assertEqual(states[0]["opened"]["state"], "opened")
        self.assertEqual(states[0]["prepared_by"], PARENT)
        self.assertEqual(set(states[0]), {field.name for field in chat_status.ChatState.__dataclass_fields__.values()})

        self.assert_reader_error(
            "--status", "--prepared-by", CHAT, expected=f"No chat visible here was prepared by chat {CHAT}"
        )

    def test_the_status_options_go_together_and_the_transcript_needs_a_chat(self) -> None:
        store = self.store
        store.transcript(CHAT, [store.header(CHAT), user(10)])
        for argv, complaint in (
            ([CHAT, "--commits"], "--commits goes with --status"),
            ([CHAT, "--prepared-by"], "--prepared-by goes with --status"),
            ([], "name a chat, or give --all"),
            (["--status"], "name a chat, or give --prepared-by"),
        ):
            with self.subTest(argv=argv), contextlib.redirect_stderr(io.StringIO()) as err:
                with self.assertRaises(SystemExit):
                    chat_transcript.main([*argv, "--logs", os.fspath(store.logs)], out=io.StringIO())
                self.assertIn(complaint, err.getvalue())
        status, out, _ = self.run_reader(CHAT)
        self.assertEqual(status, 0)
        self.assertIn("=== User", out)
        self.assert_reader_error(
            "--status", "--prepared-by", branch="", expected="--prepared-by needs a chat's identity"
        )

    def test_the_program_reads_the_chat_logs_its_environment_names(self) -> None:
        store = self.store
        store.transcript(CHAT, [store.header(CHAT), user(10, "# Task"), answer(20)])
        environment = {**os.environ, chat_transcript.LOGS_ENV: os.fspath(store.logs)}
        shown = subprocess.run(
            [sys.executable, "-B", os.fspath(ROOT / "scripts/chat_transcript.py"), "--status", CHAT[:10]],
            capture_output=True,
            text=True,
            env=environment,
            timeout=60,
            check=False,
        )
        self.assertEqual((shown.returncode, shown.stderr), (0, ""))
        self.assertTrue(shown.stdout.startswith(f"Chat 7 {CHAT} · Task · checked "))
        self.assertIn(f"  Agent:      idle since {when(20)}", shown.stdout)


    def test_a_plan_reads_as_how_far_it_has_got_and_what_the_chat_is_on(self) -> None:
        store = self.store
        store.transcript(CHAT, [store.header(CHAT), user(10)])
        self.assertIsNone(store.state(CHAT, 20).plan, "a chat that keeps no plan has no Plan line")

        def item(name: str, status: str, **extra: object) -> dict:
            return {"id": name, "title": f"Do {name}", "status": status, "added_unix_ms": at(10),
                    "changed_unix_ms": at(10), **extra}

        plan = {
            "schema": 1,
            "sections": [
                {"id": "A", "title": "First", "items": [item("A1", "done"), item("A2", "dropped")], "items_named": 2},
                {"id": "B", "title": "Wave", "kind": "wave", "items": [
                    item("B1", "doing", child=PARENT), item("B2", "blocked", note="Waiting."), item("B3", "todo"),
                ], "items_named": 3},
            ],
            "sections_named": 2,
            "created_unix_ms": at(10),
            "updated_unix_ms": at(30),
        }
        atomic_file.write_text(store.logs / f"{CHAT}{chat_status.PLAN_SUFFIX}", json.dumps(plan))
        state = store.state(CHAT, 40)
        self.assertEqual((state.plan.state, state.plan.at_unix_ms), ("plan", at(30)))
        self.assertTrue(state.plan.text.startswith("1/4 done · now B1 Do B1 · 1 blocked; changed "), state.plan.text)
        self.assertIn("1 item follows a child chat", state.plan.text)
        out = io.StringIO()
        self.assertEqual(chat_status.report(store.logs, [CHAT], None, False, out, io.StringIO()), 0)
        self.assertIn("  Plan:       1/4 done · now B1 Do B1", out.getvalue())
        self.assertLess(out.getvalue().index("  Plan:"), out.getvalue().index("  Work:"))

        atomic_file.write_text(store.logs / f"{CHAT}{chat_status.PLAN_SUFFIX}", "{not json")
        self.assertEqual(store.state(CHAT, 50).plan.state, "unreadable")
        atomic_file.write_text(store.logs / f"{CHAT}{chat_status.PLAN_SUFFIX}", json.dumps({**plan, "schema": 2}))
        self.assertEqual(store.state(CHAT, 50).plan.state, "unreadable")


class VocabularyTest(unittest.TestCase):
    """The words the reader looks for are the Mutator's and the gate's own."""

    def test_park_and_usage_limit_items_are_the_mutators(self) -> None:
        self.assertIn('pub const NOTICE_ITEM_PREFIX: &str = "landing-wait:";', rust("crates/seeddesk-mutator-backend/src/landing_wait.rs"))
        self.assertIn('pub const NOTICE_PREFIX: &str = "restart-wait:";', rust("crates/seeddesk-mutator-backend/src/restart_wait.rs"))
        self.assertIn('pub const NOTICE_PREFIX: &str = "release-check-wait:";', rust("crates/seeddesk-mutator-backend/src/release_check_wait.rs"))
        self.assertIn('format!("gate-wait:{}", durable.id)', rust("crates/seeddesk-mutator-backend/src/host/runtime/gate_wait.rs"))
        self.assertEqual(set(chat_status.PARKS), {"gate-wait:", "landing-wait:", "restart-wait:", "release-check-wait:"})
        usage = rust("crates/seeddesk-mutator-backend/src/usage.rs")
        self.assertEqual(rust_string(usage, "USAGE_LIMIT_NOTICE_PREFIX"), chat_status.USAGE_LIMIT_PREFIX)
        self.assertEqual(rust_string(usage, "USAGE_LIMIT_RESOLVED_NOTICE_PREFIX"), chat_status.USAGE_LIMIT_RESOLVED_PREFIX)

    def test_the_stop_lines_are_the_mutators(self) -> None:
        cleanup = rust("crates/seeddesk-mutator-backend/src/workspace/cleanup.rs")
        self.assertEqual(rust_string(cleanup, "EMPTY_CHAT_STOPPED_MESSAGE"), chat_status.STOPPED_BY_PERSON)
        conversation = rust("crates/seeddesk-mutator-backend/src/conversation.rs")
        self.assertIn(
            '"{} is no longer running ({reason}). The conversation is unchanged — hand a model the turn to go on."',
            conversation,
        )
        self.assertIn(f'format!("{chat_status.TURN_ERROR_PREFIX}{{}}"', conversation)

    def test_question_cards_are_read_in_the_mutators_words(self) -> None:
        questions = rust("crates/seeddesk-mutator-backend/src/questions.rs")
        self.assertIn(f'"{chat_status.QUESTION_WITH_CHAT}"', questions)
        self.assertIn(f'"{chat_status.QUESTION_WITH_ADDRESSED_CHAT}"', questions)
        self.assertIn(f'"{chat_status.QUESTION_ADDRESSED_LABEL}"', questions)
        self.assertIn(f'Self::Pending => "{chat_status.QUESTION_WITH_PERSON}"', questions)
        self.assertEqual(rust_string(questions, "QUESTION_REPLY_ITEM_PREFIX"), chat_status.QUESTION_REPLY_PREFIX)
        self.assertIn('self.upsert_system_notice(format!("question-{}", card.key), text);', questions)
        self.assertIn('"Asked of [{}](chat:{first}) first.\\n"', questions)
        self.assertIn('"Passed up for [{label}](chat:{}): {}\\n"', questions)
        self.assertIn('"[{}](chat:{}) passed it up: {}\\n"', questions)

    def test_gate_logs_are_read_in_the_gates_words(self) -> None:
        output_log = rust("crates/seeddesk-mutator-backend/src/gate/output_log.rs")
        self.assertEqual(rust_string(output_log, "GATE_LOG_HEADER_MARKER") + " ", chat_status.GATE_LOG_HEADER)
        self.assertEqual(rust_string(output_log, "GATE_LOG_FOOTER_MARKER") + " ", chat_status.GATE_LOG_FOOTER)
        gate = (ROOT / "scripts/test_job_gate.py").read_text(encoding="utf-8")
        queued = re.search(r'^QUEUED_LINE = "(.*)"$', gate, re.M).group(1)
        self.assertTrue(queued.startswith(chat_status.QUEUED_MARKER), queued)
        self.assertIn(f'STARTING_LINE = "{chat_status.STARTING_LINE}"', gate)
        import flake_gate
        import test_job_gate
        labels = {*test_job_gate.STATUS_LABELS, flake_gate.STATUS_LABEL}
        self.assertIn("Test jobs", labels)
        self.assertEqual(labels, set(chat_status.PROGRESS_LABELS))
        self.assertIn(f'"{chat_status.OFFER_LINE}{{}}: {{}}\\n"', rust("crates/seeddesk-mutator-backend/src/gate/offer.rs"))

    def test_every_proposal_status_the_merge_manager_records_has_words(self) -> None:
        protocol = rust("crates/seeddesk-workflow/src/merge_manager_protocol.rs")
        body = protocol.split("pub enum ProposalStatus {", 1)[1].split("\n}\n", 1)[0]
        variants = re.findall(r"^    ([A-Z]\w*)\b", body, re.M)
        statuses = {re.sub(r"(?<!^)(?=[A-Z])", "_", variant).lower() for variant in variants}
        self.assertIn("landed", statuses)
        self.assertEqual(statuses, set(chat_status.PROPOSAL_STATES))

    def test_the_markers_are_the_stores_and_the_tools_name_this_reader(self) -> None:
        metadata = rust("crates/seeddesk-mutator-backend/src/store/metadata.rs")
        self.assertEqual(rust_string(metadata, "CHAT_SPAWNED_BY_SUFFIX"), chat_status.SPAWNED_BY_SUFFIX)
        self.assertEqual(rust_string(rust("crates/seeddesk-mutator-backend/src/activity.rs"), "CHAT_ACTIVITY_SUFFIX"), chat_status.ACTIVITY_SUFFIX)
        self.assertEqual(rust_string(rust("crates/seeddesk-mutator-backend/src/store/plan.rs"), "CHAT_PLAN_SUFFIX"), chat_status.PLAN_SUFFIX)
        self.assertIn(f"const PLAN_SCHEMA: u32 = {chat_status.PLAN_SCHEMA};", rust("crates/seeddesk-mutator-backend/src/plan.rs"))
        self.assertEqual(
            rust_string(rust("crates/seeddesk-mutator-backend/src/portals.rs"), "CHAT_STATUS_COMMAND"),
            "python3 scripts/chat_transcript.py --status",
        )
        for path in ("crates/seeddesk-mutator-backend/src/agents/instructions.rs", "crates/seeddesk-mutator-backend/src/vm_bridge.rs", "AGENTS.md"):
            self.assertIn("scripts/chat_transcript.py --status", rust(path).replace("\n", " "), path)
