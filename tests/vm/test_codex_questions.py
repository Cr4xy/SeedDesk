"""Keep the guest's Codex double — its question fixtures and its threads —
coupled to the wire contract the real app server keeps."""

import io
import json
import tempfile
import unittest
from pathlib import Path
from unittest import mock

import fake_codex


def turn(text):
    return {"method": "turn/start", "id": 10, "params": {
        "input": [{"type": "text", "text": text}], "threadId": "root"}}


class CodexQuestionsTests(unittest.TestCase):
    def exchange(self, messages, expected_input=None):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            frames = []
            with (
                mock.patch.object(fake_codex, "STATE", root),
                mock.patch.object(fake_codex, "THREADS", root / "threads"),
                mock.patch.object(fake_codex, "mutator_input_log", return_value=root / "inputs"),
                mock.patch.object(fake_codex, "mutator_send_time_log", return_value=root / "times"),
                mock.patch.object(fake_codex, "emit", side_effect=frames.append),
                mock.patch("sys.stdin", io.StringIO("".join(json.dumps(m) + "\n" for m in messages))),
            ):
                self.assertEqual(fake_codex.app_server({}), 0)
            if expected_input is not None:
                self.assertEqual((root / "inputs").read_text(), expected_input + "\n")
            replies = root / "inputs-question-replies"
            return frames, [json.loads(line) for line in replies.read_text().splitlines()] if replies.exists() else []

    def test_nonblocking_request_keeps_working_and_correlates_only_its_response(self):
        response = {"id": "question-1", "result": {"answers": {"direction": {"answers": ["Elsewhere"]}}}}
        frames, replies = self.exchange([
            turn("Question fixture"),
            {"method": "turn/steer", "id": 11, "params": {"expectedTurnId": "turn-1", "input": [{"type": "text", "text": "Keep going"}]}},
            {"id": "unrelated", "result": {"answers": {}}},
            response,
        ])
        request = next(f for f in frames if f.get("method") == "item/tool/requestUserInput")
        self.assertFalse(request["params"]["isBlocking"])
        self.assertEqual(request["params"]["questions"][0]["id"], "direction")
        self.assertEqual(replies, [response])
        methods = [f.get("method") for f in frames]
        self.assertGreater(methods.index("serverRequest/resolved"), methods.index("item/agentMessage/delta"))
        self.assertEqual(methods.count("turn/completed"), 1)

    def test_cancel_and_withdrawal_are_distinct(self):
        response = {"id": "question-1", "result": {"answers": {}}}
        frames, replies = self.exchange([turn("Question cancel fixture"), response])
        self.assertEqual(replies, [response])
        self.assertTrue(any(f.get("method") == "serverRequest/resolved" for f in frames))
        frames, replies = self.exchange([turn("Question stale fixture")])
        self.assertEqual(replies, [])
        self.assertTrue(any(f.get("method") == "serverRequest/resolved" for f in frames))

    def test_async_question_finishes_without_a_response_frame(self):
        frames, replies = self.exchange([turn("Async question fixture")])
        items = [f["params"]["item"] for f in frames if f.get("method") == "item/completed"]
        question = next(item for item in items if item.get("delivery") == "async")
        self.assertEqual(question["questions"][0]["options"], ["Left", "Right"])
        self.assertTrue(any(f.get("method") == "turn/completed" for f in frames))
        self.assertEqual(replies, [])

    def test_tool_fixture_behind_carried_notices_executes_and_logs_full_prompt(self):
        arguments = {"opening": "The task", "model": "mixed"}
        command = f"CallTool spawn_child {json.dumps(arguments)}"
        for heading in ("The user now writes", "The Mutator now writes"):
            with self.subTest(heading=heading):
                prompt = (
                    "=== The Mutator wrote ===\nCoordinator mode is on.\n\n"
                    "=== The Mutator wrote ===\nThe catalog changed.\n\n"
                    f"=== {heading} ===\n{command}"
                )
                with (mock.patch.object(fake_codex, "call_tool") as called,
                      mock.patch.object(fake_codex.fake_provider_timing, "pause")):
                    frames, replies = self.exchange([turn(prompt)], expected_input=prompt)
                called.assert_called_once_with({}, "spawn_child", arguments)
                answer = next(frame["params"]["item"]["text"] for frame in frames
                              if frame.get("method") == "item/completed")
                self.assertEqual(answer, f"Hello from Codex. You sent {command}.")
                self.assertEqual(replies, [])

    def test_a_notice_alone_is_not_interpreted_as_a_tool_fixture(self):
        prompt = '=== The Mutator wrote ===\nCallTool spawn_child {"model":"mixed"}'
        with (mock.patch.object(fake_codex, "call_tool") as called,
              mock.patch.object(fake_codex.fake_provider_timing, "pause")):
            self.exchange([turn(prompt)])
        called.assert_not_called()



