from __future__ import annotations

import importlib.util
from pathlib import Path
import sys
import tempfile
import unittest
import atomic_file


ROOT = Path(__file__).resolve().parents[2]
SCRIPT = ROOT / "scripts/test-agent-apis-live.py"
SPEC = importlib.util.spec_from_file_location("seeddesk_live_agent_probe", SCRIPT)
if SPEC is None or SPEC.loader is None:
    raise RuntimeError(f"cannot load {SCRIPT}")
PROBE = importlib.util.module_from_spec(SPEC)
sys.modules[SPEC.name] = PROBE
SPEC.loader.exec_module(PROBE)


class LiveAgentProbeTests(unittest.TestCase):
    def test_discovery_uses_path_or_nvm_without_a_fixed_node_release(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            home = Path(directory)
            nvm = home / ".nvm"
            old = nvm / "versions/node/v9.9.9/bin/codex"
            new = nvm / "versions/node/v100.2.1/bin/codex"
            cli = home / "tools/bin/codex"
            for path in (old, new):
                path.parent.mkdir(parents=True)
                atomic_file.write_text(path, "#!/bin/sh\nexit 0\n")
                path.chmod(0o755)
            self.assertEqual(PROBE.discover_agent_executable(home, "codex", "", nvm), new)
            (nvm / "alias").mkdir()
            atomic_file.write_text(nvm / "alias/default", "9\n")
            self.assertEqual(PROBE.discover_agent_executable(home, "codex", "", nvm), old)
            cli.parent.mkdir(parents=True)
            atomic_file.write_text(cli, "#!/bin/sh\nexit 0\n")
            cli.chmod(0o755)
            self.assertEqual(PROBE.discover_agent_executable(home, "codex", str(cli.parent), nvm), cli)

    def test_exact_run_resolver_file_is_selected_without_exposing_private_runtime(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            run = root / "run"
            private = run / "seeddesk"
            source = run / "systemd/resolve/stub-resolv.conf"
            source.parent.mkdir(parents=True)
            atomic_file.write_text(source, "nameserver 127.0.0.53\n", encoding="utf-8")
            etc = root / "etc"
            etc.mkdir()
            resolv = etc / "resolv.conf"
            resolv.symlink_to(Path("../run/systemd/resolve/stub-resolv.conf"))

            mount = PROBE.resolver_mount(resolv, run, private)

            self.assertEqual(mount, PROBE.ResolverMount(source, source))
            self.assertFalse(PROBE.path_is_within(mount.destination, private))

    def test_canonical_run_source_handles_a_lexical_var_run_target(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            run = root / "run"
            source = run / "resolver.conf"
            source.parent.mkdir(parents=True)
            atomic_file.write_text(source, "nameserver 192.0.2.1\n", encoding="utf-8")
            var = root / "var"
            var.mkdir()
            (var / "run").symlink_to(Path("../run"))
            etc = root / "etc"
            etc.mkdir()
            resolv = etc / "resolv.conf"
            resolv.symlink_to(Path("../var/run/resolver.conf"))

            mount = PROBE.resolver_mount(resolv, run, run / "seeddesk")

            self.assertEqual(mount, PROBE.ResolverMount(source, source))

    def test_symlink_chain_preserves_first_lexical_run_target(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            run = root / "run"
            run.mkdir()
            actual = root / "actual/resolver.conf"
            actual.parent.mkdir()
            atomic_file.write_text(actual, "nameserver 198.51.100.1\n", encoding="utf-8")
            runtime_target = run / "resolver-link"
            runtime_target.symlink_to(Path("../actual/resolver.conf"))
            links = root / "links"
            links.mkdir()
            (links / "resolver").symlink_to(Path("../run/resolver-link"))
            etc = root / "etc"
            etc.mkdir()
            resolv = etc / "resolv.conf"
            resolv.symlink_to(Path("../links/resolver"))

            mount = PROBE.resolver_mount(resolv, run, run / "seeddesk")

            self.assertEqual(mount, PROBE.ResolverMount(actual, runtime_target))

    def test_intermediate_directory_alias_preserves_run_target_that_exits_run(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            run = root / "run"
            run.mkdir()
            outside = root / "outside/resolver.conf"
            outside.parent.mkdir()
            atomic_file.write_text(outside, "nameserver 203.0.113.1\n", encoding="utf-8")
            runtime_target = run / "resolver-link"
            runtime_target.symlink_to(Path("../outside/resolver.conf"))
            var = root / "var"
            var.mkdir()
            (var / "run").symlink_to(Path("../run"))
            etc = root / "etc"
            etc.mkdir()
            resolv = etc / "resolv.conf"
            resolv.symlink_to(Path("../var/run/resolver-link"))

            mount = PROBE.resolver_mount(resolv, run, run / "seeddesk")

            self.assertEqual(mount, PROBE.ResolverMount(outside, runtime_target))

    def test_resolver_binding_rejects_seeddesk_runtime_state(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            run = root / "run"
            private = run / "seeddesk"
            source = private / "control"
            source.parent.mkdir(parents=True)
            atomic_file.write_text(source, "not a resolver\n", encoding="utf-8")
            etc = root / "etc"
            etc.mkdir()
            resolv = etc / "resolv.conf"
            resolv.symlink_to(Path("../run/seeddesk/control"))

            with self.assertRaisesRegex(PROBE.ProbeFailure, "private SeedDesk runtime"):
                PROBE.resolver_mount(resolv, run, private)

    @staticmethod
    def codex_delta(text: str = "hello") -> dict[str, object]:
        return {
            "method": "item/agentMessage/delta",
            "params": {"delta": text},
        }

    @staticmethod
    def codex_completed(
        status: str = "completed", error: object = None
    ) -> dict[str, object]:
        return {
            "method": "turn/completed",
            "params": {
                "turn": {
                    "id": "turn-1",
                    "status": status,
                    "items": [],
                    "error": error,
                }
            },
        }

    @staticmethod
    def codex_usage(input_tokens: int = 10_000) -> dict[str, object]:
        return {
            "method": "thread/tokenUsage/updated",
            "params": {
                "tokenUsage": {
                    "total": {
                        "totalTokens": input_tokens + 1_000,
                        "inputTokens": input_tokens,
                        "cachedInputTokens": 6_000,
                        "cacheWriteInputTokens": 0,
                        "outputTokens": 1_000,
                        "reasoningOutputTokens": 400,
                    }
                }
            },
        }

    @staticmethod
    def claude_success(text: str = "hello", cost: object = 0.0125) -> dict[str, object]:
        return {
            "type": "result",
            "subtype": "success",
            "is_error": False,
            "result": text,
            "total_cost_usd": cost,
        }

    @staticmethod
    def claude_delta(text: str = "hello") -> dict[str, object]:
        return {
            "type": "stream_event",
            "event": {
                "type": "content_block_delta",
                "index": 0,
                "delta": {"type": "text_delta", "text": text},
            },
        }

    def test_completed_success_waits_for_terminal_messages(self) -> None:
        codex = PROBE.CodexTurnState()
        self.assertIsNone(codex.apply(self.codex_delta()))
        self.assertTrue(codex.response_seen)
        self.assertIsNone(codex.apply(self.codex_usage()))
        self.assertTrue(codex.usage_seen)
        self.assertIsInstance(
            codex.apply(self.codex_completed()),
            PROBE.ProbeResult,
        )
        claude = PROBE.ClaudeTurnState()
        self.assertIsNone(claude.apply(self.claude_delta()))
        self.assertTrue(claude.response_seen)
        self.assertIsInstance(
            claude.apply(self.claude_success()),
            PROBE.ProbeResult,
        )

    def test_a_turn_that_reports_no_spending_is_a_broken_contract(self) -> None:
        # Mutator chat cost comes exclusively from these two provider reports; if a provider stops
        # sending one, chat cost silently freezes, which this probe catches.
        codex = PROBE.CodexTurnState()
        self.assertIsNone(codex.apply(self.codex_delta()))
        with self.assertRaisesRegex(PROBE.ProbeFailure, "what the thread used"):
            codex.apply(self.codex_completed())
        malformed = PROBE.CodexTurnState()
        with self.assertRaisesRegex(PROBE.ProbeFailure, "cumulative counts"):
            malformed.apply(
                {
                    "method": "thread/tokenUsage/updated",
                    "params": {"tokenUsage": {"total": {"inputTokens": "many"}}},
                }
            )
        for cost in (None, "0.01", float("nan"), -1.0, True):
            with self.assertRaisesRegex(PROBE.ProbeFailure, "running cost"):
                PROBE.ClaudeTurnState().apply(self.claude_success(cost=cost))

    def test_live_probe_sessions_are_not_persisted(self) -> None:
        codex = PROBE.codex_thread_start_request(Path("/workspace"))
        self.assertIs(codex["params"]["ephemeral"], True)
        claude = PROBE.claude_command_arguments(Path("/usr/bin/claude"))
        self.assertIn("--no-session-persistence", claude)

    def test_provider_quota_and_known_upstream_errors_pass(self) -> None:
        codex = PROBE.CodexTurnState()
        codex_result = codex.apply(
            self.codex_completed(
                "failed",
                {
                    "message": "usage exhausted",
                    "codexErrorInfo": "usageLimitExceeded",
                },
            )
        )
        self.assertIn("usageLimitExceeded", codex_result.evidence)

        claude = PROBE.ClaudeTurnState()
        quota = claude.apply(
            {
                "type": "result",
                "subtype": "error_during_execution",
                "is_error": True,
                "result": "You're out of usage credits",
            }
        )
        self.assertIn("usage or rate limit", quota.evidence)

        rate_limit = PROBE.ClaudeTurnState().apply(
            {
                "type": "result",
                "subtype": "error_during_execution",
                "is_error": True,
                "result": "Provider rate limit exceeded",
            }
        )
        self.assertIn("usage or rate limit", rate_limit.evidence)

        weekly_limit = PROBE.ClaudeTurnState().apply(
            {
                "type": "result",
                "subtype": "error_during_execution",
                "is_error": True,
                "result": (
                    "You've hit your weekly limit · resets Aug 3, 8pm "
                    "(Europe/Berlin)"
                ),
            }
        )
        self.assertIn("usage or rate limit", weekly_limit.evidence)

        # Claude 2.1.220 currently uses this otherwise surprising shape for a
        # real exhausted-usage reply: `is_error` is authoritative even though
        # the nominal subtype says success.
        successful_error = PROBE.ClaudeTurnState().apply(
            {
                "type": "result",
                "subtype": "success",
                "is_error": True,
                "result": (
                    "You've hit your weekly limit · resets Aug 3, 8pm "
                    "(Europe/Berlin)"
                ),
            }
        )
        self.assertIn("usage or rate limit", successful_error.evidence)

        structured_rate_limit = PROBE.ClaudeTurnState().apply(
            {
                "type": "result",
                "subtype": "error_during_execution",
                "is_error": True,
                "error": "rate_limit",
                "result": "request rejected by provider",
            }
        )
        self.assertIn("rate_limit", structured_rate_limit.evidence)

        http_rate_limit = PROBE.ClaudeTurnState().apply(
            {
                "type": "result",
                "subtype": "error_during_execution",
                "is_error": True,
                "apiErrorStatus": 429,
                "result": "request rejected by provider",
            }
        )
        self.assertIn("HTTP 429", http_rate_limit.evidence)

        overloaded = PROBE.ClaudeTurnState().apply(
            {
                "type": "result",
                "subtype": "error_during_execution",
                "is_error": True,
                "error": {"type": "overloaded_error", "message": "busy"},
            }
        )
        self.assertIn("overloaded_error", overloaded.evidence)

    def test_local_sandbox_session_and_interrupted_failures_are_rejected(self) -> None:
        with self.assertRaisesRegex(PROBE.ProbeFailure, "local failure.*sandboxError"):
            PROBE.CodexTurnState().apply(
                self.codex_completed(
                    "failed",
                    {"message": "sandbox failed", "codexErrorInfo": "sandboxError"},
                )
            )
        with self.assertRaisesRegex(
            PROBE.ProbeFailure, "local failure.*sessionBudgetExceeded"
        ):
            PROBE.CodexTurnState().apply(
                self.codex_completed(
                    "failed",
                    {
                        "message": "session budget exhausted",
                        "codexErrorInfo": "sessionBudgetExceeded",
                    },
                )
            )
        with self.assertRaisesRegex(PROBE.ProbeFailure, "interrupted locally"):
            PROBE.CodexTurnState().apply(self.codex_completed("interrupted"))
        with self.assertRaisesRegex(PROBE.ProbeFailure, "local status"):
            PROBE.ClaudeTurnState().apply(
                {
                    "type": "result",
                    "subtype": "error_session_not_found",
                    "is_error": True,
                    "result": "session missing",
                }
            )
        with self.assertRaisesRegex(PROBE.ProbeFailure, "local failure"):
            PROBE.ClaudeTurnState().apply(
                {
                    "type": "result",
                    "subtype": "error_during_execution",
                    "is_error": True,
                    "result": "sandbox policy rejected the request",
                }
            )

    def test_malformed_terminal_messages_are_rejected(self) -> None:
        with self.assertRaisesRegex(PROBE.ProbeFailure, "malformed"):
            PROBE.CodexTurnState().apply(
                {
                    "method": "turn/completed",
                    "params": {"turn": {"status": "completed"}},
                }
            )
        with self.assertRaisesRegex(PROBE.ProbeFailure, "malformed"):
            PROBE.ClaudeTurnState().apply(
                {"type": "result", "subtype": "success", "result": "hello"}
            )

    def test_transport_failure_before_or_after_partial_output_is_rejected(self) -> None:
        transport = {
            "message": "could not connect",
            "codexErrorInfo": {"httpConnectionFailed": {}},
        }
        with self.assertRaisesRegex(PROBE.ProbeFailure, "transport failure"):
            PROBE.CodexTurnState().apply(self.codex_completed("failed", transport))

        codex = PROBE.CodexTurnState()
        codex.apply(self.codex_delta("partial"))
        with self.assertRaisesRegex(PROBE.ProbeFailure, "transport failure"):
            codex.apply(self.codex_completed("failed", transport))

        notified = PROBE.CodexTurnState()
        notified.apply(self.codex_delta("partial"))
        self.assertIsNone(
            notified.apply(
                {
                    "method": "error",
                    "params": {"willRetry": False, "error": transport},
                }
            )
        )
        with self.assertRaisesRegex(PROBE.ProbeFailure, "transport failure"):
            notified.apply(self.codex_completed("failed"))

        claude = PROBE.ClaudeTurnState()
        claude.apply(self.claude_delta("partial"))
        with self.assertRaisesRegex(PROBE.ProbeFailure, "transport failure"):
            claude.apply(
                {
                    "type": "result",
                    "subtype": "error_during_execution",
                    "is_error": True,
                    "result": "Unable to connect: DNS lookup timed out",
                }
            )

    def test_silence_and_timeout_after_partial_output_both_fail(self) -> None:
        with self.assertRaisesRegex(PROBE.ProbeFailure, "before any response"):
            raise PROBE.CodexTurnState().incomplete_failure("timed out")

        claude = PROBE.ClaudeTurnState()
        claude.apply(self.claude_delta("partial"))
        with self.assertRaisesRegex(PROBE.ProbeFailure, "after partial output"):
            raise claude.incomplete_failure("timed out")

        rate_only = PROBE.ClaudeTurnState()
        self.assertIsNone(rate_only.apply({"type": "rate_limit_event"}))
        with self.assertRaisesRegex(PROBE.ProbeFailure, "before any response"):
            raise rate_only.incomplete_failure("terminal result never arrived")

    def test_successful_answer_text_is_never_treated_as_transport_diagnostics(self) -> None:
        codex = PROBE.CodexTurnState()
        codex.apply(self.codex_delta("I can explain timeout and websocket handling."))
        codex.apply(self.codex_usage())
        self.assertIsInstance(
            codex.apply(self.codex_completed()),
            PROBE.ProbeResult,
        )

        claude = PROBE.ClaudeTurnState().apply(
            self.claude_success("The words timeout, websocket, and DNS are harmless here.")
        )
        self.assertIsInstance(claude, PROBE.ProbeResult)

    def test_json_process_cleanup_terminates_and_reaps_the_child(self) -> None:
        process = PROBE.JsonLineProcess(
            "CleanupTest",
            [sys.executable, "-c", "import signal; signal.pause()"],
        )
        process.close()
        self.assertIsNotNone(process.process.poll())
        process.close()

    def test_live_target_has_no_prerequisites_or_acceptance_gate_reference(self) -> None:
        makefile = (ROOT / "scripts/account.mk").read_text(encoding="utf-8")
        self.assertIn(
            "\ntest-agent-apis-live:\n\t@python3 scripts/test-agent-apis-live.py\n",
            makefile,
        )
        references = [
            line.strip()
            for line in makefile.splitlines()
            if "test-agent-apis-live" in line
        ]
        self.assertEqual(
            references,
            [
                ".PHONY: run run-fast stop build check vm-build test-vm test-all test-all-profile "
                "test-feature-coverage test-fast "
                "dependency-updates test-agent-apis-live logs crash-report clean",
                "test-agent-apis-live:",
                "@python3 scripts/test-agent-apis-live.py",
            ],
        )
        for path in (
            ROOT / "scripts/check.sh",
            ROOT / "scripts/crash-report.sh",
            ROOT / "scripts/run.sh",
            ROOT / "scripts/stop.sh",
            ROOT / "scripts/test-all.sh",
        ):
            self.assertNotIn("test-agent-apis-live", path.read_text(encoding="utf-8"))