class CodexDeclarationTests(unittest.TestCase):
    def test_model_schema_and_scope_survive_the_codex_toml_environment(self):
        models = ["codex:gpt-6-astra", "codex:gpt-6.1-sol-xhigh", "mixed"]
        model_json = json.dumps(models, separators=(",", ":"))
        server = fake_codex.declared_mcp_servers([
            'mcp_servers.seeddesk_vm.command="/a path/bridge"',
            'mcp_servers.seeddesk_vm.args=["one", "two"]',
            'mcp_servers.seeddesk_vm.env={ '
            f'SEEDDESK_MUTATOR_COORDINATOR_MODELS = {json.dumps(model_json)}, '
            'SEEDDESK_MUTATOR_SPAWN_CALL_SCOPE = "launch-scope" }',
        ])["seeddesk_vm"]
        self.assertEqual(server["command"], "/a path/bridge")
        self.assertEqual(server["args"], ["one", "two"])
        self.assertEqual(json.loads(server["env"]["SEEDDESK_MUTATOR_COORDINATOR_MODELS"]), models)
        self.assertEqual(server["env"]["SEEDDESK_MUTATOR_SPAWN_CALL_SCOPE"], "launch-scope")


PREAMBLE = "SeedDesk Mutator acceptance contract v1"


class CodexThreadTests(unittest.TestCase):
    """Every chat's provider runs in a PID namespace of its own, where it is
    always the same small process number, and every chat's provider shares one
    `~/.codex`. The double's threads have to stay apart there anyway."""

    def run_process(self, root, messages):
        frames = []
        with (
            mock.patch.object(fake_codex, "STATE", root),
            mock.patch.object(fake_codex, "THREADS", root / "threads"),
            mock.patch.object(fake_codex, "mutator_input_log", return_value=root / "inputs"),
            mock.patch.object(fake_codex, "mutator_send_time_log", return_value=root / "times"),
            mock.patch.object(fake_codex, "emit", side_effect=frames.append),
            mock.patch.object(fake_codex.fake_provider_timing, "pause"),
            # What a provider in its own PID namespace always is.
            mock.patch("os.getpid", return_value=2),
            mock.patch("sys.stdin", io.StringIO("".join(json.dumps(m) + "\n" for m in messages))),
        ):
            self.assertEqual(fake_codex.app_server({}), 0)
        return frames

    @staticmethod
    def thread(method, **params):
        return {"method": method, "id": 1, "params": {
            "model": "gpt-6-astra", "developerInstructions": PREAMBLE, **params}}

    @staticmethod
    def answers(frames):
        return [
            (frame["params"]["item"]["id"], frame["params"]["item"]["text"])
            for frame in frames
            if frame.get("method") == "item/completed"
        ]

    def test_chats_whose_providers_share_a_process_number_hold_threads_of_their_own(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            first = self.run_process(root, [
                self.thread("thread/start"), turn("One"), turn("Two"), turn("Three")])
            second = self.run_process(root, [self.thread("thread/start"), turn("Other")])
            first_thread = first[0]["result"]["thread"]["id"]
            second_thread = second[0]["result"]["thread"]["id"]
            self.assertNotEqual(
                first_thread, second_thread,
                "two chats' providers were given the one thread")
            self.assertTrue(first_thread.startswith("thread-seeddesk-"))

            # The first chat's provider is started again and takes its own
            # thread up: its next answer is a new item after its three, never
            # one of them answered again.
            resumed = self.run_process(root, [
                self.thread("thread/resume", threadId=first_thread), turn("Recovered")])
            earlier = [item for item, _ in self.answers(first)]
            (item, text), = self.answers(resumed)
            self.assertEqual(text, "Hello from Codex. You sent Recovered.")
            self.assertNotIn(
                item, earlier,
                "the resumed thread answered on an item identity it had already used")
            self.assertEqual(
                sorted(path.name for path in (root / "threads").iterdir()),
                sorted([first_thread, f"{first_thread}.model",
                        second_thread, f"{second_thread}.model"]),
                "a thread's record was left half written beside it")
